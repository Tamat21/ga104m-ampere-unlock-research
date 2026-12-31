#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;
use core::time::Duration;
use uefi::boot::{self, MemoryType, OpenProtocolAttributes, OpenProtocolParams};
use uefi::fs::FileSystem;
use uefi::mem::memory_map::MemoryMap;
use uefi::prelude::*;
use uefi::proto::console::text::{Key, ScanCode};
use uefi::proto::pci::root_bridge::PciRootBridgeIo;
use uefi::proto::pci::PciIoAddress;
use uefi::runtime::{self, ResetType};
use uefi::{cstr16, guid, println, system, Char16, Guid};

const ACPI2_GUID: Guid = guid!("8868e871-e4f1-11d3-bc22-0080c73c8881");

const VERSION: &str = "0.2.0";
const FUSE_BASE: u64 = 0x0082_0000;
const FUSE_CTRL: u64 = FUSE_BASE + 0x00;
const FUSE_ADDR: u64 = FUSE_BASE + 0x04;
const FUSE_RDATA: u64 = FUSE_BASE + 0x08;
const FUSE_IFF: u64 = FUSE_BASE + 0x50;
const FUSE_DEBUG: u64 = FUSE_BASE + 0x60;
const FUSE_CRC: u64 = FUSE_BASE + 0x70;
const FUSE_CTRL_PLM: u64 = FUSE_BASE + 0xF8;
const FUSE_CMD_READ: u32 = 0x1;
const FUSE_CMD_MASK: u32 = 0x3;
const FUSE_SPIN_LIMIT: u32 = 1 << 19;
const FUSE_ROWS_GA10X: u32 = 768; // 0x000..=0x2FF

struct GpuFound {
    rb_handle: Handle,
    bus: u8,
    dev: u8,
    fun: u8,
    vid: u16,
    did: u16,
    subsys: u32,
    rev: u8,
    bar0: u64,
    bar0_ok: bool,
}

fn rd_pci32(rb: &mut PciRootBridgeIo, bus: u8, dev: u8, fun: u8, reg: u32) -> Option<u32> {
    let addr = if reg < 0x100 {
        PciIoAddress::new(bus, dev, fun).with_register(reg as u8)
    } else {
        PciIoAddress::new(bus, dev, fun).with_extended_register(reg)
    };
    rb.pci().read_one::<u32>(addr).ok()
}

fn wr_pci16(rb: &mut PciRootBridgeIo, bus: u8, dev: u8, fun: u8, reg: u8, val: u16) -> bool {
    let addr = PciIoAddress::new(bus, dev, fun).with_register(reg);
    rb.pci().write_one::<u16>(addr, val).is_ok()
}

fn enable_mse_temp(
    out: &mut String,
    rb: &mut PciRootBridgeIo,
    gpu: &GpuFound,
) -> Option<u16> {
    let orig_cmd = (rd_pci32(rb, gpu.bus, gpu.dev, gpu.fun, 0x04).unwrap_or(0) & 0xFFFF) as u16;
    if (orig_cmd & 0x0002) != 0 {
        return Some(orig_cmd);
    }
    let pmcsr = rd_pci32(rb, gpu.bus, gpu.dev, gpu.fun, 0x64).unwrap_or(0xFFFF_FFFF);
    if (pmcsr & 0x3) != 0 {
        let _ = writeln!(out, "  ABORT MSE: PMCSR=0x{:08x} (GPU not in D0)", pmcsr);
        return None;
    }
    if !wr_pci16(rb, gpu.bus, gpu.dev, gpu.fun, 0x04, orig_cmd | 0x0002) {
        let _ = writeln!(out, "  ABORT MSE: failed to write PCI CMD |= 0x0002");
        return None;
    }
    let now_cmd = (rd_pci32(rb, gpu.bus, gpu.dev, gpu.fun, 0x04).unwrap_or(0) & 0xFFFF) as u16;
    if (now_cmd & 0x0002) == 0 {
        let _ = writeln!(out, "  ABORT MSE: PCI CMD did not latch (reads 0x{:04x})", now_cmd);
        return None;
    }
    let _ = writeln!(
        out,
        "  MSE_TEMP: enabled PCI CMD 0x{:04x} -> 0x{:04x} (will restore after read)",
        orig_cmd, now_cmd
    );
    Some(orig_cmd)
}

fn restore_mse_temp(out: &mut String, rb: &mut PciRootBridgeIo, gpu: &GpuFound, orig_cmd: u16) {
    if (orig_cmd & 0x0002) == 0 {
        let ok = wr_pci16(rb, gpu.bus, gpu.dev, gpu.fun, 0x04, orig_cmd);
        let after = (rd_pci32(rb, gpu.bus, gpu.dev, gpu.fun, 0x04).unwrap_or(0) & 0xFFFF) as u16;
        let _ = writeln!(
            out,
            "  MSE_RESTORE: cmd -> 0x{:04x} ok={} readback=0x{:04x}",
            orig_cmd, ok, after
        );
    }
}

fn rd32(rb: &mut PciRootBridgeIo, bar0: u64, off: u64) -> u32 {
    rb.memory().read_one::<u32>(bar0 + off).unwrap_or(0xDEAD_BEEF)
}

fn wr32(rb: &mut PciRootBridgeIo, bar0: u64, off: u64, val: u32) -> bool {
    rb.memory().write_one::<u32>(bar0 + off, val).is_ok()
}

fn is_badf(v: u32) -> bool {
    (v & 0xFFFF_0000) == 0xBADF_0000
}

fn is_plm_candidate(v: u32) -> bool {
    if is_badf(v) || v == 0 || v == 0xDEAD_BEEF {
        return false;
    }
    let low = v & 0xFF;
    v == 0xFFFF_FFFF
        || (v & 0xFFFF_0000) == 0xFFFF_0000
        || low == 0x8F
        || low == 0xCF
        || low == 0xFF
        || low == 0xFC
        || low == 0x0F
}

fn decode_plm_short(v: u32) -> &'static str {
    if is_badf(v) {
        return "BADF/PRIV";
    }
    if v == 0xFFFF_FFFF {
        return "OPEN_ALL";
    }
    let pl0_w = (v >> 4) & 1;
    let pl0_r = v & 1;
    if pl0_w == 1 {
        "PL0_WR_OPEN"
    } else if pl0_r == 1 {
        "PL0_RO"
    } else {
        "LOCKED"
    }
}

fn log_named(out: &mut String, rb: &mut PciRootBridgeIo, bar0: u64, name: &str, off: u64) -> u32 {
    let v = rd32(rb, bar0, off);
    let _ = writeln!(out, "  {:<28} 0x{:08x} = 0x{:08x}", name, off, v);
    v
}

fn scan_plm_range(
    out: &mut String,
    rb: &mut PciRootBridgeIo,
    bar0: u64,
    label: &str,
    start: u64,
    count_dwords: u64,
) {
    let mut readable = 0u32;
    let mut badf_priv = 0u32;
    let mut badf_other = 0u32;
    let mut plm_hits = 0u32;

    let _ = writeln!(
        out,
        "\n--- {} (0x{:08x}..0x{:08x}, {} dwords, READ-ONLY) ---",
        label,
        start,
        start + (count_dwords - 1) * 4,
        count_dwords
    );

    for i in 0..count_dwords {
        let off = start + i * 4;
        let v = rd32(rb, bar0, off);
        if v == 0xBADF_5040 {
            badf_priv += 1;
        } else if is_badf(v) {
            badf_other += 1;
        } else {
            readable += 1;
        }
        let plm = is_plm_candidate(v);
        if plm {
            plm_hits += 1;
        }
        if v != 0 || plm || off == 0x820060 || off == 0x820084 || off == 0x820088 || off == 0x821058 || off == 0x821064 {
            let tag = if plm {
                format!(" [PLM:{}]", decode_plm_short(v))
            } else if is_badf(v) {
                String::from(" [BADF]")
            } else {
                String::new()
            };
            let _ = writeln!(out, "  0x{:08x} = 0x{:08x}{}", off, v, tag);
        }
    }
    let _ = writeln!(
        out,
        "  SUMMARY {}: readable={} plm_candidates={} badf5040={} badf_other={}",
        label, readable, plm_hits, badf_priv, badf_other
    );
}

fn find_nvidia_gpus(out: &mut String) -> Vec<GpuFound> {
    let mut gpus = Vec::new();
    let handles = match boot::find_handles::<PciRootBridgeIo>() {
        Ok(h) => h,
        Err(e) => {
            let _ = writeln!(out, "ERROR: locate PciRootBridgeIo failed: {:?}", e);
            return gpus;
        }
    };

    let _ = writeln!(out, "PCI Root Bridges found: {}", handles.len());

    for handle in handles {
        let mut rb = match unsafe {
            boot::open_protocol::<PciRootBridgeIo>(
                OpenProtocolParams {
                    handle,
                    agent: boot::image_handle(),
                    controller: None,
                },
                OpenProtocolAttributes::GetProtocol,
            )
        } {
            Ok(p) => p,
            Err(_) => continue,
        };

        // Scan buses 0..=32 (laptops place PEG dGPU on bus 1..4; fast scan <10ms)
        for bus in 0u8..=32u8 {
            for dev in 0u8..32u8 {
                let id0 = match rd_pci32(&mut rb, bus, dev, 0, 0x00) {
                    Some(v) if v != 0xFFFF_FFFF && v != 0 => v,
                    _ => continue,
                };
                let hdr = rd_pci32(&mut rb, bus, dev, 0, 0x0C).unwrap_or(0);
                let multi = ((hdr >> 16) & 0x80) != 0;
                let max_fun = if multi { 8u8 } else { 1u8 };

                for fun in 0u8..max_fun {
                    let id = if fun == 0 {
                        id0
                    } else {
                        match rd_pci32(&mut rb, bus, dev, fun, 0x00) {
                            Some(v) if v != 0xFFFF_FFFF && v != 0 => v,
                            _ => continue,
                        }
                    };
                    let vid = (id & 0xFFFF) as u16;
                    let did = ((id >> 16) & 0xFFFF) as u16;
                    let class_rev = rd_pci32(&mut rb, bus, dev, fun, 0x08).unwrap_or(0);
                    let class_code = ((class_rev >> 24) & 0xFF) as u8;
                    let rev = (class_rev & 0xFF) as u8;

                    if vid == 0x8086 && class_code == 0x06 {
                        let bus_num = rd_pci32(&mut rb, bus, dev, fun, 0x18).unwrap_or(0);
                        let sec_bus = ((bus_num >> 8) & 0xFF) as u8;
                        let sub_bus = ((bus_num >> 16) & 0xFF) as u8;
                        if sec_bus > 0 && sec_bus <= 16 {
                            let cmd_sts = rd_pci32(&mut rb, bus, dev, fun, 0x04).unwrap_or(0);
                            let _ = writeln!(
                                out,
                                "  ROOT_PORT {:02x}:{:02x}.{} {:04x}:{:04x} buses=[{:02x}..{:02x}] cmd=0x{:04x}",
                                bus, dev, fun, vid, did, sec_bus, sub_bus, cmd_sts & 0xFFFF
                            );
                        }
                    }

                    if vid == 0x10DE && class_code == 0x03 {
                        let cmd_sts = rd_pci32(&mut rb, bus, dev, fun, 0x04).unwrap_or(0);
                        let cmd = (cmd_sts & 0xFFFF) as u16;
                        let subsys = rd_pci32(&mut rb, bus, dev, fun, 0x2C).unwrap_or(0);
                        let bar0_raw = rd_pci32(&mut rb, bus, dev, fun, 0x10).unwrap_or(0);
                        let bar0 = (bar0_raw & 0xFFFF_FFF0) as u64;
                        let mse = (cmd & 0x0002) != 0;
                        let bar0_ok = bar0 != 0 && bar0 != 0xFFFF_FFF0;

                        let _ = writeln!(
                            out,
                            "  NVIDIA_GPU {:02x}:{:02x}.{} {:04x}:{:04x} rev=0x{:02x} subsys=0x{:08x} cmd=0x{:04x}(MSE={}) BAR0=0x{:08x}",
                            bus, dev, fun, vid, did, rev, subsys, cmd, mse as u8, bar0
                        );

                        gpus.push(GpuFound {
                            rb_handle: handle,
                            bus,
                            dev,
                            fun,
                            vid,
                            did,
                            subsys,
                            rev,
                            bar0,
                            bar0_ok,
                        });
                    }
                }
            }
        }
    }

    gpus
}

fn dump_gpu_readonly(out: &mut String, gpu: &GpuFound) -> bool {
    let mut rb = match unsafe {
        boot::open_protocol::<PciRootBridgeIo>(
            OpenProtocolParams {
                handle: gpu.rb_handle,
                agent: boot::image_handle(),
                controller: None,
            },
            OpenProtocolAttributes::GetProtocol,
        )
    } {
        Ok(p) => p,
        Err(e) => {
            let _ = writeln!(out, "ERROR: reopen PciRootBridgeIo failed: {:?}", e);
            return false;
        }
    };

    let _ = writeln!(
        out,
        "\n=========================================================================="
    );
    let _ = writeln!(
        out,
        "GPU {:02x}:{:02x}.{} ({:04x}:{:04x} rev=0x{:02x} subsys=0x{:08x})",
        gpu.bus, gpu.dev, gpu.fun, gpu.vid, gpu.did, gpu.rev, gpu.subsys
    );
    let _ = writeln!(
        out,
        "=========================================================================="
    );

    let _ = writeln!(out, "\n--- SECTION A: PCI Config Space ---");
    for &(name, reg) in &[
        ("CMD_STS", 0x004u32),
        ("BAR0", 0x010),
        ("BAR1_LO", 0x014),
        ("BAR1_HI", 0x018),
        ("BAR3_LO", 0x01C),
        ("BAR3_HI", 0x020),
        ("PMCSR (0x64)", 0x064),
        ("LNKCAP (0x84)", 0x084),
        ("LNKCTL_STA (0x88)", 0x088),
        ("LNKCAP2 (0xA4)", 0x0A4),
        ("LNKCTL2_STA2 (0xA8)", 0x0A8),
        ("XVE_RESET (ext 0x700)", 0x700),
        ("REBAR_HDR (ext 0xBB0)", 0xBB0),
        ("REBAR_BAR1_CAP (0xBBC)", 0xBBC),
        ("REBAR_BAR1_CTL (0xBC0)", 0xBC0),
    ] {
        match rd_pci32(&mut rb, gpu.bus, gpu.dev, gpu.fun, reg) {
            Some(v) => {
                let _ = writeln!(out, "  {:<28} cfg 0x{:03x} = 0x{:08x}", name, reg, v);
            }
            None => {
                let _ = writeln!(out, "  {:<28} cfg 0x{:03x} = <ERR>", name, reg);
            }
        }
    }

    if !gpu.bar0_ok {
        let _ = writeln!(out, "ABORT MMIO: BAR0=0x{:08x} unassigned", gpu.bar0);
        return false;
    }

    let Some(orig_cmd) = enable_mse_temp(out, &mut rb, gpu) else {
        return false;
    };

    let bar0 = gpu.bar0;
    let boot0 = rd32(&mut rb, bar0, 0x0000_0000);
    if boot0 == 0xFFFF_FFFF || boot0 == 0x0000_0000 || boot0 == 0xDEAD_BEEF {
        let _ = writeln!(
            out,
            "ABORT MMIO: PMC_BOOT_0 = 0x{:08x} (GPU unreachable / asleep)",
            boot0
        );
        restore_mse_temp(out, &mut rb, gpu, orig_cmd);
        return false;
    }

    let _ = writeln!(out, "\n--- SECTION B: Core / Boot / Falcon / WPR / PDI ---");
    for &(name, off) in &[
        ("PMC_BOOT_0", 0x0000_0000u64),
        ("PSTRAPS_SET0", 0x0010_1000),
        ("PSTRAPS_SET1", 0x0010_100C),
        ("GFW_PLM", 0x0011_8128),
        ("GFW_SCRATCH", 0x0011_8234),
        ("BSI_SCRATCH15", 0x0011_80FC),
        ("FB_SIZE_MIB", 0x0011_83A4),
        ("VGA_WORKSPACE", 0x0062_5F04),
        ("WPR_PLM", 0x001F_A7C4),
        ("MMU_PLM", 0x001F_A7C8),
        ("WPR_CFG_PLM", 0x001F_A7CC),
        ("WPR_ALLOW_READ", 0x001F_A814),
        ("WPR_ALLOW_WRITE", 0x001F_A818),
        ("WPR1_ADDR_LO", 0x001F_A81C),
        ("WPR1_ADDR_HI", 0x001F_A820),
        ("WPR2_ADDR_LO", 0x001F_A824),
        ("WPR2_ADDR_HI", 0x001F_A828),
        ("MMU_LOCK_LO", 0x001F_A82C),
        ("MMU_LOCK_HI", 0x001F_A830),
        ("GSP_EXCI", 0x0011_00D0),
        ("GSP_CPUCTL", 0x0011_0100),
        ("SEC2_MBOX0", 0x0084_0040),
        ("SEC2_MBOX1", 0x0084_0044),
        ("SEC2_EXCI", 0x0084_00D0),
        ("SEC2_CPUCTL", 0x0084_0100),
        ("FUSE_VER_DECODE", 0x0082_41C0),
        ("PDI_LO", 0x0082_0344),
        ("PDI_HI", 0x0082_0348),
    ] {
        log_named(out, &mut rb, bar0, name, off);
    }

    let _ = writeln!(out, "\n--- SECTION C: NV_FUSE Named Core & Timings ---");
    let fctrl = log_named(out, &mut rb, bar0, "FUSECTRL", 0x0082_0000);
    let faddr = log_named(out, &mut rb, bar0, "FUSEADDR", 0x0082_0004);
    let _ = log_named(out, &mut rb, bar0, "FUSERDATA", 0x0082_0008);
    let _ = log_named(out, &mut rb, bar0, "FUSETIME_RD1", 0x0082_0010);
    let _ = log_named(out, &mut rb, bar0, "FUSETIME_RD2", 0x0082_0014);
    let _ = log_named(out, &mut rb, bar0, "FUSETIME_PGM1", 0x0082_0018);
    let _ = log_named(out, &mut rb, bar0, "FUSETIME_PGM2", 0x0082_001C);
    let _ = log_named(out, &mut rb, bar0, "EN_SW_OVERRIDE", 0x0082_0040);
    let iff = log_named(out, &mut rb, bar0, "IFF_RECORD", 0x0082_0050);
    let dbg = log_named(out, &mut rb, bar0, "DEBUGCTRL", 0x0082_0060);
    let crc = log_named(out, &mut rb, bar0, "CRC_STATUS", 0x0082_0070);
    let _ = log_named(out, &mut rb, bar0, "ENABLE_FUSE_PROG", 0x0082_0078);
    let _ = log_named(out, &mut rb, bar0, "DISABLE_FUSE_PROG", 0x0082_007C);
    let dsov = log_named(out, &mut rb, bar0, "DSOV (DISABLE_SW_OVR)", 0x0082_0084);
    let _ = log_named(out, &mut rb, bar0, "IFF_SW_FUSING", 0x0082_0088);
    let fplm = log_named(out, &mut rb, bar0, "FUSECTRL_PLM", 0x0082_00F8);

    let _ = writeln!(
        out,
        "  DECODE: FUSECTRL state={} cmd={} | FUSEADDR=0x{:x} | IFF=[0x{:x}..0x{:x}] | CRC=0x{:x} | DSOV={} | DBG=0x{:x} | FUSECTRL_PLM_PL0W={}",
        (fctrl >> 16) & 31,
        fctrl & 3,
        faddr,
        iff & 0xFFF,
        (iff >> 16) & 0xFFF,
        crc,
        dsov,
        dbg,
        (fplm >> 4) & 1
    );

    scan_plm_range(out, &mut rb, bar0, "PLMSCAN_FUSE_0x820000", 0x0082_0000, 64);

    let _ = writeln!(out, "\n--- SECTION D: Resense & Security Key Gates ---");
    let rdis = log_named(out, &mut rb, bar0, "SECURE_FUSE_RESENSE_DIS", 0x0082_1058);
    let _ = log_named(out, &mut rb, bar0, "XV2CLK_RETIME_DISABLE", 0x0082_1064);
    let _ = log_named(out, &mut rb, bar0, "FUSE_GATE_0x821108", 0x0082_1108);
    let _ = log_named(out, &mut rb, bar0, "OPT_FEAT_OVR_DISABLE", 0x0082_03F0);
    let _ = log_named(out, &mut rb, bar0, "APP08_Q1", 0x0082_03F4);
    let _ = log_named(out, &mut rb, bar0, "APP08_Q5", 0x0082_04E4);
    let _ = log_named(out, &mut rb, bar0, "PRIV_SEC_EN", 0x0082_0434);
    let _ = log_named(out, &mut rb, bar0, "DEVID_SW_OVR_DIS", 0x0082_0584);
    let _ = log_named(out, &mut rb, bar0, "OPT_FUSE_CLK_SW_DIS", 0x0082_0374);
    let _ = log_named(out, &mut rb, bar0, "OPT_XTAL16X_FSM_DIS", 0x0082_02E8);

    scan_plm_range(out, &mut rb, bar0, "PLMSCAN_RESENSE_0x821000", 0x0082_1000, 72);

    let _ = writeln!(out, "\n--- SECTION E: Complete Floorsweep Matrix (GPC / TPC / Media / L2) ---");
    let _ = log_named(out, &mut rb, bar0, "OPT_GPC_DISABLE", 0x0082_0350);
    let _ = log_named(out, &mut rb, bar0, "OPT_GPC_DEFECTIVE", 0x0082_05C4);
    let _ = log_named(out, &mut rb, bar0, "OPT_GPC_DISABLE_CP", 0x0082_022C);
    let _ = log_named(out, &mut rb, bar0, "STAT_GPC", 0x0082_0C1C);

    let def_offs: [u64; 7] = [
        0x0082_05C8,
        0x0082_0508,
        0x0082_050C,
        0x0082_0514,
        0x0082_0564,
        0x0082_05AC,
        0x0082_0B84,
    ];
    let cp_offs: [u64; 7] = [
        0x0082_0230,
        0x0082_0504,
        0x0082_05F4,
        0x0082_05A0,
        0x0082_04C4,
        0x0082_04CC,
        0x0082_0B8C,
    ];

    let _ = writeln!(
        out,
        "  GPC | OPT(760)   RECONF(788) CTRL(838)  OVR(a40)   STAT(c38)  PES(dbc)   DEF        CP"
    );
    for g in 0u64..7u64 {
        let opt = rd32(&mut rb, bar0, 0x0082_0760 + 4 * g);
        let rec = rd32(&mut rb, bar0, 0x0082_0788 + 4 * g);
        let ctl = rd32(&mut rb, bar0, 0x0082_0838 + 4 * g);
        let ovr = rd32(&mut rb, bar0, 0x0082_0A40 + 4 * g);
        let sta = rd32(&mut rb, bar0, 0x0082_0C38 + 4 * g);
        let pes = rd32(&mut rb, bar0, 0x0082_0DBC + 4 * g);
        let def = rd32(&mut rb, bar0, def_offs[g as usize]);
        let cp = rd32(&mut rb, bar0, cp_offs[g as usize]);
        let _ = writeln!(
            out,
            "  G{}  | 0x{:08x} 0x{:08x}  0x{:08x} 0x{:08x} 0x{:08x} 0x{:08x} 0x{:08x} 0x{:08x}",
            g, opt, rec, ctl, ovr, sta, pes, def, cp
        );
    }

    let _ = writeln!(out, "\n  Media (verifies RTL absent-slot tie-off vs CTRL_OPT):");
    let _ = log_named(out, &mut rb, bar0, "OPT_NVJPG_DISABLE", 0x0082_0370);
    let _ = log_named(out, &mut rb, bar0, "CTRL_OPT_NVJPG", 0x0082_080C);
    let _ = log_named(out, &mut rb, bar0, "STAT_NVJPG", 0x0082_0C0C);
    let _ = log_named(out, &mut rb, bar0, "NVJPG_DEFECTIVE", 0x0082_05BC);
    let _ = log_named(out, &mut rb, bar0, "NVJPG_DISABLE_CP", 0x0082_0488);
    let _ = log_named(out, &mut rb, bar0, "OPT_NVDEC_DISABLE", 0x0082_0378);
    let _ = log_named(out, &mut rb, bar0, "CTRL_OPT_NVDEC", 0x0082_0824);
    let _ = log_named(out, &mut rb, bar0, "STAT_NVDEC", 0x0082_0C24);
    let _ = log_named(out, &mut rb, bar0, "NVDEC_DEFECTIVE", 0x0082_05E0);
    let _ = log_named(out, &mut rb, bar0, "NVDEC_DISABLE_CP", 0x0082_0458);

    let _ = writeln!(out, "\n  L2 / ROP / FBP:");
    for fbp in 0u64..4u64 {
        let cand = rd32(&mut rb, bar0, 0x0082_1200 + 4 * fbp);
        let sw = rd32(&mut rb, bar0, 0x0082_2080 + 4 * fbp);
        let eff = rd32(&mut rb, bar0, 0x0082_2900 + 4 * fbp);
        let _ = writeln!(
            out,
            "  FBP{}: OPT_L2(0x{:06x})=0x{:08x} CTRL_L2(0x{:06x})=0x{:08x} STAT_L2(0x{:06x})=0x{:08x}",
            fbp,
            0x821200 + 4 * fbp,
            cand,
            0x822080 + 4 * fbp,
            sw,
            0x822900 + 4 * fbp,
            eff
        );
    }

    let _ = writeln!(out, "\n--- SECTION F: Samsung 8N On-Die Security Monitors (0x825880..0x8258B0) ---");
    let scpm_ctrl = log_named(out, &mut rb, bar0, "SCPM_CTRL", 0x0082_5894);
    let scpm_mon1 = log_named(out, &mut rb, bar0, "SCPM_MON (t=0ms)", 0x0082_5898);
    boot::stall(Duration::from_millis(10));
    let scpm_mon2 = log_named(out, &mut rb, bar0, "SCPM_MON (t=10ms)", 0x0082_5898);
    let _ = log_named(out, &mut rb, bar0, "POD_CTRL", 0x0082_589C);
    let _ = log_named(out, &mut rb, bar0, "POD_MON", 0x0082_58A0);
    let _ = writeln!(
        out,
        "  SCPM_LIVE: ctrl=0x{:08x} mon_changed={}",
        scpm_ctrl,
        scpm_mon1 != scpm_mon2
    );
    for off in (0x0082_5880u64..=0x0082_58B0u64).step_by(4) {
        let v = rd32(&mut rb, bar0, off);
        if v != 0 && !is_badf(v) {
            let _ = writeln!(out, "  0x{:08x} = 0x{:08x}", off, v);
        }
    }

    let _ = writeln!(out, "\n--- SECTION G: FEAT & APP08 Cluster ---");
    for &(name, off) in &[
        ("FEAT_PLM_0", 0x0082_3800u64),
        ("FEAT_OVR_PLM", 0x0082_3804),
        ("FEAT_QUADRO", 0x0082_3808),
        ("FEAT_ECC0", 0x0082_380C),
        ("FEAT_ECC1", 0x0082_3810),
        ("FEAT_READOUT_0", 0x0082_3814),
        ("FEAT_READOUT_1", 0x0082_3818),
        ("FEAT_SS0", 0x0082_381C),
        ("FEAT_SS1", 0x0082_3820),
        ("FEAT_ECC2", 0x0082_382C),
        ("GFX_SPEED_SELECT", 0x0082_3830),
        ("FEAT_READOUT_3", 0x0082_3834),
        ("MEMQUAL", 0x0082_3838),
        ("FEAT_3B00_PLM", 0x0082_3B00),
        ("GFX_SPEED_PLM", 0x0082_3B04),
        ("MEMQUAL_PLM", 0x0082_3B18),
        ("APP08_WRITE_GATE_A", 0x0082_3B24),
        ("APP08_WRITE_GATE_B", 0x0082_3B28),
    ] {
        log_named(out, &mut rb, bar0, name, off);
    }

    let _ = writeln!(
        out,
        "\n--- SECTION H: BSI / PGC6 / XVE / PWM_VID / PTRIM_GPC AVFS / PTOP / PPRIV ---"
    );
    for &(name, off) in &[
        ("BSI_PGOOD_CTRL", 0x0011_8020u64),
        ("BSI_PGOOD_RAW", 0x0011_8024),
        ("BSI_PGOOD_ENABLE", 0x0011_8028),
        ("BSI_FUSEPS18_CTRL", 0x0011_802C),
        ("PGC6_PLM_3E0", 0x0011_83E0),
        ("PGC6_PLM_3E4", 0x0011_83E4),
        ("PGC6_FUSEPS18_PLM", 0x0011_83E8),
        ("PGC6_PLM_3EC", 0x0011_83EC),
        ("XVE_PRIV_MISC_1", 0x0008_841C),
        ("XVE_RESET_CTRL", 0x0008_8700),
        ("XVE_B_PLM", 0x0008_8AB4),
        ("XVE_D0_PLM", 0x0008_8FE8),
        ("XVE_D4_PLM", 0x0008_8FEC),
        ("XVE_D8_PLM", 0x0008_8FF0),
        ("XVE_PLM_F4", 0x0008_8FF4),
        ("XVE_C_PLM", 0x0008_8FF8),
        ("PMGR_I2C2_PLM", 0x0000_D7A8),
        ("PMGR_E5C4_PLM", 0x0000_E5C4),
        ("THERM_VID0_PWM", 0x0002_032C),
        ("THERM_VID0_PWM_HI", 0x0002_0330),
        ("THERM_VID1_PWM", 0x0002_03AC),
        ("THERM_VID1_PWM_HI", 0x0002_03B0),
        ("PTRIM_GPC_ADC_E94", 0x0013_6E94),
        ("PTRIM_GPC_ADC_E9C", 0x0013_6E9C),
        ("PTRIM_GPC_ADC_EA0", 0x0013_6EA0),
        ("PTRIM_GPC_ADC_CAL0", 0x0013_6EA4),
        ("PTRIM_GPC_ADC_CAL1", 0x0013_6EA8),
        ("PTRIM_GPC_ADC_EE4", 0x0013_6EE4),
        ("PTRIM_GPC_PLM", 0x0013_6FF0),
        ("PTOP_NUM_GPCS", 0x0002_2430),
        ("PTOP_TPC_PER_GPC", 0x0002_2434),
        ("PTOP_NUM_FBPS", 0x0002_2438),
        ("PTOP_NUM_FBPAS", 0x0002_243C),
        ("PTOP_LTC_PER_FBP", 0x0002_2450),
        ("PPRIV_MASTER_CMD", 0x0012_004C),
        ("PPRIV_ENUM_LTC", 0x0012_006C),
        ("PPRIV_ENUM_FBP", 0x0012_0074),
        ("PPRIV_ENUM_GPC", 0x0012_0078),
    ] {
        log_named(out, &mut rb, bar0, name, off);
    }

    restore_mse_temp(out, &mut rb, gpu, orig_cmd);

    println!(
        "  GPU {:04x}:{:04x} OK | DSOV={} RESENSE_DIS={} SCPM=0x{:08x} FUSECTRL_PLM=0x{:08x}",
        gpu.vid, gpu.did, dsov, rdis, scpm_ctrl, fplm
    );
    true
}

fn is_acpi_nvs_range(phys: u64, len: u64) -> bool {
    let Ok(mmap) = boot::memory_map(MemoryType::LOADER_DATA) else {
        return false;
    };
    let end = phys.saturating_add(len);
    for desc in mmap.entries() {
        if desc.ty == MemoryType::ACPI_NON_VOLATILE {
            let start = desc.phys_start;
            let region_end = start.saturating_add(desc.page_count.saturating_mul(4096));
            if phys >= start && end <= region_end {
                return true;
            }
        }
    }
    false
}

fn is_acpi_reclaim_or_nvs(phys: u64, len: u64) -> bool {
    let Ok(mmap) = boot::memory_map(MemoryType::LOADER_DATA) else {
        return false;
    };
    let end = phys.saturating_add(len);
    for desc in mmap.entries() {
        if desc.ty == MemoryType::ACPI_RECLAIM
            || desc.ty == MemoryType::ACPI_NON_VOLATILE
            || desc.ty == MemoryType::RUNTIME_SERVICES_DATA
            || desc.ty == MemoryType::BOOT_SERVICES_DATA
        {
            let start = desc.phys_start;
            let region_end = start.saturating_add(desc.page_count.saturating_mul(4096));
            if phys >= start && end <= region_end {
                return true;
            }
        }
    }
    false
}

fn dump_acpi_gnvs(out: &mut String) {
    let _ = writeln!(out, "\n--- SECTION I: ACPI RSDP / DSDT Dynamic GNVS (AORUS P1PE/P1RE) ---");

    let rsdp_ptr = system::with_config_table(|entries| {
        entries
            .iter()
            .find(|e| e.guid == ACPI2_GUID)
            .map(|e| e.address as u64)
    });

    let Some(rsdp_addr) = rsdp_ptr else {
        let _ = writeln!(out, "  ACPI2_GUID RSDP not found in EFI config table.");
        return;
    };
    let _ = writeln!(out, "  ACPI 2.0 RSDP @ 0x{:016x}", rsdp_addr);

    if !is_acpi_reclaim_or_nvs(rsdp_addr, 36) {
        let _ = writeln!(out, "  SKIP: RSDP address not in validated ACPI memory map region.");
        return;
    }

    let rsdp = unsafe { core::slice::from_raw_parts(rsdp_addr as *const u8, 36) };
    if &rsdp[0..8] != b"RSD PTR " {
        let _ = writeln!(out, "  SKIP: invalid RSDP signature.");
        return;
    }
    let xsdt_addr = u64::from_le_bytes(rsdp[24..32].try_into().unwrap());
    let _ = writeln!(out, "  XSDT @ 0x{:016x}", xsdt_addr);
    if xsdt_addr == 0 || !is_acpi_reclaim_or_nvs(xsdt_addr, 36) {
        let _ = writeln!(out, "  SKIP: XSDT address out of validated ACPI region.");
        return;
    }

    let xsdt_hdr = unsafe { core::slice::from_raw_parts(xsdt_addr as *const u8, 36) };
    if &xsdt_hdr[0..4] != b"XSDT" {
        let _ = writeln!(out, "  SKIP: bad XSDT signature.");
        return;
    }
    let xsdt_len = u32::from_le_bytes(xsdt_hdr[4..8].try_into().unwrap()) as usize;
    if xsdt_len < 36 || xsdt_len > 65536 || !is_acpi_reclaim_or_nvs(xsdt_addr, xsdt_len as u64) {
        let _ = writeln!(out, "  SKIP: unusual XSDT length {}.", xsdt_len);
        return;
    }

    let xsdt = unsafe { core::slice::from_raw_parts(xsdt_addr as *const u8, xsdt_len) };
    let mut facp_addr = 0u64;
    for chunk in xsdt[36..].chunks_exact(8) {
        let t_addr = u64::from_le_bytes(chunk.try_into().unwrap());
        if t_addr == 0 || !is_acpi_reclaim_or_nvs(t_addr, 36) {
            continue;
        }
        let th = unsafe { core::slice::from_raw_parts(t_addr as *const u8, 36) };
        if &th[0..4] == b"FACP" {
            facp_addr = t_addr;
            break;
        }
    }

    if facp_addr == 0 || !is_acpi_reclaim_or_nvs(facp_addr, 148) {
        let _ = writeln!(out, "  SKIP: FADT (FACP) not located.");
        return;
    }

    let facp = unsafe { core::slice::from_raw_parts(facp_addr as *const u8, 148) };
    let dsdt32 = u32::from_le_bytes(facp[40..44].try_into().unwrap()) as u64;
    let dsdt64 = u64::from_le_bytes(facp[140..148].try_into().unwrap());
    let dsdt_addr = if dsdt64 != 0 { dsdt64 } else { dsdt32 };
    let _ = writeln!(out, "  DSDT @ 0x{:016x}", dsdt_addr);

    if dsdt_addr == 0 || !is_acpi_reclaim_or_nvs(dsdt_addr, 36) {
        let _ = writeln!(out, "  SKIP: DSDT address out of validated ACPI region.");
        return;
    }

    let dsdt_hdr = unsafe { core::slice::from_raw_parts(dsdt_addr as *const u8, 36) };
    let dsdt_len = u32::from_le_bytes(dsdt_hdr[4..8].try_into().unwrap()) as usize;
    if &dsdt_hdr[0..4] != b"DSDT"
        || dsdt_len < 64
        || dsdt_len > 2 * 1024 * 1024
        || !is_acpi_reclaim_or_nvs(dsdt_addr, dsdt_len as u64)
    {
        let _ = writeln!(out, "  SKIP: invalid DSDT header/length ({}).", dsdt_len);
        return;
    }

    let dsdt = unsafe { core::slice::from_raw_parts(dsdt_addr as *const u8, dsdt_len) };
    let needle = [0x5Bu8, 0x80, b'G', b'N', b'V', b'S', 0x00, 0x0C];
    let mut gnvs_base = 0u64;
    if let Some(pos) = dsdt.windows(needle.len()).position(|w| w == needle) {
        if pos + 12 <= dsdt.len() {
            gnvs_base = u32::from_le_bytes(dsdt[pos + 8..pos + 12].try_into().unwrap()) as u64;
        }
    }

    if gnvs_base == 0 {
        let _ = writeln!(out, "  GNVS OperationRegion not found in DSDT.");
        return;
    }

    let _ = writeln!(out, "  GNVS dynamic base = 0x{:08x}", gnvs_base);
    if !is_acpi_nvs_range(gnvs_base, 0x0B00) {
        let _ = writeln!(
            out,
            "  SKIP: GNVS 0x{:08x} is NOT EfiACPIMemoryNVS in UEFI memory map.",
            gnvs_base
        );
        return;
    }

    let gnvs = unsafe { core::slice::from_raw_parts(gnvs_base as *const u8, 0x0B00) };
    let p1pe = u32::from_le_bytes(gnvs[0x0A43..0x0A47].try_into().unwrap());
    let p1pp = gnvs[0x0A47];
    let p1re = u32::from_le_bytes(gnvs[0x0A48..0x0A4C].try_into().unwrap());
    let p1rp = gnvs[0x0A4C];
    let _ = writeln!(
        out,
        "  AORUS_GNVS: P1PE(PWRG,+0x0a43)=0x{:08x} P1PP(+0x0a47)=0x{:02x} | P1RE(RSTG,+0x0a48)=0x{:08x} P1RP(+0x0a4c)=0x{:02x}",
        p1pe, p1pp, p1re, p1rp
    );
}

fn fuse_guard_ok(rb: &mut PciRootBridgeIo, bar0: u64) -> Result<(), &'static str> {
    let ctrl = rd32(rb, bar0, FUSE_CTRL);
    if is_badf(ctrl) || ctrl == 0xFFFF_FFFF {
        return Err("FUSECTRL unreadable/BADF");
    }
    if ((ctrl >> 16) & 31) != 4 || (ctrl & FUSE_CMD_MASK) != 0 {
        return Err("FUSECTRL not IDLE (state!=4 or cmd!=0)");
    }
    let crc = rd32(rb, bar0, FUSE_CRC);
    if (crc & 0xFF) != 0x55 {
        return Err("CRC_STATUS low byte != 0x55");
    }
    let dbg = rd32(rb, bar0, FUSE_DEBUG);
    if dbg != 0 && dbg != 0x0040_0000 {
        return Err("DEBUGCTRL non-normal value");
    }
    Ok(())
}

fn fuse_wait_idle(rb: &mut PciRootBridgeIo, bar0: u64) -> Result<(), &'static str> {
    for _ in 0..FUSE_SPIN_LIMIT {
        let ctrl = rd32(rb, bar0, FUSE_CTRL);
        if ((ctrl >> 16) & 31) == 4 && (ctrl & FUSE_CMD_MASK) == 0 {
            return Ok(());
        }
    }
    Err("FUSECTRL spin timeout waiting for IDLE")
}

/// Guarded 2-pass CMD_READ fuse row dump (exact ga100-ff-tools / diag-unlock.py protocol).
/// Writes ONLY FUSEADDR (latch-verified) and FUSECTRL=0x1 (CMD_READ).
/// NEVER writes CMD_WRITE, FUSEWDATA, DEBUGCTRL, or FUSEPS18.
/// Always restores original FUSEADDR on every exit path.
fn dump_fuserows_guarded(out: &mut String, gpu: &GpuFound) {
    let _ = writeln!(
        out,
        "\n--- SECTION J: GUARDED 2-PASS FUSE ROW DUMP (CMD_READ ONLY, 0x000..0x2FF) ---"
    );
    if !gpu.bar0_ok {
        let _ = writeln!(out, "  ABORT: BAR0 not accessible.");
        return;
    }

    let mut rb = match unsafe {
        boot::open_protocol::<PciRootBridgeIo>(
            OpenProtocolParams {
                handle: gpu.rb_handle,
                agent: boot::image_handle(),
                controller: None,
            },
            OpenProtocolAttributes::GetProtocol,
        )
    } {
        Ok(p) => p,
        Err(_) => {
            let _ = writeln!(out, "  ABORT: cannot reopen PciRootBridgeIo.");
            return;
        }
    };

    let Some(orig_cmd) = enable_mse_temp(out, &mut rb, gpu) else {
        return;
    };

    let bar0 = gpu.bar0;
    let fplm = rd32(&mut rb, bar0, FUSE_CTRL_PLM);
    if is_badf(fplm) || fplm == 0xDEAD_BEEF || ((fplm >> 4) & 1) == 0 {
        let _ = writeln!(
            out,
            "  ABORT: FUSECTRL_PLM=0x{:08x} PL0-write CLOSED (no writes performed).",
            fplm
        );
        restore_mse_temp(out, &mut rb, gpu, orig_cmd);
        return;
    }

    if let Err(e) = fuse_guard_ok(&mut rb, bar0) {
        let _ = writeln!(out, "  ABORT precheck: {} (no writes performed).", e);
        restore_mse_temp(out, &mut rb, gpu, orig_cmd);
        return;
    }

    let saved_addr = rd32(&mut rb, bar0, FUSE_ADDR);
    if saved_addr > 0x33F {
        let _ = writeln!(
            out,
            "  ABORT: resting FUSEADDR=0x{:08x} outside 0..0x33F (no writes performed).",
            saved_addr
        );
        restore_mse_temp(out, &mut rb, gpu, orig_cmd);
        return;
    }

    let iff = rd32(&mut rb, bar0, FUSE_IFF);
    let _ = writeln!(
        out,
        "  PRECHECK OK: FUSECTRL_PLM=0x{:08x} saved_FUSEADDR=0x{:03x} IFF_RECORD=0x{:08x}",
        fplm, saved_addr, iff
    );

    let mut pass0 = Vec::with_capacity(FUSE_ROWS_GA10X as usize);
    let mut pass1 = Vec::with_capacity(FUSE_ROWS_GA10X as usize);
    let mut fail_msg: Option<String> = None;

    for pass in 0..2 {
        let buf = if pass == 0 { &mut pass0 } else { &mut pass1 };
        for row in 0..FUSE_ROWS_GA10X {
            if let Err(e) = fuse_guard_ok(&mut rb, bar0) {
                fail_msg = Some(format!("pass {} row 0x{:03x}: {}", pass + 1, row, e));
                break;
            }
            if !wr32(&mut rb, bar0, FUSE_ADDR, row) {
                fail_msg = Some(format!("pass {} row 0x{:03x}: FUSEADDR write err", pass + 1, row));
                break;
            }
            if rd32(&mut rb, bar0, FUSE_ADDR) != row && row != 0 {
                fail_msg = Some(format!("pass {} row 0x{:03x}: FUSEADDR did not latch", pass + 1, row));
                break;
            }
            if !wr32(&mut rb, bar0, FUSE_CTRL, FUSE_CMD_READ) {
                fail_msg = Some(format!("pass {} row 0x{:03x}: CMD_READ write err", pass + 1, row));
                break;
            }
            if let Err(e) = fuse_wait_idle(&mut rb, bar0) {
                fail_msg = Some(format!("pass {} row 0x{:03x}: {}", pass + 1, row, e));
                break;
            }
            let val = rd32(&mut rb, bar0, FUSE_RDATA);
            if is_badf(val) {
                fail_msg = Some(format!("pass {} row 0x{:03x}: FUSERDATA=0x{:08x}", pass + 1, row, val));
                break;
            }
            buf.push(val);
        }
        if fail_msg.is_some() {
            break;
        }
    }

    let _ = wr32(&mut rb, bar0, FUSE_ADDR, saved_addr);
    let after_addr = rd32(&mut rb, bar0, FUSE_ADDR);
    let after_ctrl = rd32(&mut rb, bar0, FUSE_CTRL);
    let restored = after_addr == saved_addr;
    restore_mse_temp(out, &mut rb, gpu, orig_cmd);

    let _ = writeln!(
        out,
        "  POST-DUMP: FUSECTRL=0x{:08x} FUSEADDR=0x{:03x} restored={}",
        after_ctrl, after_addr, restored
    );

    if let Some(msg) = fail_msg {
        let _ = writeln!(out, "  FUSEROWS_ABORT: {}", msg);
    } else {
        let mut mismatches = 0u32;
        let mut nonzero = 0u32;
        for i in 0..pass0.len() {
            if pass0[i] != pass1[i] {
                mismatches += 1;
            }
            if pass0[i] != 0 {
                nonzero += 1;
            }
        }
        let _ = writeln!(
            out,
            "  FUSEROWS_OK: {} rows read x2 passes | mismatches={} | nonzero_rows={}",
            pass0.len(),
            mismatches,
            nonzero
        );
        println!(
            "  FUSEROWS OK: {} rows x2 | mismatches={} | restored={}",
            pass0.len(),
            mismatches,
            restored
        );
    }

    for (idx, chunk) in pass0.chunks(8).enumerate() {
        let base_row = idx * 8;
        let _ = write!(out, "  ROW 0x{:03x}:", base_row);
        for &v in chunk {
            let _ = write!(out, " {:08x}", v);
        }
        let _ = writeln!(out);
    }
}

fn save_dump_to_usb(content: &str, rotate_backup: bool) -> Result<usize, String> {
    let sfs = boot::get_image_file_system(boot::image_handle())
        .map_err(|e| format!("get_image_file_system: {:?}", e))?;
    let mut fs = FileSystem::new(sfs);

    let main_path = cstr16!("\\ga104m_preos_dump.txt");
    let prev_path = cstr16!("\\ga104m_preos_dump_prev.txt");

    if rotate_backup && fs.try_exists(main_path).unwrap_or(false) {
        let _ = fs.remove_file(prev_path);
        let _ = fs.rename(main_path, prev_path);
    }

    fs.write(main_path, content.as_bytes())
        .map_err(|e| format!("write failed: {:?}", e))?;
    Ok(content.len())
}

fn usb_trigger_exists() -> bool {
    let Ok(sfs) = boot::get_image_file_system(boot::image_handle()) else {
        return false;
    };
    let mut fs = FileSystem::new(sfs);
    fs.try_exists(cstr16!("\\dump_fuserows.txt")).unwrap_or(false)
}

fn wait_key() -> Option<Key> {
    let key_event = system::with_stdin(|stdin| stdin.wait_for_key_event().ok())?;
    let _ = boot::wait_for_event(&mut [key_event]);
    system::with_stdin(|stdin| stdin.read_key().ok().flatten())
}

#[entry]
fn main() -> Status {
    let _ = uefi::helpers::init();

    println!("================================================================");
    println!(" GA104M Pre-OS UEFI Register & Fuse-Row Helper v{}", VERSION);
    println!(" 100% READ-ONLY default | ZERO OTP burn | ZERO SPI write");
    println!("================================================================");

    let mut report = String::with_capacity(32 * 1024);
    let _ = writeln!(
        report,
        "===== GA104M Pre-OS UEFI Diagnostic Dump v{} =====",
        VERSION
    );
    let _ = writeln!(
        report,
        "UEFI Firmware Vendor: {} (rev 0x{:08x}) | UEFI spec: {:?}",
        system::firmware_vendor(),
        system::firmware_revision(),
        system::uefi_revision()
    );

    println!("[1/3] Scanning PCI bus for NVIDIA GPUs...");
    let gpus = find_nvidia_gpus(&mut report);
    if gpus.is_empty() {
        println!("  WARNING: No NVIDIA GPU found on PCI buses 0..32!");
        let _ = writeln!(report, "WARNING: No NVIDIA GPU found on PCI buses 0..32!");
    } else {
        println!("  Found {} NVIDIA GPU(s). Dumping cold pre-OS registers...", gpus.len());
        for gpu in &gpus {
            dump_gpu_readonly(&mut report, gpu);
        }
    }

    println!("[2/3] Inspecting ACPI DSDT / GNVS (AORUS P1PE/P1RE)...");
    dump_acpi_gnvs(&mut report);

    let auto_fuserows = usb_trigger_exists();
    let mut fuserows_done = false;
    if auto_fuserows && !gpus.is_empty() {
        println!("[2b] \\dump_fuserows.txt detected -> running guarded 2-pass CMD_READ...");
        dump_fuserows_guarded(&mut report, &gpus[0]);
        fuserows_done = true;
    }

    println!("[3/3] Saving \\ga104m_preos_dump.txt to USB root...");
    match save_dump_to_usb(&report, true) {
        Ok(n) => println!("  SAVED OK: \\ga104m_preos_dump.txt ({} bytes)", n),
        Err(e) => println!("  SAVE ERROR: {}", e),
    }

    println!();
    if !fuserows_done && !gpus.is_empty() {
        println!("Options:");
        println!("  [F] Run guarded 2-pass CMD_READ 768 fuse rows (safe, restores FUSEADDR)");
    } else {
        println!("Options:");
    }
    println!("  [R] Reboot system");
    println!("  [Enter / Esc] Exit back to UEFI Boot Manager");

    let key_f_lo = Char16::try_from('f').unwrap();
    let key_f_hi = Char16::try_from('F').unwrap();
    let key_r_lo = Char16::try_from('r').unwrap();
    let key_r_hi = Char16::try_from('R').unwrap();
    let key_cr = Char16::try_from('\r').unwrap();

    loop {
        match wait_key() {
            Some(Key::Printable(c)) if (c == key_f_lo || c == key_f_hi) && !fuserows_done && !gpus.is_empty() => {
                println!("Running guarded 2-pass CMD_READ (0x000..0x2FF)...");
                dump_fuserows_guarded(&mut report, &gpus[0]);
                fuserows_done = true;
                match save_dump_to_usb(&report, false) {
                    Ok(n) => println!("UPDATED OK: \\ga104m_preos_dump.txt ({} bytes)", n),
                    Err(e) => println!("SAVE ERROR: {}", e),
                }
                println!("Done! Press [R] to reboot or [Enter/Esc] to exit.");
            }
            Some(Key::Printable(c)) if c == key_r_lo || c == key_r_hi => {
                println!("Rebooting...");
                runtime::reset(ResetType::COLD, Status::SUCCESS, None);
            }
            Some(Key::Printable(c)) if c == key_cr => break,
            Some(Key::Special(ScanCode::ESCAPE)) => break,
            _ => {}
        }
    }

    Status::SUCCESS
}
