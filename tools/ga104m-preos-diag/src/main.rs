#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;
use core::ptr::NonNull;
use core::sync::atomic::{fence, Ordering};
use core::time::Duration;
use uefi::boot::{self, AllocateType, MemoryType, OpenProtocolAttributes, OpenProtocolParams};
use uefi::fs::FileSystem;
use uefi::mem::memory_map::MemoryMap;
use uefi::prelude::*;
use uefi::proto::console::text::{Key, ScanCode};
use uefi::proto::pci::root_bridge::PciRootBridgeIo;
use uefi::proto::pci::PciIoAddress;
use uefi::runtime::{self, ResetType};
use uefi::{cstr16, guid, println, system, Char16, Guid};
use ga104m_preos_diag::{
    decode_fwsec_scratch21, decode_v3_sig_index, is_badf_poison, is_floorsweep_tpc_reg,
    is_hot_fuse_ctrl_offset, is_safe_fuse_diff_offset, is_supported_aorus_pch_board,
    patch_fwsec_dmem_dmap, GlitchServo, SoftBrownoutBracket, FUSE_ALL_PLMS, FUSE_DIFF_END_EXCL,
    FUSE_DIFF_START, PGC6_DIFF_END_EXCL, PGC6_DIFF_START, TPC_CP_OFFS, TPC_DEF_OFFS,
};

const ACPI2_GUID: Guid = guid!("8868e871-e4f1-11d3-bc22-0080c73c8881");

const VERSION: &str = "2.3.3";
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
    let cur = (rd_pci32(rb, gpu.bus, gpu.dev, gpu.fun, 0x04).unwrap_or(0) & 0xFFFF) as u16;
    if cur != orig_cmd {
        let ok = wr_pci16(rb, gpu.bus, gpu.dev, gpu.fun, 0x04, orig_cmd);
        let after = (rd_pci32(rb, gpu.bus, gpu.dev, gpu.fun, 0x04).unwrap_or(0) & 0xFFFF) as u16;
        let _ = writeln!(
            out,
            "  MSE_RESTORE: cmd -> 0x{:04x} ok={} readback=0x{:04x}",
            orig_cmd, ok, after
        );
    }
}

/// Enables BOTH MSE (0x0002) and BME (0x0004) for active Falcon/FWSEC execution so
/// GPU DMA/FBIF transactions are never blocked by PCI Bus Master Enable = 0.
fn enable_mse_bme_temp(
    out: &mut String,
    rb: &mut PciRootBridgeIo,
    gpu: &GpuFound,
) -> Option<u16> {
    let orig_cmd = (rd_pci32(rb, gpu.bus, gpu.dev, gpu.fun, 0x04).unwrap_or(0) & 0xFFFF) as u16;
    if (orig_cmd & 0x0006) == 0x0006 {
        return Some(orig_cmd);
    }
    let pmcsr = rd_pci32(rb, gpu.bus, gpu.dev, gpu.fun, 0x64).unwrap_or(0xFFFF_FFFF);
    if (pmcsr & 0x3) != 0 {
        let _ = writeln!(out, "  ABORT MSE+BME: PMCSR=0x{:08x} (GPU not in D0)", pmcsr);
        return None;
    }
    if !wr_pci16(rb, gpu.bus, gpu.dev, gpu.fun, 0x04, orig_cmd | 0x0006) {
        let _ = writeln!(out, "  ABORT MSE+BME: failed to write PCI CMD |= 0x0006");
        return None;
    }
    let now_cmd = (rd_pci32(rb, gpu.bus, gpu.dev, gpu.fun, 0x04).unwrap_or(0) & 0xFFFF) as u16;
    if (now_cmd & 0x0006) != 0x0006 {
        let _ = writeln!(out, "  ABORT MSE+BME: PCI CMD did not latch (reads 0x{:04x})", now_cmd);
        return None;
    }
    let _ = writeln!(
        out,
        "  MSE_BME_TEMP: enabled PCI CMD 0x{:04x} -> 0x{:04x} (will restore)",
        orig_cmd, now_cmd
    );
    Some(orig_cmd)
}

struct PchGpioInfo {
    sbrg: u64,
    p1pe_unlocked: bool,
    p1re_unlocked: bool,
    board_verified: bool,
    p1pe_dw0: u32,
    p1re_dw0: u32,
}

fn find_pcie_ext_cap(rb: &mut PciRootBridgeIo, bus: u8, dev: u8, fun: u8, want_id: u16) -> Option<u32> {
    let mut off = 0x100u32;
    for _ in 0..64 {
        if off < 0x100 || off >= 0x1000 || (off & 3) != 0 {
            break;
        }
        let hdr = rd_pci32(rb, bus, dev, fun, off)?;
        if hdr == 0 || hdr == 0xFFFF_FFFF {
            break;
        }
        let cap_id = (hdr & 0xFFFF) as u16;
        if cap_id == want_id {
            return Some(off);
        }
        let next = (hdr >> 20) & 0xFFC;
        if next == 0 || next == off {
            break;
        }
        off = next;
    }
    None
}

/// Locates the PCIe Resizable BAR Control register for BAR1 dynamically via Extended Cap 0x0015.
/// Falls back to 0xBC0 only if BAR1 entry is not advertised explicitly.
fn find_rebar_bar1_ctl(rb: &mut PciRootBridgeIo, bus: u8, dev: u8, fun: u8) -> u32 {
    if let Some(base) = find_pcie_ext_cap(rb, bus, dev, fun, 0x0015) {
        let ctl0 = rd_pci32(rb, bus, dev, fun, base + 0x08).unwrap_or(0);
        let num_bars = ((ctl0 >> 5) & 7).clamp(1, 6);
        for idx in 0..num_bars {
            let ctl_reg = base + 0x08 + idx * 8;
            let ctl = rd_pci32(rb, bus, dev, fun, ctl_reg).unwrap_or(0);
            if (ctl & 7) == 1 {
                return ctl_reg;
            }
        }
        return base + 0x10;
    }
    0xBC0
}

fn find_pcie_cap(rb: &mut PciRootBridgeIo, bus: u8, dev: u8, fun: u8) -> Option<u8> {
    let sts = (rd_pci32(rb, bus, dev, fun, 0x04)? >> 16) as u16;
    if (sts & 0x0010) == 0 {
        return None;
    }
    let mut ptr = (rd_pci32(rb, bus, dev, fun, 0x34)? & 0xFC) as u8;
    for _ in 0..48 {
        if ptr < 0x40 {
            break;
        }
        let hdr = rd_pci32(rb, bus, dev, fun, ptr as u32)?;
        if (hdr & 0xFF) == 0x10 {
            return Some(ptr);
        }
        ptr = ((hdr >> 8) & 0xFC) as u8;
    }
    None
}

fn wr_pci32(rb: &mut PciRootBridgeIo, bus: u8, dev: u8, fun: u8, reg: u32, val: u32) -> bool {
    let addr = if reg < 0x100 {
        PciIoAddress::new(bus, dev, fun).with_register(reg as u8)
    } else {
        PciIoAddress::new(bus, dev, fun).with_extended_register(reg)
    };
    rb.pci().write_one::<u32>(addr, val).is_ok()
}

fn find_parent_root_port(rb: &mut PciRootBridgeIo, target_bus: u8) -> Option<(u8, u8, u8)> {
    for dev in 0u8..32u8 {
        let id0 = rd_pci32(rb, 0, dev, 0, 0x00)?;
        if id0 == 0xFFFF_FFFF || id0 == 0 {
            continue;
        }
        let multi = ((rd_pci32(rb, 0, dev, 0, 0x0C).unwrap_or(0) >> 16) & 0x80) != 0;
        let max_fun = if multi { 8u8 } else { 1u8 };
        for fun in 0u8..max_fun {
            let id = rd_pci32(rb, 0, dev, fun, 0x00).unwrap_or(0xFFFF_FFFF);
            if id == 0xFFFF_FFFF || id == 0 {
                continue;
            }
            let cls = ((rd_pci32(rb, 0, dev, fun, 0x08).unwrap_or(0) >> 24) & 0xFF) as u8;
            if cls == 0x06 {
                let bn = rd_pci32(rb, 0, dev, fun, 0x18).unwrap_or(0);
                let sec = ((bn >> 8) & 0xFF) as u8;
                let sub = ((bn >> 16) & 0xFF) as u8;
                if target_bus >= sec && target_bus <= sub {
                    return Some((0, dev, fun));
                }
            }
        }
    }
    None
}

/// Step 1 safe diagnostic: Pure PERST# pulse on P1RE (0xFD6D0920) ONLY.
/// Uses the motherboard's own Intel ADL PEG1 DL23 (0xE0 bit 18) -> P1RE LOW (50 ms)
/// -> P1RE HIGH -> L23D (0xE0 bit 19) sequence from DSDT/SSDT_Opt2Tabl.
/// Does NOT touch P1PE (dGPU_PWR_EN / power rails) and NEVER calls CMD_WRITE.
/// Verifies whether P1RE physically triggers GPU POR FUSE_SENSE (FUSEADDR 0x101 -> 0x23f).
fn test_pure_perst_pulse(out: &mut String, gpu: &GpuFound, pch: &PchGpioInfo) {
    let _ = writeln!(
        out,
        "\n--- SECTION L: STEP 1 PURE PERST# PULSE TEST (P1RE 0xFD6D0920 ONLY, POWER UNTOUCHED) ---"
    );
    if !pch.board_verified || !pch.p1re_unlocked || pch.sbrg != 0xFD00_0000 {
        let _ = writeln!(out, "  ABORT: unsupported board or P1RE locked (refusing PCH GPIO write).");
        return;
    }
    if (pch.p1re_dw0 & 1) != 1 || ((pch.p1re_dw0 >> 8) & 1) != 0 || ((pch.p1re_dw0 >> 10) & 7) != 0 {
        let _ = writeln!(
            out,
            "  ABORT: unexpected P1RE DW0=0x{:08x} (expect TX=1, TXDIS=0, PMODE=0).",
            pch.p1re_dw0
        );
        return;
    }
    let _ = writeln!(
        out,
        "  P1PE_GUARD_PRE: dw0=0x{:08x} (unlocked={}, UNTOUCHED in Step 1)",
        pch.p1pe_dw0, pch.p1pe_unlocked
    );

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

    let Some((rp_b, rp_d, rp_f)) = find_parent_root_port(&mut rb, gpu.bus) else {
        let _ = writeln!(out, "  ABORT: parent root port for bus {:02x} not found.", gpu.bus);
        return;
    };
    let rp_pcie = find_pcie_cap(&mut rb, rp_b, rp_d, rp_f);
    let rp_e0_pre = rd_pci32(&mut rb, rp_b, rp_d, rp_f, 0xE0).unwrap_or(0);
    let rp_lnk_pre = rp_pcie
        .and_then(|cap| rd_pci32(&mut rb, rp_b, rp_d, rp_f, (cap as u32) + 0x10))
        .unwrap_or(0);
    let _ = writeln!(
        out,
        "  PARENT_RP {:02x}:{:02x}.{} pcie_cap={:?} E0_pre=0x{:08x} LNK_pre=0x{:08x}",
        rp_b, rp_d, rp_f, rp_pcie, rp_e0_pre, rp_lnk_pre
    );

    // 1. Save GPU PCI config space BARs & ReBAR before PERST#
    let saved_bar0 = rd_pci32(&mut rb, gpu.bus, gpu.dev, gpu.fun, 0x10).unwrap_or(0);
    let saved_bar1_lo = rd_pci32(&mut rb, gpu.bus, gpu.dev, gpu.fun, 0x14).unwrap_or(0);
    let saved_bar1_hi = rd_pci32(&mut rb, gpu.bus, gpu.dev, gpu.fun, 0x18).unwrap_or(0);
    let saved_bar3_lo = rd_pci32(&mut rb, gpu.bus, gpu.dev, gpu.fun, 0x1C).unwrap_or(0);
    let saved_bar3_hi = rd_pci32(&mut rb, gpu.bus, gpu.dev, gpu.fun, 0x20).unwrap_or(0);
    let rebar_ctl_reg = find_rebar_bar1_ctl(&mut rb, gpu.bus, gpu.dev, gpu.fun);
    let saved_rebar_ctl = rd_pci32(&mut rb, gpu.bus, gpu.dev, gpu.fun, rebar_ctl_reg).unwrap_or(0);

    // 2. Plant non-destructive sentinel FUSEADDR = 0x101 (proves POR FUSE_SENSE re-runs!)
    let mut sentinel_ok = false;
    let mut faddr_pre = 0x23Fu32;
    if let Some(orig_cmd) = enable_mse_temp(out, &mut rb, gpu) {
        let fplm = rd32(&mut rb, gpu.bar0, FUSE_CTRL_PLM);
        faddr_pre = rd32(&mut rb, gpu.bar0, FUSE_ADDR);
        if !is_badf(fplm) && ((fplm >> 4) & 1) == 1 {
            let _ = wr32(&mut rb, gpu.bar0, FUSE_ADDR, 0x101);
            let rb_addr = rd32(&mut rb, gpu.bar0, FUSE_ADDR);
            sentinel_ok = rb_addr == 0x101;
            let _ = writeln!(
                out,
                "  SENTINEL: FUSEADDR 0x{:03x} -> 0x{:03x} (ok={})",
                faddr_pre, rb_addr, sentinel_ok
            );
        }
        restore_mse_temp(out, &mut rb, gpu, orig_cmd);
    }

    // 3. Clean Intel ADL PEG1 DL23 (cfg 0xE0 bit 18 = L23E, matches DSDT RL23 / GC6I)
    let _ = wr_pci32(&mut rb, rp_b, rp_d, rp_f, 0xE0, rp_e0_pre | (1u32 << 18));
    let mut l23e_done = false;
    for _ in 0..8 {
        boot::stall(Duration::from_millis(8));
        let e0 = rd_pci32(&mut rb, rp_b, rp_d, rp_f, 0xE0).unwrap_or(0);
        if (e0 & (1u32 << 18)) == 0 {
            l23e_done = true;
            break;
        }
    }
    let rp_lnk_l23 = rp_pcie
        .and_then(|cap| rd_pci32(&mut rb, rp_b, rp_d, rp_f, (cap as u32) + 0x10))
        .unwrap_or(0);

    // 4. Assert PERST# LOW (P1RE bit 0: 1 -> 0) for 50 ms, then deassert HIGH (0 -> 1)
    let p1pe_addr = (pch.sbrg + 0x006D_0900) as *const u32;
    let p1re_addr = (pch.sbrg + 0x006D_0920) as *mut u32;
    let dw0_before = unsafe { core::ptr::read_volatile(p1re_addr) };
    let dw0_assert = dw0_before & !1u32;
    let dw0_release = dw0_before | 1u32;

    println!("  [PERST#] DL23(ok={}) -> Asserting P1RE LOW (50 ms)... power UNTOUCHED", l23e_done);
    unsafe { core::ptr::write_volatile(p1re_addr, dw0_assert) };
    let dw0_during = unsafe { core::ptr::read_volatile(p1re_addr) };
    boot::stall(Duration::from_millis(50));
    // Read Root Port LNKSTA during PERST# (avoids sending a downstream UR TLP to resetting GPU)
    let rp_lnk_during = rp_pcie
        .and_then(|cap| rd_pci32(&mut rb, rp_b, rp_d, rp_f, (cap as u32) + 0x10))
        .unwrap_or(0);

    unsafe { core::ptr::write_volatile(p1re_addr, dw0_release) };
    let dw0_after = unsafe { core::ptr::read_volatile(p1re_addr) };
    let p1pe_after = unsafe { core::ptr::read_volatile(p1pe_addr) };
    boot::stall(Duration::from_millis(10));

    // 5. Clean Intel ADL PEG1 L23D (cfg 0xE0 bit 19 = L23R, matches DSDT RLA_ / GC6O)
    let e0_cur = rd_pci32(&mut rb, rp_b, rp_d, rp_f, 0xE0).unwrap_or(0);
    let _ = wr_pci32(&mut rb, rp_b, rp_d, rp_f, 0xE0, e0_cur | (1u32 << 19));
    let mut l23r_done = false;
    for _ in 0..8 {
        boot::stall(Duration::from_millis(8));
        let e0 = rd_pci32(&mut rb, rp_b, rp_d, rp_f, 0xE0).unwrap_or(0);
        if (e0 & (1u32 << 19)) == 0 {
            l23r_done = true;
            break;
        }
    }
    let _ = writeln!(
        out,
        "  PERST_GPIO: l23e_ok={} l23r_ok={} before=0x{:08x} assert=0x{:08x} release=0x{:08x} | P1PE_after=0x{:08x} (unchanged={})",
        l23e_done,
        l23r_done,
        dw0_before,
        dw0_during,
        dw0_after,
        p1pe_after,
        p1pe_after == pch.p1pe_dw0
    );
    let _ = writeln!(
        out,
        "  RP_LNK_TRACE: l23=0x{:08x} during_perst=0x{:08x} (DLLLA_during={})",
        rp_lnk_l23,
        rp_lnk_during,
        (rp_lnk_during >> 29) & 1
    );

    // 6. Wait up to 1000 ms for DLLLA==1 and GPU VID:DID back (with Link Retrain fallback at 200 ms)
    let mut back_ms: Option<u32> = None;
    let mut retrained = false;
    for ms in 0u32..1000u32 {
        boot::stall(Duration::from_millis(1));
        if ms == 200 && !retrained {
            if let Some(cap) = rp_pcie {
                let lnk = rd_pci32(&mut rb, rp_b, rp_d, rp_f, (cap as u32) + 0x10).unwrap_or(0);
                if (lnk & (1 << 29)) == 0 {
                    let _ = wr_pci16(&mut rb, rp_b, rp_d, rp_f, cap + 0x10, ((lnk & 0xFFFF) as u16) | 0x0020);
                    retrained = true;
                }
            }
        }
        let dllla = rp_pcie
            .and_then(|cap| rd_pci32(&mut rb, rp_b, rp_d, rp_f, (cap as u32) + 0x10))
            .map(|v| (v & (1 << 29)) != 0)
            .unwrap_or(true);
        if !dllla {
            continue;
        }
        let id = rd_pci32(&mut rb, gpu.bus, gpu.dev, gpu.fun, 0x00).unwrap_or(0xFFFF_FFFF);
        if (id & 0xFFFF) == (gpu.vid as u32) && ((id >> 16) & 0xFFFF) == (gpu.did as u32) {
            back_ms = Some(ms + 1);
            break;
        }
    }

    let rp_lnk = rp_pcie
        .and_then(|cap| rd_pci32(&mut rb, rp_b, rp_d, rp_f, (cap as u32) + 0x10))
        .unwrap_or(0);
    let _ = writeln!(
        out,
        "  LINK_RECOVERY: back_ms={:?} retrained={} RP_LNKCTL_STA=0x{:08x}",
        back_ms, retrained, rp_lnk
    );

    if back_ms.is_none() {
        println!("  [PERST#] GPU did not return within 1000 ms (reboot [R] will restore cleanly).");
        let _ = writeln!(out, "  FAIL: GPU did not return within 1000 ms.");
        return;
    }

    // 7. Wait 30 ms for internal BROM/FWSEC/DevInit settle, then restore ReBAR & BARs
    boot::stall(Duration::from_millis(30));
    let bar0_post_raw = rd_pci32(&mut rb, gpu.bus, gpu.dev, gpu.fun, 0x10).unwrap_or(0);
    if saved_rebar_ctl != 0 && saved_rebar_ctl != 0xFFFF_FFFF {
        let _ = wr_pci32(&mut rb, gpu.bus, gpu.dev, gpu.fun, rebar_ctl_reg, saved_rebar_ctl);
    }
    let _ = wr_pci32(&mut rb, gpu.bus, gpu.dev, gpu.fun, 0x10, saved_bar0);
    let _ = wr_pci32(&mut rb, gpu.bus, gpu.dev, gpu.fun, 0x14, saved_bar1_lo);
    let _ = wr_pci32(&mut rb, gpu.bus, gpu.dev, gpu.fun, 0x18, saved_bar1_hi);
    let _ = wr_pci32(&mut rb, gpu.bus, gpu.dev, gpu.fun, 0x1C, saved_bar3_lo);
    let _ = wr_pci32(&mut rb, gpu.bus, gpu.dev, gpu.fun, 0x20, saved_bar3_hi);
    let bar0_restored = rd_pci32(&mut rb, gpu.bus, gpu.dev, gpu.fun, 0x10).unwrap_or(0);
    let _ = writeln!(
        out,
        "  BAR_RESTORE: post_perst_BAR0=0x{:08x} -> restored_BAR0=0x{:08x}",
        bar0_post_raw, bar0_restored
    );

    if let Some(orig_cmd) = enable_mse_temp(out, &mut rb, gpu) {
        let boot0 = rd32(&mut rb, gpu.bar0, 0x0000_0000);
        let fctrl = rd32(&mut rb, gpu.bar0, FUSE_CTRL);
        let faddr = rd32(&mut rb, gpu.bar0, FUSE_ADDR);
        let crc = rd32(&mut rb, gpu.bar0, FUSE_CRC);
        let dsov = rd32(&mut rb, gpu.bar0, 0x0082_0084);
        let rdis = rd32(&mut rb, gpu.bar0, 0x0082_1058);
        let g0_opt = rd32(&mut rb, gpu.bar0, 0x0082_0760);
        let g0_stat = rd32(&mut rb, gpu.bar0, 0x0082_0C38);
        let scpm_c = rd32(&mut rb, gpu.bar0, 0x0082_5894);
        let scpm_m = rd32(&mut rb, gpu.bar0, 0x0082_5898);
        let pod_m = rd32(&mut rb, gpu.bar0, 0x0082_58A0);
        let pgood_r = rd32(&mut rb, gpu.bar0, 0x0011_8024);
        if faddr != faddr_pre && !is_badf(faddr) {
            let _ = wr32(&mut rb, gpu.bar0, FUSE_ADDR, faddr_pre);
        }
        restore_mse_temp(out, &mut rb, gpu, orig_cmd);

        let por_resensed = sentinel_ok && !is_badf(faddr) && faddr != 0x101;
        let _ = writeln!(
            out,
            "  POST_PERST: BOOT0=0x{:08x} FUSECTRL=0x{:08x} FUSEADDR=0x{:03x} (POR_RESENSED={}) CRC=0x{:04x} DSOV={} RESENSE_DIS={} G0_OPT=0x{:x} G0_STAT=0x{:x} SCPM_C=0x{:08x} SCPM_M=0x{:08x} POD_M=0x{:08x} PGOOD_RAW=0x{:04x}",
            boot0, fctrl, faddr, por_resensed, crc, dsov, rdis, g0_opt, g0_stat, scpm_c, scpm_m, pod_m, pgood_r
        );
        println!(
            "  [PERST#] OK ({:?} ms) | FUSEADDR=0x{:03x} (POR_RESENSED={}) | CRC=0x{:04x} DSOV={} G0_OPT=0x{:x}",
            back_ms, faddr, por_resensed, crc, dsov, g0_opt
        );
    }
}

#[derive(Clone, Copy)]
struct SavedGpuBars {
    cmd: u16,
    cache_lat: u16,
    bar0: u32,
    bar1_lo: u32,
    bar1_hi: u32,
    bar3_lo: u32,
    bar3_hi: u32,
    bar5: u32,
    subsys: u32,
    rom_bar: u32,
    int_line_pin: u16,
    rebar_ctl_reg: u32,
    rebar_ctl: u32,
    pcie_cap: Option<u8>,
    devctl: u16,
    lnkctl: u16,
    lnkctl2: u16,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PowerCycleOutcome {
    Aborted,
    NoReturn,
    Normal,
    GlitchHit,
}

fn capture_gpu_bars(rb: &mut PciRootBridgeIo, gpu: &GpuFound) -> SavedGpuBars {
    let pcie_cap = find_pcie_cap(rb, gpu.bus, gpu.dev, gpu.fun);
    let (devctl, lnkctl, lnkctl2) = if let Some(cap) = pcie_cap {
        let dc = (rd_pci32(rb, gpu.bus, gpu.dev, gpu.fun, (cap as u32) + 0x08).unwrap_or(0) & 0xFFFF) as u16;
        let lc = (rd_pci32(rb, gpu.bus, gpu.dev, gpu.fun, (cap as u32) + 0x10).unwrap_or(0) & 0xFFFF) as u16;
        let lc2 = (rd_pci32(rb, gpu.bus, gpu.dev, gpu.fun, (cap as u32) + 0x30).unwrap_or(0) & 0xFFFF) as u16;
        (dc, lc, lc2)
    } else {
        (0, 0, 0)
    };
    let rebar_ctl_reg = find_rebar_bar1_ctl(rb, gpu.bus, gpu.dev, gpu.fun);
    SavedGpuBars {
        cmd: (rd_pci32(rb, gpu.bus, gpu.dev, gpu.fun, 0x04).unwrap_or(0) & 0xFFFF) as u16,
        cache_lat: (rd_pci32(rb, gpu.bus, gpu.dev, gpu.fun, 0x0C).unwrap_or(0) & 0xFFFF) as u16,
        bar0: rd_pci32(rb, gpu.bus, gpu.dev, gpu.fun, 0x10).unwrap_or(gpu.bar0 as u32),
        bar1_lo: rd_pci32(rb, gpu.bus, gpu.dev, gpu.fun, 0x14).unwrap_or(0),
        bar1_hi: rd_pci32(rb, gpu.bus, gpu.dev, gpu.fun, 0x18).unwrap_or(0),
        bar3_lo: rd_pci32(rb, gpu.bus, gpu.dev, gpu.fun, 0x1C).unwrap_or(0),
        bar3_hi: rd_pci32(rb, gpu.bus, gpu.dev, gpu.fun, 0x20).unwrap_or(0),
        bar5: rd_pci32(rb, gpu.bus, gpu.dev, gpu.fun, 0x24).unwrap_or(0),
        subsys: rd_pci32(rb, gpu.bus, gpu.dev, gpu.fun, 0x2C).unwrap_or(gpu.subsys),
        rom_bar: rd_pci32(rb, gpu.bus, gpu.dev, gpu.fun, 0x30).unwrap_or(0),
        int_line_pin: (rd_pci32(rb, gpu.bus, gpu.dev, gpu.fun, 0x3C).unwrap_or(0) & 0xFFFF) as u16,
        rebar_ctl_reg,
        rebar_ctl: rd_pci32(rb, gpu.bus, gpu.dev, gpu.fun, rebar_ctl_reg).unwrap_or(0),
        pcie_cap,
        devctl,
        lnkctl,
        lnkctl2,
    }
}

/// Restores full BIOS POST PCI config space on 01:00.0 (ReBAR, BAR0..5, ROM, CacheLine,
/// IntLine, OEM SUBSYS alias 0x40 if lost, PCIe DEVCTL/LNKCTL/LNKCTL2, PCI CMD) and
/// optionally triggers a gentle Root Port Link Retrain (LTSSM Recovery, does NOT reset GPU).
fn restore_gpu_pci_full(
    out: &mut String,
    rb: &mut PciRootBridgeIo,
    gpu: &GpuFound,
    bars: &SavedGpuBars,
    try_retrain: bool,
) {
    // 1. Quiet PCI CMD during BAR reprogramming
    let _ = wr_pci16(rb, gpu.bus, gpu.dev, gpu.fun, 0x04, 0x0000);

    // 2. ReBAR control MUST precede BAR1 programming
    if bars.rebar_ctl != 0 && bars.rebar_ctl != 0xFFFF_FFFF {
        let _ = wr_pci32(rb, gpu.bus, gpu.dev, gpu.fun, bars.rebar_ctl_reg, bars.rebar_ctl);
    }
    let _ = wr_pci32(rb, gpu.bus, gpu.dev, gpu.fun, 0x10, bars.bar0);
    let _ = wr_pci32(rb, gpu.bus, gpu.dev, gpu.fun, 0x14, bars.bar1_lo);
    let _ = wr_pci32(rb, gpu.bus, gpu.dev, gpu.fun, 0x18, bars.bar1_hi);
    let _ = wr_pci32(rb, gpu.bus, gpu.dev, gpu.fun, 0x1C, bars.bar3_lo);
    let _ = wr_pci32(rb, gpu.bus, gpu.dev, gpu.fun, 0x20, bars.bar3_hi);
    if bars.bar5 != 0 && bars.bar5 != 0xFFFF_FFFF {
        let _ = wr_pci32(rb, gpu.bus, gpu.dev, gpu.fun, 0x24, bars.bar5);
    }
    if bars.rom_bar != 0 && bars.rom_bar != 0xFFFF_FFFF {
        let _ = wr_pci32(rb, gpu.bus, gpu.dev, gpu.fun, 0x30, bars.rom_bar);
    }
    let _ = wr_pci16(rb, gpu.bus, gpu.dev, gpu.fun, 0x0C, bars.cache_lat);
    let _ = wr_pci16(rb, gpu.bus, gpu.dev, gpu.fun, 0x3C, bars.int_line_pin);

    // 3. Restore OEM Subsystem Vendor/Device ID via NVIDIA NV_XVE_SUBSYSTEM_ALIAS (0x40) if cleared
    let subsys_pre = rd_pci32(rb, gpu.bus, gpu.dev, gpu.fun, 0x2C).unwrap_or(0);
    let mut subsys_post = subsys_pre;
    if bars.subsys != 0 && bars.subsys != 0xFFFF_FFFF && subsys_pre != bars.subsys {
        let _ = wr_pci32(rb, gpu.bus, gpu.dev, gpu.fun, 0x40, bars.subsys);
        subsys_post = rd_pci32(rb, gpu.bus, gpu.dev, gpu.fun, 0x2C).unwrap_or(0);
        let _ = writeln!(
            out,
            "  PCI_RESTORE_SUBSYS: 0x{:08x} -> wr(0x40, 0x{:08x}) -> 0x{:08x}",
            subsys_pre, bars.subsys, subsys_post
        );
    }

    // 4. Restore GPU PCIe Capability DEVCTL (mask off FLR bit15), LNKCTL (mask off Dis/Retrain), LNKCTL2
    if let Some(cap) = bars.pcie_cap {
        let _ = wr_pci16(rb, gpu.bus, gpu.dev, gpu.fun, cap + 0x08, bars.devctl & 0x7FFF);
        let _ = wr_pci16(rb, gpu.bus, gpu.dev, gpu.fun, cap + 0x10, bars.lnkctl & 0xFFCF);
        let _ = wr_pci16(rb, gpu.bus, gpu.dev, gpu.fun, cap + 0x30, bars.lnkctl2);
    }

    // 5. Restore original BIOS POST PCI CMD (0x0000 on AORUS Optimus)
    let _ = wr_pci16(rb, gpu.bus, gpu.dev, gpu.fun, 0x04, bars.cmd);

    // 6. Optional gentle Root Port Link Retrain (LTSSM Recovery only; never resets GPU)
    if try_retrain {
        if let Some((rp_b, rp_d, rp_f)) = find_parent_root_port(rb, gpu.bus) {
            if let Some(rp_cap) = find_pcie_cap(rb, rp_b, rp_d, rp_f) {
                let rp_lnk_pre = rd_pci32(rb, rp_b, rp_d, rp_f, (rp_cap as u32) + 0x10).unwrap_or(0);
                let spd_pre = (rp_lnk_pre >> 16) & 0xF;
                if spd_pre < 4 {
                    let rp_ctl = (rp_lnk_pre & 0xFFFF) as u16;
                    let _ = wr_pci16(rb, rp_b, rp_d, rp_f, rp_cap + 0x10, rp_ctl | 0x0020);
                    for _ in 0..60 {
                        boot::stall(Duration::from_millis(1));
                        let now = rd_pci32(rb, rp_b, rp_d, rp_f, (rp_cap as u32) + 0x10).unwrap_or(0);
                        if ((now >> 27) & 1) == 0 {
                            break;
                        }
                    }
                    boot::stall(Duration::from_millis(10));
                }
                let rp_lnk_post = rd_pci32(rb, rp_b, rp_d, rp_f, (rp_cap as u32) + 0x10).unwrap_or(0);
                let _ = writeln!(
                    out,
                    "  PCI_RETRAIN_RP {:02x}:{:02x}.{}: RP_LNK 0x{:08x} -> 0x{:08x} (Gen{} x{})",
                    rp_b,
                    rp_d,
                    rp_f,
                    rp_lnk_pre,
                    rp_lnk_post,
                    (rp_lnk_post >> 16) & 0xF,
                    (rp_lnk_post >> 20) & 0x3F
                );
            }
        }
    }

    // 7. Log full restored PCI config snapshot handed to OS
    let vid_did = rd_pci32(rb, gpu.bus, gpu.dev, gpu.fun, 0x00).unwrap_or(0);
    let cmd_sts = rd_pci32(rb, gpu.bus, gpu.dev, gpu.fun, 0x04).unwrap_or(0);
    let b0 = rd_pci32(rb, gpu.bus, gpu.dev, gpu.fun, 0x10).unwrap_or(0);
    let b1l = rd_pci32(rb, gpu.bus, gpu.dev, gpu.fun, 0x14).unwrap_or(0);
    let b1h = rd_pci32(rb, gpu.bus, gpu.dev, gpu.fun, 0x18).unwrap_or(0);
    let b3l = rd_pci32(rb, gpu.bus, gpu.dev, gpu.fun, 0x1C).unwrap_or(0);
    let b3h = rd_pci32(rb, gpu.bus, gpu.dev, gpu.fun, 0x20).unwrap_or(0);
    let pmcsr = rd_pci32(rb, gpu.bus, gpu.dev, gpu.fun, 0x64).unwrap_or(0);
    let rebar = rd_pci32(rb, gpu.bus, gpu.dev, gpu.fun, bars.rebar_ctl_reg).unwrap_or(0);
    let (dc_now, lc_now, lc2_now) = if let Some(cap) = bars.pcie_cap {
        (
            rd_pci32(rb, gpu.bus, gpu.dev, gpu.fun, (cap as u32) + 0x08).unwrap_or(0),
            rd_pci32(rb, gpu.bus, gpu.dev, gpu.fun, (cap as u32) + 0x10).unwrap_or(0),
            rd_pci32(rb, gpu.bus, gpu.dev, gpu.fun, (cap as u32) + 0x30).unwrap_or(0),
        )
    } else {
        (0, 0, 0)
    };
    let _ = writeln!(
        out,
        "  HANDOFF_PCI_CFG: ID=0x{:08x} CMD_STS=0x{:08x} SUBSYS=0x{:08x} PMCSR=0x{:08x} REBAR=0x{:08x}",
        vid_did, cmd_sts, subsys_post, pmcsr, rebar
    );
    let _ = writeln!(
        out,
        "  HANDOFF_PCI_BAR: BAR0=0x{:08x} BAR1=0x{:08x}_{:08x} BAR3=0x{:08x}_{:08x} | DEVCTL=0x{:08x} LNK=0x{:08x} LNK2=0x{:08x}",
        b0, b1h, b1l, b3h, b3l, dc_now, lc_now, lc2_now
    );
}

#[inline(always)]
unsafe fn rdtsc_ordered() -> u64 {
    let lo: u32;
    let hi: u32;
    core::arch::asm!(
        "lfence",
        "rdtsc",
        out("eax") lo,
        out("edx") hi,
        options(nomem, nostack)
    );
    ((hi as u64) << 32) | (lo as u64)
}

/// Calibrates invariant x86_64 TSC in ticks/ms (kHz) using 3x 20ms stalls (takes minimum to reject IRQ jitter).
fn calibrate_tsc_khz() -> u64 {
    let mut best_dt = u64::MAX;
    for _ in 0..3 {
        let t0 = unsafe { rdtsc_ordered() };
        boot::stall(Duration::from_millis(20));
        let t1 = unsafe { rdtsc_ordered() };
        let dt = t1.wrapping_sub(t0);
        if dt > 0 && dt < best_dt {
            best_dt = dt;
        }
    }
    let khz = best_dt / 20;
    if (500_000..=10_000_000).contains(&khz) {
        khz
    } else {
        0
    }
}

/// Wrapper preserving microsecond API for legacy callers.
fn run_power_cycle_step_us(
    out: &mut String,
    gpu: &GpuFound,
    pch: &PchGpioInfo,
    bars: &SavedGpuBars,
    off_ms: u64,
    perst_delay_us: u64,
    min_l23r_after_p1pe_ms: u64,
    label: &str,
) -> PowerCycleOutcome {
    run_power_cycle_step_precise(
        out,
        gpu,
        pch,
        bars,
        off_ms,
        perst_delay_us.saturating_mul(10),
        min_l23r_after_p1pe_ms,
        0,
        label,
    )
}

/// Single guarded P1PE (dGPU_PWR_EN) + P1RE (PERST#) power cycle matching AORUS DSDT POFF/PON_.
/// Safety invariant: P1PE is ALWAYS turned ON (TX=0) BEFORE P1RE is released HIGH (TX=1).
/// `perst_delay_tenths_us` is in 0.1 us (100 ns) units.
/// When `tsc_khz > 0 && perst_delay_tenths_us <= 60_000` (<= 6 ms), executes the P1PE->P1RE
/// interval under `cli` + SBREG posted-write read-fence + `rdtsc` busy-wait (<0.1 us jitter!),
/// then immediately restores prior RFLAGS.IF.
fn run_power_cycle_step_precise(
    out: &mut String,
    gpu: &GpuFound,
    pch: &PchGpioInfo,
    bars: &SavedGpuBars,
    off_ms: u64,
    perst_delay_tenths_us: u64,
    min_l23r_after_p1pe_ms: u64,
    tsc_khz: u64,
    label: &str,
) -> PowerCycleOutcome {
    if !pch.board_verified || !pch.p1pe_unlocked || !pch.p1re_unlocked || pch.sbrg != 0xFD00_0000 {
        let _ = writeln!(out, "  [{}] ABORT: unsupported board, locked P1PE/P1RE, or unexpected SBRG.", label);
        return PowerCycleOutcome::Aborted;
    }

    let p1pe_addr = (pch.sbrg + 0x006D_0900) as *mut u32;
    let p1re_addr = (pch.sbrg + 0x006D_0920) as *mut u32;
    let p1pe_pre = unsafe { core::ptr::read_volatile(p1pe_addr) };
    let p1re_pre = unsafe { core::ptr::read_volatile(p1re_addr) };

    if (p1pe_pre & 1) != 0 || ((p1pe_pre >> 8) & 1) != 0 || ((p1pe_pre >> 10) & 7) != 0 {
        let _ = writeln!(
            out,
            "  [{}] ABORT: unexpected P1PE DW0=0x{:08x} (expect TX=0=ON, TXDIS=0, PMODE=0).",
            label, p1pe_pre
        );
        return PowerCycleOutcome::Aborted;
    }
    if (p1re_pre & 1) != 1 || ((p1re_pre >> 8) & 1) != 0 || ((p1re_pre >> 10) & 7) != 0 {
        let _ = writeln!(
            out,
            "  [{}] ABORT: unexpected P1RE DW0=0x{:08x} (expect TX=1=RUN, TXDIS=0, PMODE=0).",
            label, p1re_pre
        );
        return PowerCycleOutcome::Aborted;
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
            let _ = writeln!(out, "  [{}] ABORT: cannot reopen PciRootBridgeIo.", label);
            return PowerCycleOutcome::Aborted;
        }
    };

    let Some((rp_b, rp_d, rp_f)) = find_parent_root_port(&mut rb, gpu.bus) else {
        let _ = writeln!(out, "  [{}] ABORT: parent root port not found.", label);
        return PowerCycleOutcome::Aborted;
    };
    let rp_pcie = find_pcie_cap(&mut rb, rp_b, rp_d, rp_f);

    // Plant non-destructive sentinel FUSEADDR = 0x101 if GPU is currently online
    let mut sentinel_ok = false;
    let cur_id = rd_pci32(&mut rb, gpu.bus, gpu.dev, gpu.fun, 0x00).unwrap_or(0xFFFF_FFFF);
    if (cur_id & 0xFFFF) == (gpu.vid as u32) && ((cur_id >> 16) & 0xFFFF) == (gpu.did as u32) {
        if let Some(orig_cmd) = enable_mse_temp(out, &mut rb, gpu) {
            let fplm = rd32(&mut rb, gpu.bar0, FUSE_CTRL_PLM);
            if !is_badf(fplm) && ((fplm >> 4) & 1) == 1 {
                let _ = wr32(&mut rb, gpu.bar0, FUSE_ADDR, 0x101);
                sentinel_ok = rd32(&mut rb, gpu.bar0, FUSE_ADDR) == 0x101;
            }
            restore_mse_temp(out, &mut rb, gpu, orig_cmd);
        }
    }

    let _ = writeln!(
        out,
        "  TRY [{}] off_ms={} req={}.{}us min_l23r_ms={} tsc={} sentinel_ok={}",
        label,
        off_ms,
        perst_delay_tenths_us / 10,
        perst_delay_tenths_us % 10,
        min_l23r_after_p1pe_ms,
        tsc_khz > 0,
        sentinel_ok
    );
    println!(
        "  [STEP2:{}] off={}ms -> ON -> {}.{}us -> P1RE HIGH...",
        label,
        off_ms,
        perst_delay_tenths_us / 10,
        perst_delay_tenths_us % 10
    );

    // 1. DL23 (cfg 0xE0 bit 18) on PEG1 00:01.0
    let e0_pre = rd_pci32(&mut rb, rp_b, rp_d, rp_f, 0xE0).unwrap_or(0);
    let _ = wr_pci32(&mut rb, rp_b, rp_d, rp_f, 0xE0, e0_pre | (1u32 << 18));
    let mut l23e_ok = false;
    for _ in 0..8 {
        boot::stall(Duration::from_millis(8));
        if (rd_pci32(&mut rb, rp_b, rp_d, rp_f, 0xE0).unwrap_or(0) & (1u32 << 18)) == 0 {
            l23e_ok = true;
            break;
        }
    }

    // 2. Assert PERST# LOW (P1RE TX: 1 -> 0), wait 10 ms, then power OFF (P1PE TX: 0 -> 1)
    let p1re_low = p1re_pre & !1u32;
    let p1re_high = p1re_pre | 1u32;
    let p1pe_off = p1pe_pre | 1u32;
    let p1pe_on = p1pe_pre & !1u32;

    unsafe { core::ptr::write_volatile(p1re_addr, p1re_low) };
    boot::stall(Duration::from_millis(10));
    unsafe { core::ptr::write_volatile(p1pe_addr, p1pe_off) };
    let p1pe_during_off = unsafe { core::ptr::read_volatile(p1pe_addr) };
    let p1re_during_off = unsafe { core::ptr::read_volatile(p1re_addr) };

    // Full cooldown discharge (DSDT WOFF >= 200 ms; we use 300 ms)
    boot::stall(Duration::from_millis(off_ms));

    // 3. Power ON (P1PE TX: 1 -> 0) FIRST, then wait exact delay, then release PERST# HIGH (P1RE TX: 0 -> 1)
    let actual_tenths_us: u64;
    let p1pe_after: u32;
    let p1re_after: u32;
    if tsc_khz > 0 && perst_delay_tenths_us <= 60_000 {
        let wait_ticks = ((perst_delay_tenths_us as u128) * (tsc_khz as u128) / 10_000u128) as u64;
        let dt_ticks: u64;
        unsafe {
            let rflags: u64;
            core::arch::asm!("pushfq", "pop {}", out(reg) rflags, options(nomem));
            core::arch::asm!("cli", options(nomem, nostack));

            core::ptr::write_volatile(p1pe_addr, p1pe_on);
            // SBREG posted-write read-fence: guarantees P1PE ON reached PCH pad before T0
            p1pe_after = core::ptr::read_volatile(p1pe_addr);
            let t0 = rdtsc_ordered();
            while rdtsc_ordered().wrapping_sub(t0) < wait_ticks {
                core::hint::spin_loop();
            }
            core::ptr::write_volatile(p1re_addr, p1re_high);
            p1re_after = core::ptr::read_volatile(p1re_addr);
            dt_ticks = rdtsc_ordered().wrapping_sub(t0);

            if (rflags & 0x200) != 0 {
                core::arch::asm!("sti", options(nomem, nostack));
            }
        }
        actual_tenths_us = ((dt_ticks as u128) * 10_000u128 / (tsc_khz as u128)) as u64;
    } else {
        unsafe { core::ptr::write_volatile(p1pe_addr, p1pe_on) };
        p1pe_after = unsafe { core::ptr::read_volatile(p1pe_addr) };
        let delay_us = perst_delay_tenths_us / 10;
        if delay_us > 0 {
            boot::stall(Duration::from_micros(delay_us));
        }
        unsafe { core::ptr::write_volatile(p1re_addr, p1re_high) };
        p1re_after = unsafe { core::ptr::read_volatile(p1re_addr) };
        actual_tenths_us = perst_delay_tenths_us;
    }

    // 4. Exit L2/L3 (cfg 0xE0 bit 19 = L23R): >=10 ms after PERST# AND >= min_l23r_after_p1pe_ms after P1PE ON
    let perst_delay_us = perst_delay_tenths_us / 10;
    let min_target_us = min_l23r_after_p1pe_ms.saturating_mul(1000);
    let wait_after_perst_us = if min_target_us > perst_delay_us {
        core::cmp::max(10_000, min_target_us - perst_delay_us)
    } else {
        10_000
    };
    boot::stall(Duration::from_micros(wait_after_perst_us));
    let e0_cur = rd_pci32(&mut rb, rp_b, rp_d, rp_f, 0xE0).unwrap_or(0);
    let _ = wr_pci32(&mut rb, rp_b, rp_d, rp_f, 0xE0, e0_cur | (1u32 << 19));
    let mut l23r_ok = false;
    for _ in 0..8 {
        boot::stall(Duration::from_millis(8));
        if (rd_pci32(&mut rb, rp_b, rp_d, rp_f, 0xE0).unwrap_or(0) & (1u32 << 19)) == 0 {
            l23r_ok = true;
            break;
        }
    }

    // 5. Wait for GPU VID:DID back (500ms for decoupled micro-probes; 1500ms for full recovery)
    let max_wait_ms: u32 = if min_l23r_after_p1pe_ms >= 60 { 500 } else { 1500 };
    let mut back_ms: Option<u32> = None;
    let mut retrained = false;
    for ms in 0u32..max_wait_ms {
        boot::stall(Duration::from_millis(1));
        if ms == 250 && !retrained {
            if let Some(cap) = rp_pcie {
                let lnk = rd_pci32(&mut rb, rp_b, rp_d, rp_f, (cap as u32) + 0x10).unwrap_or(0);
                if (lnk & (1 << 29)) == 0 {
                    let _ = wr_pci16(&mut rb, rp_b, rp_d, rp_f, cap + 0x10, ((lnk & 0xFFFF) as u16) | 0x0020);
                    retrained = true;
                }
            }
        }
        let dllla = rp_pcie
            .and_then(|cap| rd_pci32(&mut rb, rp_b, rp_d, rp_f, (cap as u32) + 0x10))
            .map(|v| (v & (1 << 29)) != 0)
            .unwrap_or(true);
        if !dllla {
            continue;
        }
        let id = rd_pci32(&mut rb, gpu.bus, gpu.dev, gpu.fun, 0x00).unwrap_or(0xFFFF_FFFF);
        if (id & 0xFFFF) == (gpu.vid as u32) && ((id >> 16) & 0xFFFF) == (gpu.did as u32) {
            back_ms = Some(ms + 1);
            break;
        }
    }

    let rp_lnk = rp_pcie
        .and_then(|cap| rd_pci32(&mut rb, rp_b, rp_d, rp_f, (cap as u32) + 0x10))
        .unwrap_or(0);
    let _ = writeln!(
        out,
        "  GPIO [{}]: act={}.{}us l23e={} l23r={} P1PE(off=0x{:08x},on=0x{:08x}) P1RE(low=0x{:08x},hi=0x{:08x}) back_ms={:?} retrained={} RP_LNK=0x{:08x}",
        label,
        actual_tenths_us / 10,
        actual_tenths_us % 10,
        l23e_ok,
        l23r_ok,
        p1pe_during_off,
        p1pe_after,
        p1re_during_off,
        p1re_after,
        back_ms,
        retrained,
        rp_lnk
    );

    if back_ms.is_none() {
        let _ = writeln!(out, "  RESULT [{}]: NO_RETURN within {} ms.", label, max_wait_ms);
        println!("  [STEP2:{}] NO_RETURN within {} ms!", label, max_wait_ms);
        return PowerCycleOutcome::NoReturn;
    }

    // 6. Wait 40 ms for internal BROM/FWSEC/DevInit settle, then restore ReBAR & BARs
    boot::stall(Duration::from_millis(40));
    let bar0_raw = rd_pci32(&mut rb, gpu.bus, gpu.dev, gpu.fun, 0x10).unwrap_or(0);
    if bars.rebar_ctl != 0 && bars.rebar_ctl != 0xFFFF_FFFF {
        let _ = wr_pci32(&mut rb, gpu.bus, gpu.dev, gpu.fun, bars.rebar_ctl_reg, bars.rebar_ctl);
    }
    let _ = wr_pci32(&mut rb, gpu.bus, gpu.dev, gpu.fun, 0x10, bars.bar0);
    let _ = wr_pci32(&mut rb, gpu.bus, gpu.dev, gpu.fun, 0x14, bars.bar1_lo);
    let _ = wr_pci32(&mut rb, gpu.bus, gpu.dev, gpu.fun, 0x18, bars.bar1_hi);
    let _ = wr_pci32(&mut rb, gpu.bus, gpu.dev, gpu.fun, 0x1C, bars.bar3_lo);
    let _ = wr_pci32(&mut rb, gpu.bus, gpu.dev, gpu.fun, 0x20, bars.bar3_hi);

    let mut outcome = PowerCycleOutcome::Normal;
    if let Some(orig_cmd) = enable_mse_temp(out, &mut rb, gpu) {
        let boot0 = rd32(&mut rb, gpu.bar0, 0x0000_0000);
        let gfw_sc = rd32(&mut rb, gpu.bar0, 0x0011_8234);
        let fctrl = rd32(&mut rb, gpu.bar0, FUSE_CTRL);
        let faddr = rd32(&mut rb, gpu.bar0, FUSE_ADDR);
        let crc = rd32(&mut rb, gpu.bar0, FUSE_CRC);
        let dsov = rd32(&mut rb, gpu.bar0, 0x0082_0084);
        let rdis = rd32(&mut rb, gpu.bar0, 0x0082_1058);
        let opt_gpc = rd32(&mut rb, gpu.bar0, 0x0082_0350);
        let g0_opt = rd32(&mut rb, gpu.bar0, 0x0082_0760);
        let g0_stat = rd32(&mut rb, gpu.bar0, 0x0082_0C38);
        let mut g1_5_or = 0u32;
        for g in 1u64..6u64 {
            g1_5_or |= rd32(&mut rb, gpu.bar0, 0x0082_0760 + g * 4);
        }
        let scpm_c = rd32(&mut rb, gpu.bar0, 0x0082_5894);
        let scpm_m = rd32(&mut rb, gpu.bar0, 0x0082_5898);
        let pod_m = rd32(&mut rb, gpu.bar0, 0x0082_58A0);
        let pgood_r = rd32(&mut rb, gpu.bar0, 0x0011_8024);

        let por_resensed = sentinel_ok && !is_badf(faddr) && faddr != 0x101;
        let glitch_hit = !is_badf(boot0)
            && boot0 != 0xDEAD_BEEF
            && (crc != 0x4555
                || dsov == 0
                || rdis == 0
                || opt_gpc != 0
                || g0_opt != 0x1
                || g0_stat != 0x31
                || g1_5_or != 0
                || scpm_m != 0);

        let _ = writeln!(
            out,
            "  RESULT [{}]: rawBAR0=0x{:08x} BOOT0=0x{:08x} GFW=0x{:04x} FUSECTRL=0x{:08x} FUSEADDR=0x{:03x}(resensed={}) CRC=0x{:04x} DSOV={} RDIS={} OPT_GPC=0x{:x} G0_OPT=0x{:x} G0_STAT=0x{:x} G1_5_OR=0x{:x} SCPM_C=0x{:08x} SCPM_M=0x{:08x} POD_M=0x{:08x} PGOOD=0x{:04x} GLITCH={}",
            label, bar0_raw, boot0, gfw_sc, fctrl, faddr, por_resensed, crc, dsov, rdis, opt_gpc, g0_opt, g0_stat, g1_5_or, scpm_c, scpm_m, pod_m, pgood_r, glitch_hit
        );

        if glitch_hit {
            outcome = PowerCycleOutcome::GlitchHit;
            let _ = writeln!(out, "  !!! GLITCH / ANOMALY DETECTED ON [{}] — DUMPING FULL GPC MATRIX !!!", label);
            for g in 0u64..6u64 {
                let opt = rd32(&mut rb, gpu.bar0, 0x0082_0760 + g * 4);
                let rec = rd32(&mut rb, gpu.bar0, 0x0082_0788 + g * 4);
                let ctl = rd32(&mut rb, gpu.bar0, 0x0082_0838 + g * 4);
                let ovr = rd32(&mut rb, gpu.bar0, 0x0082_0A40 + g * 4);
                let st = rd32(&mut rb, gpu.bar0, 0x0082_0C38 + g * 4);
                let _ = writeln!(
                    out,
                    "    G{}: OPT=0x{:08x} RECONF=0x{:08x} CTRL=0x{:08x} OVR=0x{:08x} STAT=0x{:08x}",
                    g, opt, rec, ctl, ovr, st
                );
            }
            println!(
                "  !!! [STEP2:{}] GLITCH HIT !!! CRC=0x{:04x} DSOV={} G0_OPT=0x{:x} G0_STAT=0x{:x} SCPM_M=0x{:08x}",
                label, crc, dsov, g0_opt, g0_stat, scpm_m
            );
        } else {
            println!(
                "  [STEP2:{}] OK ({:?} ms) | FADDR=0x{:03x} CRC=0x{:04x} DSOV={} G0_OPT=0x{:x} POD=0x{:08x}",
                label, back_ms, faddr, crc, dsov, g0_opt, pod_m
            );
        }

        if faddr == 0x101 {
            let _ = wr32(&mut rb, gpu.bar0, FUSE_ADDR, 0x23F);
        }
        restore_mse_temp(out, &mut rb, gpu, orig_cmd);
    }

    outcome
}

fn run_step2_control(out: &mut String, gpu: &GpuFound, pch: &PchGpioInfo) -> PowerCycleOutcome {
    let _ = writeln!(
        out,
        "\n--- SECTION M: STEP 2A CONTROL POWER CYCLE (P1PE OFF 300ms -> ON -> 100ms -> P1RE HIGH) ---"
    );
    let bars = {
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
                let _ = writeln!(out, "  ABORT: cannot open PciRootBridgeIo.");
                return PowerCycleOutcome::Aborted;
            }
        };
        capture_gpu_bars(&mut rb, gpu)
    };
    let res = run_power_cycle_step_us(out, gpu, pch, &bars, 300, 100_000, 0, "CTRL_100ms");
    let _ = save_dump_to_usb(out, false);
    res
}

fn run_step2_early_perst_sweep(
    out: &mut String,
    gpu: &GpuFound,
    pch: &PchGpioInfo,
    control_already_passed: bool,
) {
    let _ = writeln!(
        out,
        "\n--- SECTION N: STEP 2B EARLY PERST# RELEASE SWEEP (P1PE OFF 300ms -> ON -> T_ms -> P1RE HIGH) ---"
    );
    let bars = {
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
                let _ = writeln!(out, "  ABORT: cannot open PciRootBridgeIo.");
                return;
            }
        };
        capture_gpu_bars(&mut rb, gpu)
    };

    let delays: &[u64] = if control_already_passed {
        &[50, 20, 10, 5, 2, 1, 0]
    } else {
        &[100, 50, 20, 10, 5, 2, 1, 0]
    };

    for &t_ms in delays {
        let lbl = format!("T_{}ms", t_ms);
        let res = run_power_cycle_step_us(out, gpu, pch, &bars, 300, t_ms * 1000, 0, &lbl);
        match res {
            PowerCycleOutcome::Normal => {
                boot::stall(Duration::from_millis(150));
            }
            PowerCycleOutcome::GlitchHit => {
                let _ = writeln!(out, "  SWEEP STOPPED: GLITCH_HIT at {}ms (state preserved!).", t_ms);
                let _ = save_dump_to_usb(out, false);
                return;
            }
            PowerCycleOutcome::NoReturn => {
                if t_ms == 100 {
                    let _ = writeln!(out, "  SWEEP ABORTED: 100ms control did not return.");
                    let _ = save_dump_to_usb(out, false);
                    return;
                }
                let _ = writeln!(out, "  BROWNOUT CLIFF at {}ms -> attempting 1x clean 100ms recovery...", t_ms);
                println!("  [SWEEP] Brownout cliff at {}ms -> running 1x clean 100ms recovery...", t_ms);
                boot::stall(Duration::from_millis(300));
                let rec = run_power_cycle_step_us(out, gpu, pch, &bars, 300, 100_000, 0, "RECOVER_100ms");
                let _ = writeln!(out, "  RECOVERY_DONE: outcome={}", match rec {
                    PowerCycleOutcome::Normal => "NORMAL",
                    PowerCycleOutcome::GlitchHit => "GLITCH_HIT",
                    PowerCycleOutcome::NoReturn => "NO_RETURN",
                    PowerCycleOutcome::Aborted => "ABORTED",
                });
                let _ = save_dump_to_usb(out, false);
                return;
            }
            PowerCycleOutcome::Aborted => {
                let _ = writeln!(out, "  SWEEP ABORTED at {}ms.", t_ms);
                let _ = save_dump_to_usb(out, false);
                return;
            }
        }
    }
    let _ = writeln!(out, "  SWEEP COMPLETE: all steps returned NORMAL.");
    println!("  [SWEEP] Complete! All steps returned NORMAL. Press [R] to reboot cleanly.");
    let _ = save_dump_to_usb(out, false);
}

/// Step 3A: Pre-FWSEC (GFW=0x0001) Full Read-Only PLM, PMGR I2C, PWM_VID & PGC6 Audit.
/// Runs 1x clean 100ms P1PE power-cycle (leaves GPU BEFORE VBIOS FWSEC/DevInit!) and dumps
/// all PLMs so we can diff GFW=0x0001 vs GFW=0x03ff (cold boot) in the same file.
fn run_prefwsec_plm_audit(out: &mut String, gpu: &GpuFound, pch: &PchGpioInfo) -> bool {
    let _ = writeln!(
        out,
        "\n=========================================================================="
    );
    let _ = writeln!(
        out,
        "--- SECTION O: PRE-FWSEC (GFW=0x0001) FULL PLM / PMGR I2C / PWM_VID AUDIT ---"
    );
    let _ = writeln!(
        out,
        "=========================================================================="
    );
    let bars = {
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
                let _ = writeln!(out, "  ABORT: cannot open PciRootBridgeIo.");
                return false;
            }
        };
        capture_gpu_bars(&mut rb, gpu)
    };

    let res = run_power_cycle_step_us(out, gpu, pch, &bars, 300, 100_000, 0, "PREFWSEC_100ms");
    if res != PowerCycleOutcome::Normal && res != PowerCycleOutcome::GlitchHit {
        let _ = writeln!(out, "  PREFWSEC ABORT: 100ms cycle did not return.");
        let _ = save_dump_to_usb(out, false);
        return false;
    }

    println!("  [PRE-FWSEC] Dumping full read-only GPU state while GFW=0x0001...");
    dump_gpu_readonly(out, gpu);

    // Extra targeted pre-FWSEC VRM / I2C / PWM_VID / PGC6 / Falcon PLM scan (100% READ-ONLY)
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
        Err(_) => return true,
    };

    if let Some(orig_cmd) = enable_mse_temp(out, &mut rb, gpu) {
        let _ = writeln!(out, "\n--- SECTION O2: PRE-FWSEC EXTRA VRM / I2C / PWM / PGC6 / FALCON SCAN (READ-ONLY) ---");
        let dump_range = |out: &mut String, rb: &mut PciRootBridgeIo, title: &str, start: u64, end: u64, show_zero: bool| {
            let _ = writeln!(out, "  [{}] 0x{:06x}..0x{:06x}:", title, start, end);
            let mut off = start;
            let mut shown = 0u32;
            let mut pl0_wr = 0u32;
            while off <= end {
                let v = rd32(rb, gpu.bar0, off);
                let bad = is_badf(v);
                if show_zero || (!bad && v != 0) {
                    let tag = if bad {
                        " [BADF]"
                    } else if (v & 0xFFFF_FF00) == 0xFFFF_FF00 || ((v & 0xFF) == 0xCF || (v & 0xFF) == 0x8F || (v & 0xFF) == 0xFF) {
                        if ((v >> 4) & 1) == 1 {
                            pl0_wr += 1;
                            " [PL0_WR_OPEN!]"
                        } else {
                            " [PLM_LOCKED]"
                        }
                    } else {
                        ""
                    };
                    let _ = writeln!(out, "    0x{:08x} = 0x{:08x}{}", off, v, tag);
                    shown += 1;
                }
                off += 4;
            }
            let _ = writeln!(out, "    (shown={} pl0_wr_open={})", shown, pl0_wr);
        };

        dump_range(out, &mut rb, "PMGR_I2C_PLMS", 0x0000_D7A0, 0x0000_D7C0, true);
        dump_range(out, &mut rb, "PMGR_GPIO_PLMS", 0x0000_D610, 0x0000_D640, false);
        dump_range(out, &mut rb, "PMGR_I2C_OVR", 0x0000_E130, 0x0000_E1B8, false);
        dump_range(out, &mut rb, "THERM_VID_PWM", 0x0002_0320, 0x0002_03C0, false);
        dump_range(out, &mut rb, "BSI_PGC6_CTRL", 0x0011_8000, 0x0011_805C, false);
        dump_range(out, &mut rb, "BSI_PGC6_PLMS", 0x0011_83D0, 0x0011_840C, true);

        let _ = writeln!(out, "  [FALCON_PREFWSEC]:");
        for &(name, off) in &[
            ("PMU_EXCI", 0x0010_A0D0u64),
            ("PMU_CPUCTL", 0x0010_A100),
            ("PMU_SCTL", 0x0010_A240),
            ("GSP_EXCI", 0x0011_00D0),
            ("GSP_CPUCTL", 0x0011_0100),
            ("GSP_SCTL", 0x0011_0240),
            ("SEC2_EXCI", 0x0084_00D0),
            ("SEC2_CPUCTL", 0x0084_0100),
            ("SEC2_SCTL", 0x0084_0240),
            ("PMGR_I2C0_PLM", 0x0000_D7A0),
            ("PMGR_I2C1_PLM", 0x0000_D7A4),
            ("PMGR_I2C2_PLM", 0x0000_D7A8),
            ("PMGR_I2C3_PLM", 0x0000_D7AC),
            ("THERM_VID0_PWM", 0x0002_032C),
            ("THERM_VID1_PWM", 0x0002_03AC),
            ("PGC6_FUSEPS18_PLM", 0x0011_83E8),
            ("PTRIM_GPC_PLM", 0x0013_6FF0),
        ] {
            let v = rd32(&mut rb, gpu.bar0, off);
            let _ = writeln!(out, "    {:<20} 0x{:08x} = 0x{:08x}", name, off, v);
        }

        restore_mse_temp(out, &mut rb, gpu, orig_cmd);
    }

    let _ = save_dump_to_usb(out, false);
    println!("  [PRE-FWSEC] Saved SECTION O/O2 to \\ga104m_preos_dump.txt!");
    true
}

/// Step 3B: Decoupled-L23R microsecond zoom around the 2..5 ms cliff down to 0 us.
/// L23R is ALWAYS held until >= 60 ms after P1PE ON so Root Port training cannot collide
/// with the ~45 ms VRM ramp; isolates pure PERST# release timing vs silicon POR/FUSE_SENSE.
fn run_step3_decoupled_us_zoom(out: &mut String, gpu: &GpuFound, pch: &PchGpioInfo) {
    let _ = writeln!(
        out,
        "\n--- SECTION P: STEP 3B DECOUPLED-L23R (60ms floor) MICROSECOND ZOOM (5000 -> 0 us) ---"
    );
    let bars = {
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
                let _ = writeln!(out, "  ABORT: cannot open PciRootBridgeIo.");
                return;
            }
        };
        capture_gpu_bars(&mut rb, gpu)
    };

    let delays_us: &[u64] = &[5000, 4000, 3500, 3000, 2500, 2000, 1500, 1000, 500, 0];
    for &t_us in delays_us {
        let lbl = format!("Z_{}us", t_us);
        let res = run_power_cycle_step_us(out, gpu, pch, &bars, 300, t_us, 60, &lbl);
        match res {
            PowerCycleOutcome::Normal => {
                boot::stall(Duration::from_millis(150));
            }
            PowerCycleOutcome::GlitchHit => {
                let _ = writeln!(out, "  ZOOM STOPPED: GLITCH_HIT at {}us (state preserved!).", t_us);
                let _ = save_dump_to_usb(out, false);
                return;
            }
            PowerCycleOutcome::NoReturn => {
                let _ = writeln!(out, "  TRUE SILICON CLIFF at {}us (even with L23R>=60ms!) -> 1x 100ms recovery...", t_us);
                println!("  [ZOOM] True silicon cliff at {}us -> running 1x 100ms recovery...", t_us);
                boot::stall(Duration::from_millis(300));
                let rec = run_power_cycle_step_us(out, gpu, pch, &bars, 300, 100_000, 0, "Z_RECOVER_100ms");
                let _ = writeln!(out, "  Z_RECOVERY_DONE: outcome={}", match rec {
                    PowerCycleOutcome::Normal => "NORMAL",
                    PowerCycleOutcome::GlitchHit => "GLITCH_HIT",
                    PowerCycleOutcome::NoReturn => "NO_RETURN",
                    PowerCycleOutcome::Aborted => "ABORTED",
                });
                let _ = save_dump_to_usb(out, false);
                return;
            }
            PowerCycleOutcome::Aborted => {
                let _ = writeln!(out, "  ZOOM ABORTED at {}us.", t_us);
                let _ = save_dump_to_usb(out, false);
                return;
            }
        }
    }
    let _ = writeln!(out, "  ZOOM COMPLETE: all decoupled-L23R steps (5000..0 us) returned NORMAL.");
    println!("  [ZOOM] Complete! All 5000..0 us steps returned NORMAL. Press [R] to reboot cleanly.");
    let _ = save_dump_to_usb(out, false);
}

/// Read-only full security, PLM, Falcon & GPC0..5 DEF/CP snapshot taken during a live glitch hit.
fn dump_glitch_security_snapshot(out: &mut String, gpu: &GpuFound, tag: &str) {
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
        Err(_) => return,
    };

    if let Some(orig_cmd) = enable_mse_temp(out, &mut rb, gpu) {
        let bar0 = gpu.bar0;
        let en_sw = rd32(&mut rb, bar0, 0x0082_0040);
        let dsov = rd32(&mut rb, bar0, 0x0082_0084);
        let rdis = rd32(&mut rb, bar0, 0x0082_1058);
        let priv_sec = rd32(&mut rb, bar0, 0x0082_0434);
        let devid_dis = rd32(&mut rb, bar0, 0x0082_0584);
        let feat_dis = rd32(&mut rb, bar0, 0x0082_03F0);
        let feat_plm = rd32(&mut rb, bar0, 0x0082_3800);
        let ps18_plm = rd32(&mut rb, bar0, 0x0011_83E8);
        let i2c2_plm = rd32(&mut rb, bar0, 0x0000_D7A8);
        let wpr_plm = rd32(&mut rb, bar0, 0x001F_A7C4);
        let pmu_ctl = rd32(&mut rb, bar0, 0x0010_A100);
        let gsp_ctl = rd32(&mut rb, bar0, 0x0011_0100);
        let sec2_ctl = rd32(&mut rb, bar0, 0x0084_0100);

        let _ = writeln!(
            out,
            "  SEC_SNAP [{}]: EN_SW=0x{:x} DSOV=0x{:x} RDIS=0x{:x} PRIV_SEC_EN=0x{:x} DEVID_DIS=0x{:x} FEAT_DIS=0x{:x}",
            tag, en_sw, dsov, rdis, priv_sec, devid_dis, feat_dis
        );
        let _ = writeln!(
            out,
            "  EXT_PLMS [{}]: FEAT=0x{:08x} PS18=0x{:08x} I2C2=0x{:08x} WPR=0x{:08x} | PMU=0x{:08x} GSP=0x{:08x} SEC2=0x{:08x}",
            tag, feat_plm, ps18_plm, i2c2_plm, wpr_plm, pmu_ctl, gsp_ctl, sec2_ctl
        );
        let _ = write!(out, "  FUSE_PLMS [{}]:", tag);
        for off in (0x0082_00D0u64..=0x0082_00FCu64).step_by(4) {
            let v = rd32(&mut rb, bar0, off);
            let _ = write!(out, " {:02x}={:08x}", off & 0xFF, v);
        }
        let _ = writeln!(out);

        let def_offs: [u64; 6] = [0x0082_05C8, 0x0082_0508, 0x0082_050C, 0x0082_0514, 0x0082_0564, 0x0082_05AC];
        let cp_offs: [u64; 6] = [0x0082_0230, 0x0082_0504, 0x0082_05F4, 0x0082_05A0, 0x0082_04C4, 0x0082_04CC];
        for g in 0u64..6u64 {
            let opt = rd32(&mut rb, bar0, 0x0082_0760 + 4 * g);
            let ctl = rd32(&mut rb, bar0, 0x0082_0838 + 4 * g);
            let ovr = rd32(&mut rb, bar0, 0x0082_0A40 + 4 * g);
            let sta = rd32(&mut rb, bar0, 0x0082_0C38 + 4 * g);
            let def = rd32(&mut rb, bar0, def_offs[g as usize]);
            let cp = rd32(&mut rb, bar0, cp_offs[g as usize]);
            if g == 0 || opt != 0 || ctl != 0 || ovr != 0 || sta != 0x30 || def != 0 || cp != 0 {
                let _ = writeln!(
                    out,
                    "    G{}: OPT=0x{:08x} CTRL=0x{:08x} OVR=0x{:08x} STAT=0x{:08x} DEF=0x{:08x} CP=0x{:08x}",
                    g, opt, ctl, ovr, sta, def, cp
                );
            }
        }
        restore_mse_temp(out, &mut rb, gpu, orig_cmd);
    }
}

/// Step 4A: Full Golden-Window Fine Map (3400 -> 2800 us, L23R>=60ms).
/// Does NOT stop on first glitch — maps every point to find the cleanest DSOV=0 / G0_OPT=0 window!
fn run_step4_golden_window_scan(out: &mut String, gpu: &GpuFound, pch: &PchGpioInfo) -> Option<u64> {
    let _ = writeln!(
        out,
        "\n=========================================================================="
    );
    let _ = writeln!(
        out,
        "--- SECTION Q: STEP 4A GOLDEN-WINDOW FULL MAP (3400 -> 2800 us, L23R>=60ms) ---"
    );
    let _ = writeln!(
        out,
        "=========================================================================="
    );
    let bars = {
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
                let _ = writeln!(out, "  ABORT: cannot open PciRootBridgeIo.");
                return None;
            }
        };
        capture_gpu_bars(&mut rb, gpu)
    };

    let points_us: &[u64] = &[3400, 3300, 3250, 3200, 3150, 3100, 3050, 3000, 2950, 2900, 2800];
    let mut best_glitch_us: Option<u64> = None;

    for &t_us in points_us {
        let lbl = format!("GW_{}us", t_us);
        let res = run_power_cycle_step_us(out, gpu, pch, &bars, 300, t_us, 60, &lbl);
        match res {
            PowerCycleOutcome::Normal => {
                boot::stall(Duration::from_millis(120));
            }
            PowerCycleOutcome::GlitchHit => {
                if best_glitch_us.is_none() {
                    best_glitch_us = Some(t_us);
                }
                dump_glitch_security_snapshot(out, gpu, &lbl);
                let _ = save_dump_to_usb(out, false);
                boot::stall(Duration::from_millis(150));
            }
            PowerCycleOutcome::NoReturn => {
                let _ = writeln!(out, "  LOWER CLIFF at {}us -> running 1x 100ms recovery and ending map.", t_us);
                println!("  [MAP] Lower cliff at {}us -> 1x 100ms recovery...", t_us);
                boot::stall(Duration::from_millis(300));
                let _ = run_power_cycle_step_us(out, gpu, pch, &bars, 300, 100_000, 0, "GW_RECOVER_100ms");
                let _ = save_dump_to_usb(out, false);
                return best_glitch_us;
            }
            PowerCycleOutcome::Aborted => {
                let _ = writeln!(out, "  MAP ABORTED at {}us.", t_us);
                let _ = save_dump_to_usb(out, false);
                return best_glitch_us;
            }
        }
    }
    let _ = writeln!(out, "  MAP COMPLETE: first_glitch_us={:?}", best_glitch_us);
    let _ = save_dump_to_usb(out, false);
    best_glitch_us
}

/// Runs strictly volatile NV_FUSE shadow override proof (ZERO OTP burn / ZERO CMD_WRITE).
/// Returns true if G0_OPT==0 && G0_STAT==0x30 (live 48/48 SM unlocked!).
fn probe_volatile_sm48_now(out: &mut String, gpu: &GpuFound, tag: &str) -> bool {
    let pre_tag = format!("BEFORE_{}", tag);
    let post_tag = format!("AFTER_{}", tag);
    dump_glitch_security_snapshot(out, gpu, &pre_tag);

    let mut unlocked = false;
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
        Err(_) => return false,
    };

    if let Some(orig_cmd) = enable_mse_temp(out, &mut rb, gpu) {
        let bar0 = gpu.bar0;

        // U1: Enable EN_SW_OVERRIDE (0x820040 = 1)
        let en_pre = rd32(&mut rb, bar0, 0x0082_0040);
        let _ = wr32(&mut rb, bar0, 0x0082_0040, 1);
        let en_post = rd32(&mut rb, bar0, 0x0082_0040);
        let _ = writeln!(out, "  [{}] U1 EN_SW_OVERRIDE (0x820040): 0x{:x} -> 0x{:x}", tag, en_pre, en_post);

        // U2: Inspect D0/D8/DC/E0 PLMs and test volatile open on D8/DC if locked
        let plm_d0 = rd32(&mut rb, bar0, 0x0082_00D0);
        let plm_d8_pre = rd32(&mut rb, bar0, 0x0082_00D8);
        let plm_dc_pre = rd32(&mut rb, bar0, 0x0082_00DC);
        let plm_e0 = rd32(&mut rb, bar0, 0x0082_00E0);
        if ((plm_dc_pre >> 4) & 1) == 0 {
            let _ = wr32(&mut rb, bar0, 0x0082_00DC, 0xFFFF_FFFF);
        }
        if ((plm_d8_pre >> 4) & 1) == 0 {
            let _ = wr32(&mut rb, bar0, 0x0082_00D8, 0xFFFF_FFFF);
        }
        let plm_d8_post = rd32(&mut rb, bar0, 0x0082_00D8);
        let plm_dc_post = rd32(&mut rb, bar0, 0x0082_00DC);
        let _ = writeln!(
            out,
            "  [{}] U2 PLMS: D0=0x{:08x} D8=0x{:08x}->0x{:08x} DC=0x{:08x}->0x{:08x} E0=0x{:08x}",
            tag, plm_d0, plm_d8_pre, plm_d8_post, plm_dc_pre, plm_dc_post, plm_e0
        );

        // U3: Volatile shadow write OPT_TPC_GPC0_DISABLE (0x820760) = 0 + clear stray G0 DEF/CP/CTRL/OVR
        let g0_opt_pre = rd32(&mut rb, bar0, 0x0082_0760);
        let g0_def_pre = rd32(&mut rb, bar0, 0x0082_05C8);
        let g0_cp_pre = rd32(&mut rb, bar0, 0x0082_0230);
        let g0_stat_pre = rd32(&mut rb, bar0, 0x0082_0C38);
        let opt_gpc_pre = rd32(&mut rb, bar0, 0x0082_0350);

        let _ = wr32(&mut rb, bar0, 0x0082_0760, 0x0000_0000);
        if opt_gpc_pre != 0 {
            let _ = wr32(&mut rb, bar0, 0x0082_0350, 0x0000_0000);
        }
        if g0_def_pre != 0 {
            let _ = wr32(&mut rb, bar0, 0x0082_05C8, 0x0000_0000);
        }
        if g0_cp_pre != 0 {
            let _ = wr32(&mut rb, bar0, 0x0082_0230, 0x0000_0000);
        }
        for g in 0u64..6u64 {
            if rd32(&mut rb, bar0, 0x0082_0838 + 4 * g) != 0 {
                let _ = wr32(&mut rb, bar0, 0x0082_0838 + 4 * g, 0x0000_0000);
            }
            if rd32(&mut rb, bar0, 0x0082_0A40 + 4 * g) != 0 {
                let _ = wr32(&mut rb, bar0, 0x0082_0A40 + 4 * g, 0x0000_0000);
            }
        }

        let g0_opt_post = rd32(&mut rb, bar0, 0x0082_0760);
        let g0_def_post = rd32(&mut rb, bar0, 0x0082_05C8);
        let g0_cp_post = rd32(&mut rb, bar0, 0x0082_0230);
        let g0_stat_post = rd32(&mut rb, bar0, 0x0082_0C38);
        let _ = writeln!(
            out,
            "  [{}] U3 VOLATILE_SHADOW_WRITE: OPT 0x{:x}->0x{:x} | DEF 0x{:x}->0x{:x} | CP 0x{:x}->0x{:x} | STAT 0x{:x}->0x{:x}",
            tag, g0_opt_pre, g0_opt_post, g0_def_pre, g0_def_post, g0_cp_pre, g0_cp_post, g0_stat_pre, g0_stat_post
        );

        // U4: Positive control on CTRL_OPT_TPC_GPC0 (0x820838): 0 -> 2 -> 0 (checks write path!)
        let ctl_pre = rd32(&mut rb, bar0, 0x0082_0838);
        let _ = wr32(&mut rb, bar0, 0x0082_0838, 0x0000_0002);
        let ctl_mid = rd32(&mut rb, bar0, 0x0082_0838);
        let stat_mid = rd32(&mut rb, bar0, 0x0082_0C38);
        let _ = wr32(&mut rb, bar0, 0x0082_0838, 0x0000_0000);
        let ctl_end = rd32(&mut rb, bar0, 0x0082_0838);
        let stat_end = rd32(&mut rb, bar0, 0x0082_0C38);
        let _ = writeln!(
            out,
            "  [{}] U4 CTRL_POS_CTRL (0x820838): 0x{:x}->0x{:x}(STAT=0x{:x})->0x{:x}(STAT=0x{:x})",
            tag, ctl_pre, ctl_mid, stat_mid, ctl_end, stat_end
        );

        if g0_opt_post == 0 && stat_end == 0x30 {
            unlocked = true;
            let _ = writeln!(out, "  *** JACKPOT [{}]: LIVE 48/48 SM (6144 CUDA) UNLOCKED IN VOLATILE SHADOWS (G0_OPT=0x0 G0_STAT=0x30) ***", tag);
            println!("  *** JACKPOT [{}]: LIVE 48/48 SM UNLOCKED! G0_OPT=0x0 G0_STAT=0x30 ***", tag);
        } else {
            println!(
                "  [{}] Probe result: G0_OPT=0x{:x} G0_STAT=0x{:x} (PLM_DC=0x{:08x})",
                tag, g0_opt_post, stat_end, plm_dc_post
            );
        }

        restore_mse_temp(out, &mut rb, gpu, orig_cmd);
    }

    dump_glitch_security_snapshot(out, gpu, &post_tag);
    let _ = save_dump_to_usb(out, false);
    unlocked
}

/// U5: PCIe Function-Level Reset (FLR) revival test right after DSOV=0 / 48SM shadow write.
/// Verifies whether FLR preserves volatile G0_OPT=0 / G0_STAT=0x30 AND wakes PMU/GSP/SEC2!
fn test_pcie_flr_revival(out: &mut String, gpu: &GpuFound, bars: &SavedGpuBars, tag: &str) {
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
        Err(_) => return,
    };

    let Some(cap) = find_pcie_cap(&mut rb, gpu.bus, gpu.dev, gpu.fun) else {
        let _ = writeln!(out, "  [{}] U5_FLR: GPU PCIe cap not found.", tag);
        return;
    };
    let devcap = rd_pci32(&mut rb, gpu.bus, gpu.dev, gpu.fun, (cap as u32) + 0x04).unwrap_or(0);
    if (devcap & (1 << 28)) == 0 {
        let _ = writeln!(out, "  [{}] U5_FLR: FLReset+ not supported (DEVCAP=0x{:08x}).", tag, devcap);
        return;
    }

    let devctl = (rd_pci32(&mut rb, gpu.bus, gpu.dev, gpu.fun, (cap as u32) + 0x08).unwrap_or(0) & 0xFFFF) as u16;
    println!("  [{}] U5_FLR: Firing PCIe FLR (cap=0x{:02x})...", tag, cap);
    let _ = wr_pci16(&mut rb, gpu.bus, gpu.dev, gpu.fun, cap + 0x08, devctl | 0x8000);
    boot::stall(Duration::from_millis(150));

    // Restore ReBAR & BARs after FLR
    if bars.rebar_ctl != 0 && bars.rebar_ctl != 0xFFFF_FFFF {
        let _ = wr_pci32(&mut rb, gpu.bus, gpu.dev, gpu.fun, bars.rebar_ctl_reg, bars.rebar_ctl);
    }
    let _ = wr_pci32(&mut rb, gpu.bus, gpu.dev, gpu.fun, 0x10, bars.bar0);
    let _ = wr_pci32(&mut rb, gpu.bus, gpu.dev, gpu.fun, 0x14, bars.bar1_lo);
    let _ = wr_pci32(&mut rb, gpu.bus, gpu.dev, gpu.fun, 0x18, bars.bar1_hi);
    let _ = wr_pci32(&mut rb, gpu.bus, gpu.dev, gpu.fun, 0x1C, bars.bar3_lo);
    let _ = wr_pci32(&mut rb, gpu.bus, gpu.dev, gpu.fun, 0x20, bars.bar3_hi);

    if let Some(orig_cmd) = enable_mse_temp(out, &mut rb, gpu) {
        let b = gpu.bar0;
        let boot0 = rd32(&mut rb, b, 0x0000_0000);
        let gfw = rd32(&mut rb, b, 0x0011_8234);
        let dsov = rd32(&mut rb, b, 0x0082_0084);
        let en_sw = rd32(&mut rb, b, 0x0082_0040);
        let g0_opt = rd32(&mut rb, b, 0x0082_0760);
        let g0_stat = rd32(&mut rb, b, 0x0082_0C38);
        let plm_dc = rd32(&mut rb, b, 0x0082_00DC);
        let pmu = rd32(&mut rb, b, 0x0010_A100);
        let gsp = rd32(&mut rb, b, 0x0011_0100);
        let sec2 = rd32(&mut rb, b, 0x0084_0100);
        restore_mse_temp(out, &mut rb, gpu, orig_cmd);
        let _ = writeln!(
            out,
            "  [{}] U5_POST_FLR: BOOT0=0x{:08x} GFW=0x{:04x} DSOV={} EN_SW={} G0_OPT=0x{:x} G0_STAT=0x{:x} PLM_DC=0x{:08x} PMU=0x{:08x} GSP=0x{:08x} SEC2=0x{:08x}",
            tag, boot0, gfw, dsov, en_sw, g0_opt, g0_stat, plm_dc, pmu, gsp, sec2
        );
        println!(
            "  [{}] U5_POST_FLR: GFW=0x{:04x} DSOV={} G0_OPT=0x{:x} G0_STAT=0x{:x} PMU=0x{:08x}",
            tag, gfw, dsov, g0_opt, g0_stat, pmu
        );
    }
    let _ = save_dump_to_usb(out, false);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HandoffMode {
    RawUnlock,
    PrivSecThenRaw,
    UnlockThenIfr,
    UnlockPrivSecIfr,
    FullFuseRestoreIfr,      // [N] PRIMARY: full NV_FUSE diff+restore (keep 48SM) + PMC_DEV + verified SEC2 IFR
    #[allow(dead_code)]
    FullFuseRestoreDsov1Ifr, // legacy variant
}

/// Snapshots all readable (non-BADF) registers in NV_FUSE (0x0082_0040..0x0082_5000)
/// while the GPU is in clean cold BIOS POST state, plus tracks offsets that read BADF5040.
/// Strictly read-only.
fn snapshot_cold_nv_fuse_full(rb: &mut PciRootBridgeIo, bar0: u64) -> (Vec<(u32, u32)>, Vec<u32>) {
    let mut snap = Vec::with_capacity(1300);
    let mut hidden_badf = Vec::with_capacity(256);
    let boot0 = rd32(rb, bar0, 0x0000_0000);
    if is_badf(boot0) || boot0 == 0xFFFF_FFFF || boot0 == 0 {
        return (snap, hidden_badf);
    }
    let mut off = 0x0082_0040u32;
    while off < 0x0082_5000u32 {
        let v = rd32(rb, bar0, off as u64);
        if !is_badf(v) && v != 0xDEAD_BEEF {
            snap.push((off, v));
        } else if v == 0xBADF_5040 {
            hidden_badf.push(off);
        }
        off += 4;
    }
    (snap, hidden_badf)
}

fn snapshot_cold_nv_fuse(rb: &mut PciRootBridgeIo, bar0: u64) -> Vec<(u32, u32)> {
    snapshot_cold_nv_fuse_full(rb, bar0).0
}

/// Logs SEC2 BROM, ROM window, KFUSE, FPF SEC2/GSP versions, PKC, and HOLD_LTSSM (read-only!).
/// Never reads KFUSE_KEYS (0x825c0c) to avoid side effects.
fn dump_boot_chain_diagnostics(out: &mut String, rb: &mut PciRootBridgeIo, b: u64, tag: &str) {
    let br_ver = rd32(rb, b, 0x0084_1658);
    let br_ret = rd32(rb, b, 0x0084_165C);
    let br_bcr = rd32(rb, b, 0x0084_1668);
    let hwcfg2 = rd32(rb, b, 0x0084_00F4);
    let e208 = rd32(rb, b, 0x0000_E208);
    let e218 = rd32(rb, b, 0x0000_E218);
    let e21c = rd32(rb, b, 0x0000_E21C);
    let e220 = rd32(rb, b, 0x0000_E220);
    let e228 = rd32(rb, b, 0x0000_E228);
    let p0 = rd32(rb, b, 0x0030_0000);
    let p1 = rd32(rb, b, 0x0030_0004);
    let p2 = rd32(rb, b, 0x0030_0008);
    let hold = rd32(rb, b, 0x0000_12E0);
    let kf_plm = rd32(rb, b, 0x0082_3B08);
    let kf_st = rd32(rb, b, 0x0082_5C00);
    let kf_err = rd32(rb, b, 0x0082_5C04);
    let kf_ks = rd32(rb, b, 0x0082_5C14);
    let leg_kf = rd32(rb, b, 0x000F_C000);
    let ifr_off_fuse = rd32(rb, b, 0x0082_11E0);
    let err_info_en = rd32(rb, b, 0x0082_4394);
    let sec_pl3 = rd32(rb, b, 0x0082_4344);
    let sec_fdis = rd32(rb, b, 0x0082_4350);
    let sec_vhr = rd32(rb, b, 0x0082_4388);
    let _ = writeln!(
        out,
        "  [{}] DIAG_BROM: VER=0x{:08x} RET=0x{:08x}(res={} ph=0x{:02x} syn=0x{:03x} info=0x{:04x}) BCR=0x{:08x} HWCFG2=0x{:08x} HOLD_LTSSM=0x{:08x}",
        tag,
        br_ver,
        br_ret,
        br_ret & 3,
        (br_ret >> 2) & 0x3F,
        (br_ret >> 8) & 0x3FF,
        (br_ret >> 16) & 0xFFFF,
        br_bcr,
        hwcfg2,
        hold
    );
    let _ = writeln!(
        out,
        "  [{}] DIAG_ROM:  E208=0x{:08x} E218=0x{:08x} E21C=0x{:08x} PLM(E220/E228)=0x{:08x}/0x{:08x} PROM=0x{:08x}:0x{:08x}:0x{:08x} FUSE_IFR_OFF=0x{:08x}",
        tag, e208, e218, e21c, e220, e228, p0, p1, p2, ifr_off_fuse
    );
    let _ = writeln!(
        out,
        "  [{}] DIAG_KFUSE: PLM=0x{:08x} STATE=0x{:08x}(done={} crc={}) ERR=0x{:08x} KEYSET=0x{:08x}(tdone={}) LEGACY_FC000=0x{:08x}",
        tag,
        kf_plm,
        kf_st,
        (kf_st >> 16) & 1,
        (kf_st >> 17) & 1,
        kf_err,
        kf_ks,
        (kf_ks >> 26) & 1,
        leg_kf
    );
    let _ = writeln!(
        out,
        "  [{}] DIAG_SEC_FPF: PL3_DIS=0x{:x} FLCN_DIS=0x{:x} VHR_DIS=0x{:x} ERR_INFO_EN=0x{:x}",
        tag, sec_pl3, sec_fdis, sec_vhr, err_info_en
    );
    // Non-zero FPF SEC2/GSP ucode version fuses & PKC fuses
    let mut s2_nz = String::new();
    for i in 0u64..16u64 {
        let v = rd32(rb, b, 0x0082_4140 + i * 4);
        if v != 0 {
            let _ = write!(s2_nz, " u{}=0x{:x}", i + 1, v);
        }
    }
    let mut gsp_nz = String::new();
    for i in 0u64..16u64 {
        let v = rd32(rb, b, 0x0082_41C0 + i * 4);
        if v != 0 {
            let _ = write!(gsp_nz, " u{}=0x{:x}", i + 1, v);
        }
    }
    let mut pkc_s = String::new();
    for off in [0x0082_0718u64, 0x0082_071C, 0x0082_0738, 0x0082_0744, 0x0082_0748, 0x0082_0754] {
        let v = rd32(rb, b, off);
        let _ = write!(pkc_s, " {:04x}=0x{:x}", off & 0xFFFF, v);
    }
    let _ = writeln!(out, "  [{}] DIAG_UCODE_PKC: SEC2=[{}] GSP=[{}] PKC=[{}]", tag, s2_nz.trim(), gsp_nz.trim(), pkc_s.trim());
}

/// Checks KFUSE_STATE (0x825C00 or legacy 0x0FC000) and triggers hardware KFUSE RESTART (bit 24)
/// if DONE==0 or CRCPASS==0 or KEYSET TRAN_DONE==0. Never touches NV_FUSE / 48 SM!
#[allow(dead_code)]
fn check_and_heal_kfuse(out: &mut String, rb: &mut PciRootBridgeIo, b: u64, tag: &str) {
    let kf_plm = rd32(rb, b, 0x0082_3B08);
    let st_new = rd32(rb, b, 0x0082_5C00);
    let ks_new = rd32(rb, b, 0x0082_5C14);
    let st_leg = rd32(rb, b, 0x000F_C000);
    let (kf_reg, st_pre, has_ks) = if !is_badf(st_new) && st_new != 0xFFFF_FFFF {
        (0x0082_5C00u64, st_new, true)
    } else if !is_badf(st_leg) && st_leg != 0xFFFF_FFFF {
        (0x000F_C000u64, st_leg, false)
    } else {
        let _ = writeln!(out, "  [{}] KFUSE_SKIP: both 0x825c00=0x{:08x} and 0x0fc000=0x{:08x} unreadable", tag, st_new, st_leg);
        return;
    };
    let done = (st_pre >> 16) & 1;
    let crc = (st_pre >> 17) & 1;
    let tdone = if has_ks && !is_badf(ks_new) { (ks_new >> 26) & 1 } else { 1 };
    let _ = writeln!(
        out,
        "  [{}] KFUSE_CHECK @0x{:06x}: PLM=0x{:08x} STATE=0x{:08x}(done={} crc={}) KEYSET=0x{:08x}(tdone={})",
        tag, kf_reg, kf_plm, st_pre, done, crc, ks_new, tdone
    );
    if done == 0 || crc == 0 || tdone == 0 {
        if kf_reg == 0x0082_5C00 && !is_badf(kf_plm) && ((kf_plm >> 4) & 1) == 0 {
            let _ = wr32(rb, b, 0x0082_3B08, 0xFFFF_FFFF);
        }
        let _ = wr32(rb, b, kf_reg, (st_pre & !(1u32 << 25)) | (1u32 << 24)); // RESTART=1, STOP=0
        let mut waited_ms = 0u32;
        for i in 1u32..=200u32 {
            boot::stall(Duration::from_millis(1));
            waited_ms = i;
            let now = rd32(rb, b, kf_reg);
            let ksn = if has_ks { rd32(rb, b, 0x0082_5C14) } else { 1 << 26 };
            if !is_badf(now) && ((now >> 16) & 3) == 3 && ((ksn >> 26) & 1) == 1 {
                break;
            }
        }
        let st_post = rd32(rb, b, kf_reg);
        let ks_post = if has_ks { rd32(rb, b, 0x0082_5C14) } else { 0 };
        let g0s = rd32(rb, b, 0x0082_0C38);
        let _ = writeln!(
            out,
            "  [{}] KFUSE_RESTART ({}ms): STATE 0x{:08x}->0x{:08x} KEYSET=0x{:08x} G0_STAT=0x{:x}",
            tag, waited_ms, st_pre, st_post, ks_post, g0s
        );
    }
}

/// Switches volatile NV_PMGR_ROM_ADDR_OFFSET (0x0000_E208) so BAR0 0x0030_0000 reads SPI slot
/// `spi_off` (0x0000 for NVGI #0 0x8024035a, or 0x2000 for NVGI #1 0x80240339). Read-only to SPI!
/// Always call BEFORE restoring NV_FUSE 0x820164 (OPT_SECURE_PMGR_ROM_WR_SECURE)!
#[allow(dead_code)]
fn select_nv_prom_slot(
    out: &mut String,
    rb: &mut PciRootBridgeIo,
    b: u64,
    spi_off: u32,
    enable_bit_for_zero: bool,
    tag: &str,
) -> bool {
    let e208_pre = rd32(rb, b, 0x0000_E208);
    let e21c_pre = rd32(rb, b, 0x0000_E21C);
    let mut want_e208 = if spi_off == 0 {
        if enable_bit_for_zero { 1u32 } else { 0u32 }
    } else {
        (spi_off & 0x00FF_FFFC) | 1u32
    };
    let _ = wr32(rb, b, 0x0000_E208, want_e208);
    if !is_badf(e21c_pre) && e21c_pre != 0 && spi_off == 0 {
        let _ = wr32(rb, b, 0x0000_E21C, 0);
    }
    boot::stall(Duration::from_micros(200));
    let mut e208_post = rd32(rb, b, 0x0000_E208);
    let mut sig = rd32(rb, b, 0x0030_0000);
    if spi_off == 0 && enable_bit_for_zero && sig != 0x4947_564E {
        want_e208 = 0u32;
        let _ = wr32(rb, b, 0x0000_E208, 0u32);
        boot::stall(Duration::from_micros(200));
        e208_post = rd32(rb, b, 0x0000_E208);
        sig = rd32(rb, b, 0x0030_0000);
    }
    let f1 = rd32(rb, b, 0x0030_0004);
    let f2 = rd32(rb, b, 0x0030_0008);
    let ok = sig == 0x4947_564E;
    let _ = writeln!(
        out,
        "  [{}] PROM_SLOT(spi=0x{:04x}): E208 0x{:08x}->0x{:08x}(want=0x{:08x}) E21C_pre=0x{:08x} => PROM=0x{:08x}:0x{:08x}:0x{:08x} ok={}",
        tag, spi_off, e208_pre, e208_post, want_e208, e21c_pre, sig, f1, f2, ok
    );
    ok
}

/// Returns true for the 6 GA102/GA104 *_DEBUG_DIS fuses so DBGMODE (HWCFG2=0x67ff) can be
/// preserved on SEC2 + GSP while restoring all other ~35 corrupted NV_FUSE shadows.
fn is_debug_dis_fuse(off: u32) -> bool {
    matches!(
        off,
        0x0082_063C
            | 0x0082_0640
            | 0x0082_0644
            | 0x0082_06FC
            | 0x0082_074C
            | 0x0082_0B98
    )
}

/// Dumps compact GFW Stage-0/Stage-1 FMC telemetry (ROM/Security Monitor, SEC2, GSP, PMU,
/// and all non-zero PBUS_SW_SCRATCH / BSI_SCRATCH / AON_SCRATCH dwords) to pinpoint exact
/// Stage-0 FMC exit/error codes if GFW_BOOT did not reach 0x03ff. Read-only!
fn dump_gfw_fmc_telemetry(out: &mut String, rb: &mut PciRootBridgeIo, b: u64, tag: &str) {
    let e208 = rd32(rb, b, 0x0000_E208);
    let e218 = rd32(rb, b, 0x0000_E218);
    let e21c = rd32(rb, b, 0x0000_E21C);
    let ltssm = rd32(rb, b, 0x0000_12E0);
    let ifr_off = rd32(rb, b, 0x0082_11E0);
    let sec_mon = rd32(rb, b, 0x0082_5800);
    let scpm_c = rd32(rb, b, 0x0082_5894);
    let scpm_m = rd32(rb, b, 0x0082_5898);
    let pod_c = rd32(rb, b, 0x0082_589C);
    let pod_m = rd32(rb, b, 0x0082_58A0);
    let gfw_plm = rd32(rb, b, 0x0011_8128);
    let gfw = rd32(rb, b, 0x0011_8234);
    let _ = writeln!(
        out,
        "  [{}] TELEM_ROM_MON: E208=0x{:08x} E218=0x{:08x} E21C=0x{:08x} LTSSM=0x{:08x} IFR_OFF=0x{:08x} GFW_PLM=0x{:08x} GFW=0x{:08x} | SEC_MON=0x{:08x} SCPM=0x{:08x}/0x{:08x} POD=0x{:08x}/0x{:08x}",
        tag, e208, e218, e21c, ltssm, ifr_off, gfw_plm, gfw, sec_mon, scpm_c, scpm_m, pod_c, pod_m
    );
    let _ = writeln!(
        out,
        "  [{}] TELEM_SEC2: MB=0x{:08x}/0x{:08x} OS=0x{:08x} RM=0x{:08x} DBG=0x{:08x} EXCI=0x{:08x} HWCFG2=0x{:08x} PSEC_MB=[0x{:08x},0x{:08x},0x{:08x},0x{:08x}] RCPU=0x{:08x} BR_RET=0x{:08x} BCR=0x{:08x}",
        tag,
        rd32(rb, b, 0x0084_0040),
        rd32(rb, b, 0x0084_0044),
        rd32(rb, b, 0x0084_0080),
        rd32(rb, b, 0x0084_0084),
        rd32(rb, b, 0x0084_0094),
        rd32(rb, b, 0x0084_00D0),
        rd32(rb, b, 0x0084_00F4),
        rd32(rb, b, 0x0084_0804),
        rd32(rb, b, 0x0084_0808),
        rd32(rb, b, 0x0084_080C),
        rd32(rb, b, 0x0084_0810),
        rd32(rb, b, 0x0084_1388),
        rd32(rb, b, 0x0084_165C),
        rd32(rb, b, 0x0084_1668)
    );
    let _ = writeln!(
        out,
        "  [{}] TELEM_GSP:  MB=0x{:08x}/0x{:08x} OS=0x{:08x} RM=0x{:08x} DBG=0x{:08x} EXCI=0x{:08x} HWCFG2=0x{:08x} CPUCTL=0x{:08x} PGSP_MB=[0x{:08x},0x{:08x},0x{:08x},0x{:08x}] RCPU=0x{:08x} BR_RET=0x{:08x} BCR=0x{:08x}",
        tag,
        rd32(rb, b, 0x0011_0040),
        rd32(rb, b, 0x0011_0044),
        rd32(rb, b, 0x0011_0080),
        rd32(rb, b, 0x0011_0084),
        rd32(rb, b, 0x0011_0094),
        rd32(rb, b, 0x0011_00D0),
        rd32(rb, b, 0x0011_00F4),
        rd32(rb, b, 0x0011_0100),
        rd32(rb, b, 0x0011_0804),
        rd32(rb, b, 0x0011_0808),
        rd32(rb, b, 0x0011_080C),
        rd32(rb, b, 0x0011_0810),
        rd32(rb, b, 0x0011_1388),
        rd32(rb, b, 0x0011_165C),
        rd32(rb, b, 0x0011_1668)
    );
    let _ = writeln!(
        out,
        "  [{}] TELEM_PMU:  MB=0x{:08x}/0x{:08x} OS=0x{:08x} RM=0x{:08x} EXCI=0x{:08x} HWCFG2=0x{:08x} CPUCTL=0x{:08x} RCPU=0x{:08x} BR_RET=0x{:08x} BCR=0x{:08x}",
        tag,
        rd32(rb, b, 0x0010_A040),
        rd32(rb, b, 0x0010_A044),
        rd32(rb, b, 0x0010_A080),
        rd32(rb, b, 0x0010_A084),
        rd32(rb, b, 0x0010_A0D0),
        rd32(rb, b, 0x0010_A0F4),
        rd32(rb, b, 0x0010_A100),
        rd32(rb, b, 0x0010_B388),
        rd32(rb, b, 0x0010_B65C),
        rd32(rb, b, 0x0010_B668)
    );

    let mut pbus_nz = String::new();
    let mut pbus_cnt = 0u32;
    let mut off = 0x0000_1400u64;
    while off <= 0x0000_14FC {
        let v = rd32(rb, b, off);
        if v != 0 && !is_badf(v) {
            let _ = write!(pbus_nz, " [{:02}]=0x{:08x}", (off - 0x0000_1400) / 4, v);
            pbus_cnt += 1;
        }
        off += 4;
    }
    let _ = writeln!(out, "  [{}] TELEM_PBUS_SCRATCH(nz={}):{}", tag, pbus_cnt, pbus_nz);

    let mut bsi_nz = String::new();
    let mut bsi_cnt = 0u32;
    off = 0x0011_80C0;
    while off <= 0x0011_80FC {
        let v = rd32(rb, b, off);
        if v != 0 && !is_badf(v) {
            let _ = write!(bsi_nz, " [0x{:04x}]=0x{:08x}", off & 0xFFFF, v);
            bsi_cnt += 1;
        }
        off += 4;
    }
    let _ = writeln!(out, "  [{}] TELEM_BSI_SCRATCH(nz={}):{}", tag, bsi_cnt, bsi_nz);

    let mut aon_nz = String::new();
    let mut aon_cnt = 0u32;
    off = 0x0011_8200;
    while off <= 0x0011_83B0 {
        let v = rd32(rb, b, off);
        if v != 0 && !is_badf(v) {
            let _ = write!(aon_nz, " [0x{:04x}]=0x{:08x}", off & 0xFFFF, v);
            aon_cnt += 1;
        }
        off += 4;
    }
    let _ = writeln!(out, "  [{}] TELEM_AON_SCRATCH(nz={}):{}", tag, aon_cnt, aon_nz);

    // FWSEC 0x3aeb..0x3d63 & PRI ring execution-depth telemetry (read-only; cross-ref nv-uefi-unlocker#169)
    let plm_d0 = rd32(rb, b, 0x0082_00D0);
    let plm_dc = rd32(rb, b, 0x0082_00DC);
    let se_m3 = rd32(rb, b, 0x0000_8E18);
    let ppriv_cmd = rd32(rb, b, 0x0012_004C);
    let ppriv_gpc = rd32(rb, b, 0x0012_0078);
    let bsi_ovr0 = rd32(rb, b, 0x0011_82AC);
    let bsi_ovr1 = rd32(rb, b, 0x0011_82B0);
    let mut rtpc = [0u32; 6];
    for g in 0usize..6usize {
        rtpc[g] = rd32(rb, b, 0x0012_4054 + (g as u64) * 0x800);
    }
    let _ = writeln!(
        out,
        "  [{}] TELEM_PRI_RING: PLM_D0=0x{:08x} PLM_DC=0x{:08x} SE_M3=0x{:08x} BSI_OVR=0x{:08x}/0x{:08x} PPRIV_CMD=0x{:08x} ENUM_GPC=0x{:x} RING_TPC=[{:x},{:x},{:x},{:x},{:x},{:x}]",
        tag, plm_d0, plm_dc, se_m3, bsi_ovr0, bsi_ovr1, ppriv_cmd, ppriv_gpc,
        rtpc[0], rtpc[1], rtpc[2], rtpc[3], rtpc[4], rtpc[5]
    );
}

/// Helper for GA102/GA104 Falcon DMA transfer (256-byte blocks from coherent 32-bit physical RAM).
fn gsp_falcon_dma_xfer(
    rb: &mut PciRootBridgeIo,
    b: u64,
    dest: u32,
    mem_off: u32,
    src_phys: u64,
    size: u32,
    cmd: u32,
) -> bool {
    let base = 0x0011_0000u64;
    let wait_not_full = |rb: &mut PciRootBridgeIo| -> bool {
        for _ in 0..20_000 {
            let v = rd32(rb, b, base + 0x118);
            if is_badf(v) {
                return false;
            }
            if (v & 1) == 0 {
                return true;
            }
            boot::stall(Duration::from_micros(5));
        }
        false
    };
    if !wait_not_full(rb) {
        return false;
    }
    let _ = wr32(rb, b, base + 0x110, ((src_phys >> 8) & 0xFFFF_FFFF) as u32);
    let _ = wr32(rb, b, base + 0x128, ((src_phys >> 40) & 0x1FF) as u32);
    let mut done = 0u32;
    while done < size {
        if !wait_not_full(rb) {
            return false;
        }
        let _ = wr32(rb, b, base + 0x114, (dest + done) & 0x00FF_FFFF);
        let _ = wr32(rb, b, base + 0x11C, mem_off + done);
        let _ = wr32(rb, b, base + 0x118, cmd);
        done += 256;
    }
    for _ in 0..40_000 {
        let v = rd32(rb, b, base + 0x118);
        if is_badf(v) {
            return false;
        }
        if (v & 2) != 0 {
            return true;
        }
        boot::stall(Duration::from_micros(5));
    }
    false
}

/// Direct GSP Falcon V3 FWSEC Launcher (Hybrid Vector 4 & 5 — bypasses SEC2 Stage-0 NVGI!).
/// Reads the GPU's own signed FWSEC_DEBUG (app=0x45 @ SPI 0x26E00) or FWSEC_PROD (app=0x85 @ SPI 0x35BAC)
/// read-only from live NV_PROM, patches the exact RSA-3K signature for GSP ucode_id=9, restores E208/E218,
/// resets GSP into FALCON mode, uploads IMEM+DMEM via BAR0 PIO (with automatic 32-bit physical DMA fallback
/// if IMEM SECURE PIO is blocked), programs GA102 Falcon BROM registers, and fires GSP STARTCPU!
fn launch_gsp_fwsec_direct(
    out: &mut String,
    rb: &mut PciRootBridgeIo,
    gpu: &GpuFound,
    spi_base: u32,
    cmd_override: u32,
    patch_read_vbios_desc: bool,
    vbios_desc_off: u32,
    cold_pmc_en: u32,
    cold_pmc_dev: u32,
    cold_e218: u32,
    cold_plms: &[(u64, u32)],
    restore_priv_sec_before_fire: bool,
    restore_rdis_before_fire: bool,
    restore_fuse_plms_before_fire: bool,
    restore_dsov_before_fire: bool,
    tag: &str,
) -> bool {
    let b = gpu.bar0;

    // 1. Ensure E208=0 & E218=0x0FFF0000 (raw SPI 0x00000..0xFFFFF window) BEFORE reading FWSEC from NV_PROM!
    // If E208/E218 are already locked to PCI ROM (E208=1, base=0x0092), transparently map spi_base - base_shift.
    let _ = wr32(rb, b, 0x0000_E208, 0x0000_0000);
    let _ = wr32(rb, b, 0x0000_E218, 0x0FFF_0000);
    boot::stall(Duration::from_micros(200));

    let e208_rd = rd32(rb, b, 0x0000_E208);
    let e218_rd = rd32(rb, b, 0x0000_E218);
    let prom_off = if !is_badf(e208_rd) && (e208_rd & 1) != 0 && !is_badf(e218_rd) {
        let base_shift = (e218_rd & 0xFFFF) << 8;
        spi_base.saturating_sub(base_shift)
    } else {
        spi_base
    };
    let prom_base = 0x0030_0000u64 + (prom_off as u64);
    let w0 = rd32(rb, b, prom_base);
    let stored_sz = rd32(rb, b, prom_base + 4);
    let pkc_off = rd32(rb, b, prom_base + 8);
    let _if_off = rd32(rb, b, prom_base + 12);
    let imem_base = rd32(rb, b, prom_base + 16);
    let imem_sz = rd32(rb, b, prom_base + 20);
    let imem_va = rd32(rb, b, prom_base + 24);
    let dmem_base = rd32(rb, b, prom_base + 28);
    let dmem_sz = rd32(rb, b, prom_base + 32);
    let w9 = rd32(rb, b, prom_base + 36);
    let w10 = rd32(rb, b, prom_base + 40);

    let ver = w0 & 0xFF;
    let flags = (w0 >> 8) & 0xFF;
    let hdr_sz = (w0 >> 16) & 0xFFFF;
    let eng_mask = w9 & 0xFFFF;
    let ucode_id = ((w9 >> 16) & 0xFF) as u8;
    let sig_cnt = ((w9 >> 24) & 0xFF) as u8;
    let sig_vers = (w10 & 0xFFFF) as u16;

    if ver != 1
        || flags != 3
        || hdr_sz < 44
        || hdr_sz > 0x1000
        || imem_sz == 0
        || imem_sz > 0x10000
        || dmem_sz == 0
        || dmem_sz > 0x8000
        || (imem_sz & 0xFF) != 0
        || (dmem_sz & 0x3) != 0
        || eng_mask != 0x0400
        || ucode_id == 0
        || ucode_id > 16
        || pkc_off + 384 > dmem_sz
    {
        let _ = writeln!(
            out,
            "  [{}] GSP_FWSEC_ABORT: bad V3 hdr @ SPI 0x{:x} w0=0x{:08x} imem=0x{:x} dmem=0x{:x} eng=0x{:x} uid={} pkc=0x{:x}",
            tag, spi_base, w0, imem_sz, dmem_sz, eng_mask, ucode_id, pkc_off
        );
        return false;
    }

    // Determine exact signature index from live NV_FUSE_OPT_FPF_GSP_UCODE{uid}_VERSION (0x8241C0 + 4*(uid-1))
    let fuse_ver_off = 0x0082_41C0u64 + 4u64 * ((ucode_id as u64) - 1);
    let fuse_ver = rd32(rb, b, fuse_ver_off);
    let sig_idx = match decode_v3_sig_index(fuse_ver, sig_vers, sig_cnt) {
        Some(i) => i,
        None => {
            let _ = writeln!(
                out,
                "  [{}] GSP_FWSEC_ABORT: no sig match for uid={} fuse=0x{:x} sig_vers=0x{:x} cnt={}",
                tag, ucode_id, fuse_ver, sig_vers, sig_cnt
            );
            return false;
        }
    };

    // Read 384B RSA-3K signature (96 dwords), IMEM, and DMEM from live NV_PROM into RAM
    let sig_spi = prom_base + 44 + (sig_idx as u64) * 384;
    let mut sig_words = [0u32; 96];
    let mut sig_nonzero = false;
    for i in 0..96 {
        let v = rd32(rb, b, sig_spi + (i as u64) * 4);
        if v != 0 {
            sig_nonzero = true;
        }
        sig_words[i] = v;
    }
    if !sig_nonzero {
        let _ = writeln!(
            out,
            "  [{}] GSP_FWSEC_ABORT: selected RSA-3K sig[{}] is all-zero!",
            tag, sig_idx
        );
        return false;
    }

    let imem_words_n = (imem_sz / 4) as usize;
    let dmem_words_n = (dmem_sz / 4) as usize;
    let mut imem_words = Vec::with_capacity(imem_words_n);
    let imem_prom = prom_base + (hdr_sz as u64);
    for i in 0..imem_words_n {
        imem_words.push(rd32(rb, b, imem_prom + (i as u64) * 4));
    }
    let mut dmem_words = Vec::with_capacity(dmem_words_n);
    let dmem_prom = imem_prom + (imem_sz as u64);
    for i in 0..dmem_words_n {
        dmem_words.push(rd32(rb, b, dmem_prom + (i as u64) * 4));
    }
    // Patch RSA-3K signature into DMEM at pkc_off (aligned to 4 bytes: 0x5A4 / 4 = 361)
    let pkc_w = (pkc_off / 4) as usize;
    for i in 0..96 {
        dmem_words[pkc_w + i] = sig_words[i];
    }
    // Patch DMAP init_cmd + FWSECLIC_READ_VBIOS_DESC via unit-tested helper
    let (dmap_patched, vbios_desc_patched) =
        patch_fwsec_dmem_dmap(&mut dmem_words, cmd_override, patch_read_vbios_desc, vbios_desc_off);

    let _ = writeln!(
        out,
        "  [{}] GSP_FWSEC_PARSED: spi=0x{:x} cmd=0x{:02x}(patched={} vbios_desc={}) dsov_lock={} stored=0x{:x} imem=0x{:x} dmem=0x{:x} uid={} fuse=0x{:x} sig_idx={}/{} sig0=0x{:08x} imem0=0x{:08x}",
        tag, spi_base, cmd_override, dmap_patched, vbios_desc_patched, restore_dsov_before_fire, stored_sz, imem_sz, dmem_sz, ucode_id, fuse_ver, sig_idx, sig_cnt, sig_words[0], imem_words[0]
    );
    println!(
        "  [GSP-FWSEC {}] SPI 0x{:x} cmd=0x{:02x} sig[{}/{}] -> loading & firing GSP Falcon...",
        tag, spi_base, cmd_override, sig_idx, sig_cnt
    );

    // 2. Restore cold E208=0x00000001 & E218=cold_e218 (0x08770092 PCI ROM window) unless testing raw SPI offset!
    if vbios_desc_off == 0 {
        let _ = wr32(rb, b, 0x0000_E208, 0x0000_0001);
        if cold_e218 != 0 && !is_badf(cold_e218) {
            let _ = wr32(rb, b, 0x0000_E218, cold_e218);
        }
    } else {
        let _ = wr32(rb, b, 0x0000_E208, 0x0000_0000);
        let _ = wr32(rb, b, 0x0000_E218, 0x0FFF_0000);
    }
    let ltssm_cur = rd32(rb, b, 0x0000_12E0);
    let _ = wr32(rb, b, 0x0000_12E0, ltssm_cur & !0x10u32); // release HOLD_LTSSM if set
    // Now safe to restore OPT_SECURE_PMGR_ROM_WR_SECURE (0x820164) if caller deferred it
    if restore_priv_sec_before_fire {
        let _ = wr32(rb, b, 0x0082_0164, 1);
    }

    // 3. Restore PMC_ENABLE & PMC_DEVICE_ENABLE0 so GSP + FB + PMGR + PDISP are enabled
    if cold_pmc_en != 0 && !is_badf(cold_pmc_en) {
        let _ = wr32(rb, b, 0x0000_0200, cold_pmc_en);
    }
    if cold_pmc_dev != 0 && !is_badf(cold_pmc_dev) {
        let _ = wr32(rb, b, 0x0000_0600, cold_pmc_dev);
    }
    boot::stall(Duration::from_millis(2));

    // 4. Clean GSP reset + switch GSP core from RISC-V -> FALCON mode (BCR_CTRL=0)
    let gsp_base = 0x0011_0000u64;
    let gsp_riscv = 0x0011_1000u64;
    // Mask interrupts & disable ctx/method interfaces before reset (matches nouveau/hal_ga10x)
    let itfen_pre = rd32(rb, b, gsp_base + 0x048);
    if !is_badf(itfen_pre) {
        let _ = wr32(rb, b, gsp_base + 0x048, itfen_pre & !3u32);
    }
    let _ = wr32(rb, b, gsp_base + 0x014, 0xFFFF_FFFF);
    for _ in 0..15 {
        let hw = rd32(rb, b, gsp_base + 0x0F4);
        if is_badf(hw) || (hw & (1u32 << 31)) != 0 {
            break;
        }
        boot::stall(Duration::from_micros(10));
    }
    let eng = rd32(rb, b, gsp_base + 0x3C0);
    if !is_badf(eng) {
        let _ = wr32(rb, b, gsp_base + 0x3C0, eng | 1);
        for _ in 0..10 {
            let _ = rd32(rb, b, gsp_base + 0x3C0);
        }
        let _ = wr32(rb, b, gsp_base + 0x3C0, eng & !1u32);
        for _ in 0..10 {
            let _ = rd32(rb, b, gsp_base + 0x3C0);
        }
    }
    let mut scrub_done = false;
    for _ in 0..500 {
        let hw = rd32(rb, b, gsp_base + 0x0F4);
        if !is_badf(hw) && ((hw >> 12) & 1) == 0 {
            scrub_done = true;
            break;
        }
        boot::stall(Duration::from_micros(100));
    }
    // Switch GSP to FALCON mode if RISC-V is selected OR BCR_CTRL.VALID (bit 0) is still 0
    let bcr_pre = rd32(rb, b, gsp_riscv + 0x668);
    if !is_badf(bcr_pre) && ((bcr_pre & 0x10) != 0 || (bcr_pre & 1) == 0) {
        let _ = wr32(rb, b, gsp_riscv + 0x668, 0);
        for _ in 0..200 {
            if (rd32(rb, b, gsp_riscv + 0x668) & 1) != 0 {
                break;
            }
            boot::stall(Duration::from_micros(50));
        }
    }
    let live_boot0 = rd32(rb, b, 0x0000_0000);
    if !is_badf(live_boot0) && live_boot0 != 0 && live_boot0 != 0xFFFF_FFFF {
        let _ = wr32(rb, b, gsp_base + 0x084, live_boot0); // FALCON_RM = live PMC_BOOT_0
    }
    // 4b. CRITICAL (v2.2.0 + v2.3.2): kflcnDisableCtxReq / tx_fwsec.rs UNCONDITIONALLY before PIO & STARTCPU!
    // Program FBIF_TRANSCFG(0) = 0x15 (COHERENT_SYSMEM | PHYSICAL) alongside FBIF_CTL |= 0x80 and DMACTL = 0.
    let fbif_pre = rd32(rb, b, gsp_base + 0x624);
    let dmactl_pre = rd32(rb, b, gsp_base + 0x10C);
    let _ = wr32(rb, b, gsp_base + 0x600, 0x0000_0015); // FBIF_TRANSCFG(0)
    if !is_badf(fbif_pre) {
        let _ = wr32(rb, b, gsp_base + 0x624, fbif_pre | 0x80);
    }
    let _ = wr32(rb, b, gsp_base + 0x10C, 0x0000_0000);
    let fbif_post = rd32(rb, b, gsp_base + 0x624);
    let dmactl_post = rd32(rb, b, gsp_base + 0x10C);
    let tcfg0_post = rd32(rb, b, gsp_base + 0x600);
    let se_mutex3 = rd32(rb, b, 0x0000_8E18);

    let hwcfg2_rst = rd32(rb, b, gsp_base + 0x0F4);
    let bcr_rst = rd32(rb, b, gsp_riscv + 0x668);
    let cpuctl_rst = rd32(rb, b, gsp_base + 0x100);
    let _ = writeln!(
        out,
        "  [{}] GSP_RESET_FALCON: scrub={} HWCFG2=0x{:08x} BCR=0x{:08x} CPUCTL=0x{:08x} DMACTL=0x{:x}->0x{:x} FBIF=0x{:x}->0x{:x} TCFG0=0x{:x} SE_M3=0x{:08x} E208=0x{:08x} E218=0x{:08x}",
        tag,
        scrub_done,
        hwcfg2_rst,
        bcr_rst,
        cpuctl_rst,
        dmactl_pre,
        dmactl_post,
        fbif_pre,
        fbif_post,
        tcfg0_post,
        se_mutex3,
        rd32(rb, b, 0x0000_E208),
        rd32(rb, b, 0x0000_E218)
    );

    // 5. Try PIO upload first (IMEMC SECURE=1 + IMEMT tags + IMEMD, then DMEMC + DMEMD)
    let n_imem_blks = (imem_sz / 256) as usize;
    for blk in 0..n_imem_blks {
        let imemc_val = (1u32 << 28) | (1u32 << 24) | (((imem_base / 256) + blk as u32) << 8);
        let _ = wr32(rb, b, gsp_base + 0x180, imemc_val);
        let _ = wr32(rb, b, gsp_base + 0x188, ((imem_va / 256) + blk as u32) & 0xFFFF);
        let base_w = blk * 64;
        for j in 0..64 {
            let _ = wr32(rb, b, gsp_base + 0x184, imem_words[base_w + j]);
        }
    }
    let _ = wr32(rb, b, gsp_base + 0x1C0, (1u32 << 24) | ((dmem_base / 256) << 8));
    for &dw in &dmem_words {
        let _ = wr32(rb, b, gsp_base + 0x1C4, dw);
    }
    // Verify PIO readback:
    // CRITICAL (v2.1.0): Hardware returns 0xDEAD5EC1 when reading back SECURE (bit 28=1) Falcon IMEM!
    // Getting 0xDEAD5EC1 (not 0x00000000 / 0xBADF*) + exact DMEM[0] PROVES PIO SECURE load succeeded!
    let _ = wr32(rb, b, gsp_base + 0x180, (1u32 << 25) | ((imem_base / 256) << 8));
    let rb_imem0 = rd32(rb, b, gsp_base + 0x184);
    let _ = wr32(rb, b, gsp_base + 0x1C0, (1u32 << 25) | ((dmem_base / 256) << 8));
    let rb_dmem0 = rd32(rb, b, gsp_base + 0x1C4);
    let imem_sec_ok = rb_imem0 == 0xDEAD_5EC1 || rb_imem0 == imem_words[0];
    let pio_ok = imem_sec_ok && rb_dmem0 == dmem_words[0];
    let _ = writeln!(
        out,
        "  [{}] GSP_PIO_LOAD: IMEM[0]=0x{:08x}(sec_ok={}) DMEM[0]=0x{:08x}(want=0x{:08x}) pio_ok={}",
        tag, rb_imem0, imem_sec_ok, rb_dmem0, dmem_words[0], pio_ok
    );

    // 5b. Automatic GA102 physical DMA fallback if SECURE IMEM PIO did not verify!
    let mut load_ok = pio_ok;
    if !pio_ok {
        let total_bytes = (imem_sz + dmem_sz) as usize;
        let pages = (total_bytes + 4095) / 4096;
        if let Ok(buf_ptr) = boot::allocate_pages(AllocateType::MaxAddress(0xFFFF_FFFF), MemoryType::LOADER_DATA, pages) {
            let phys = buf_ptr.as_ptr() as u64;
            unsafe {
                let dst = core::slice::from_raw_parts_mut(buf_ptr.as_ptr() as *mut u32, (pages * 4096) / 4);
                for x in dst.iter_mut() {
                    *x = 0;
                }
                for (i, &w) in imem_words.iter().enumerate() {
                    dst[i] = w;
                }
                let d_off_w = (imem_sz / 4) as usize;
                for (i, &w) in dmem_words.iter().enumerate() {
                    dst[d_off_w + i] = w;
                }
            }
            fence(Ordering::SeqCst);

            // Enable PCI BusMaster (bit 2) alongside MSE (bit 1) for Falcon DMA
            let cmd_pre = (rd_pci32(rb, gpu.bus, gpu.dev, gpu.fun, 0x04).unwrap_or(0x0002) & 0xFFFF) as u16;
            wr_pci16(rb, gpu.bus, gpu.dev, gpu.fun, 0x04, cmd_pre | 0x0006);
            boot::stall(Duration::from_micros(200));

            let fbif = rd32(rb, b, gsp_base + 0x624);
            let _ = wr32(rb, b, gsp_base + 0x624, fbif | 0x80);
            let _ = wr32(rb, b, gsp_base + 0x10C, 0);
            let tc = rd32(rb, b, gsp_base + 0x600);
            let _ = wr32(rb, b, gsp_base + 0x600, (tc & !0x0001_0007u32) | 5u32);

            let im_ok = gsp_falcon_dma_xfer(rb, b, imem_base, imem_va, phys, imem_sz, (6u32 << 8) | (1u32 << 4) | (1u32 << 2));
            let dm_ok = im_ok && gsp_falcon_dma_xfer(rb, b, dmem_base, 0, phys + (imem_sz as u64), dmem_sz, 6u32 << 8);
            wr_pci16(rb, gpu.bus, gpu.dev, gpu.fun, 0x04, cmd_pre);

            let _ = unsafe { boot::free_pages(NonNull::new_unchecked(buf_ptr.as_ptr()), pages) };
            let _ = writeln!(
                out,
                "  [{}] GSP_DMA_FALLBACK: phys=0x{:08x} pages={} im_ok={} dm_ok={}",
                tag, phys, pages, im_ok, dm_ok
            );
            load_ok = dm_ok;
        } else {
            let _ = writeln!(out, "  [{}] GSP_DMA_FALLBACK: allocate_pages failed", tag);
        }
    }
    if !load_ok {
        return false;
    }

    // 6. Program GA102 GSP Falcon BROM RSA-3K registers & restore final security gates before firing
    let _ = wr32(rb, b, gsp_riscv + 0x210, pkc_off);
    let _ = wr32(rb, b, gsp_riscv + 0x19C, eng_mask);
    let _ = wr32(rb, b, gsp_riscv + 0x198, ucode_id as u32);
    let _ = wr32(rb, b, gsp_riscv + 0x180, 1u32); // RSA3K
    let _ = wr32(rb, b, gsp_base + 0x104, imem_va); // BOOTVEC
    let _ = wr32(rb, b, gsp_base + 0x040, 0); // MAILBOX0
    let _ = wr32(rb, b, gsp_base + 0x044, 0); // MAILBOX1
    let rb_para = rd32(rb, b, gsp_riscv + 0x210);
    let rb_eng = rd32(rb, b, gsp_riscv + 0x19C);
    let rb_uid = rd32(rb, b, gsp_riscv + 0x198);
    let rb_mod = rd32(rb, b, gsp_riscv + 0x180);
    let rb_bvec = rd32(rb, b, gsp_base + 0x104);

    // Clear FWSEC status/error scratches + BSI_SCRATCH15 before STARTCPU so each sub-run reports fresh telemetry
    let _ = wr32(rb, b, 0x0000_1414, 0); // PBUS_SW_SCRATCH[05]
    let _ = wr32(rb, b, 0x0000_1438, 0); // PBUS_SW_SCRATCH[14]
    let _ = wr32(rb, b, 0x0000_1454, 0); // PBUS_SW_SCRATCH[21] (FWSEC-SB error code!)
    let _ = wr32(rb, b, 0x0000_148C, 0); // PBUS_SW_SCRATCH[35]
    let _ = wr32(rb, b, 0x0011_80FC, 0); // BSI_SCRATCH15

    // Lock DSOV & RDIS strictly BEFORE restoring exact COLD_BIOS FUSE PLMs and PRIV_SEC_EN=1!
    if restore_dsov_before_fire {
        let _ = wr32(rb, b, 0x0082_0084, 1);
    }
    if restore_rdis_before_fire {
        let _ = wr32(rb, b, 0x0082_1058, 1);
    }
    if restore_fuse_plms_before_fire {
        if !cold_plms.is_empty() {
            for &(plm_off, plm_val) in cold_plms {
                let _ = wr32(rb, b, plm_off, plm_val);
            }
        } else {
            for plm_off in [0x0082_00D0u64, 0x0082_00D8, 0x0082_00DC, 0x0082_00E0, 0x0082_00E4, 0x0082_00F4, 0x0082_3B1C] {
                let _ = wr32(rb, b, plm_off, 0xFFFF_FF8F);
            }
            let _ = wr32(rb, b, 0x0082_00F0, 0xFFFF_FFFC);
        }
    }
    if restore_priv_sec_before_fire {
        let _ = wr32(rb, b, 0x0082_0164, 1);
        let _ = wr32(rb, b, 0x0082_0434, 1);
    }

    // 7. Fire GSP Falcon STARTCPU!
    let cctl_pre = rd32(rb, b, gsp_base + 0x100);
    if !is_badf(cctl_pre) && (cctl_pre & 0x40) != 0 {
        let _ = wr32(rb, b, gsp_base + 0x130, 0x02);
    } else {
        let _ = wr32(rb, b, gsp_base + 0x100, 0x02);
    }
    let cctl_fire = rd32(rb, b, gsp_base + 0x100);
    boot::stall(Duration::from_micros(500));
    let cctl_500us = rd32(rb, b, gsp_base + 0x100);
    let mut saw_running = (!is_badf(cctl_fire) && (cctl_fire & 0x10) == 0)
        || (!is_badf(cctl_500us) && (cctl_500us & 0x10) == 0);
    let _ = writeln!(
        out,
        "  [{}] GSP_FWSEC_LAUNCHED: CPUCTL 0x{:08x}->0x{:08x}->500us:0x{:08x} BROM_RB(PARA=0x{:x} ENG=0x{:x} UID=0x{:x} MOD=0x{:x} BVEC=0x{:x}) HWCFG2=0x{:08x} DSOV={} PRIV_SEC_EN={} G0_STAT=0x{:x}",
        tag,
        cctl_pre,
        cctl_fire,
        cctl_500us,
        rb_para,
        rb_eng,
        rb_uid,
        rb_mod,
        rb_bvec,
        rd32(rb, b, gsp_base + 0x0F4),
        rd32(rb, b, 0x0082_0084),
        rd32(rb, b, 0x0082_0434),
        rd32(rb, b, 0x0082_0C38)
    );

    // 8. Poll GFW_BOOT (0x118234) and GSP HALTED up to 5000 ms
    let mut last_gfw = rd32(rb, b, 0x0011_8234);
    let mut gfw_ok = false;
    let mut done_ms = 0u32;
    for tick in 1u32..=200u32 {
        boot::stall(Duration::from_millis(25));
        let ms = tick * 25;
        done_ms = ms;
        let gfw_now = rd32(rb, b, 0x0011_8234);
        let gctl = rd32(rb, b, gsp_base + 0x100);
        if !is_badf(gctl) && (gctl & 0x10) == 0 {
            saw_running = true;
        }
        if gfw_now != last_gfw {
            let fb_now = rd32(rb, b, 0x0011_83A4);
            let _ = writeln!(
                out,
                "  [{}] GSP_FWSEC_PROGRESS t={}ms: GFW 0x{:04x}->0x{:04x} CPUCTL=0x{:08x} FB=0x{:08x}",
                tag, ms, last_gfw, gfw_now, gctl, fb_now
            );
            println!("  [GSP-FWSEC t={}ms] GFW=0x{:04x} FB=0x{:08x}", ms, gfw_now, fb_now);
            last_gfw = gfw_now;
        }
        if !is_badf(gfw_now) && (gfw_now & 0xFF) == 0xFF {
            gfw_ok = true;
            break;
        }
        if ms >= 400 && !is_badf(gctl) && (gctl & 0x10) != 0 && (gctl & 0x02) == 0 && gfw_now == 0 {
            break;
        }
        if ms >= 800 && !is_badf(gctl) && (gctl & 0x10) != 0 && gfw_now == 0 {
            break;
        }
    }

    let gfw_end = rd32(rb, b, 0x0011_8234);
    let fb_end = rd32(rb, b, 0x0011_83A4);
    let gctl_end = rd32(rb, b, gsp_base + 0x100);
    let dmactl_end = rd32(rb, b, gsp_base + 0x10C);
    let irqstat_end = rd32(rb, b, gsp_base + 0x008);
    let sctl_end = rd32(rb, b, gsp_base + 0x240);
    let dbg_end = rd32(rb, b, gsp_base + 0x094);
    let mb0_end = rd32(rb, b, gsp_base + 0x040);
    let mb1_end = rd32(rb, b, gsp_base + 0x044);
    let exci_end = rd32(rb, b, gsp_base + 0x0D0);
    let s14 = rd32(rb, b, 0x0000_1438);
    let s21 = rd32(rb, b, 0x0000_1454);
    let s25 = rd32(rb, b, 0x0000_1464);
    let s35 = rd32(rb, b, 0x0000_148C);
    let bsi_fc = rd32(rb, b, 0x0011_80FC);
    let gfw_plm = rd32(rb, b, 0x0011_8128);
    let wpr2_lo = rd32(rb, b, 0x001F_A824);
    let wpr2_hi = rd32(rb, b, 0x001F_A828);
    let g0_s = rd32(rb, b, 0x0082_0C38);
    let plm_d0_post = rd32(rb, b, 0x0082_00D0);
    let plm_dc_post = rd32(rb, b, 0x0082_00DC);
    let se_m3_post = rd32(rb, b, 0x0000_8E18);
    let aon_39c_post = rd32(rb, b, 0x0011_839C);
    let ring_tpc0 = rd32(rb, b, 0x0012_4054);
    let ring_tpc1 = rd32(rb, b, 0x0012_4854);
    let _ = wr32(rb, b, gsp_base + 0x1C0, (1u32 << 25) | ((dmem_base / 256) << 8));
    let post_dmem0 = rd32(rb, b, gsp_base + 0x1C4);
    let _ = writeln!(
        out,
        "  [{}] GSP_FWSEC_POST (gfw_ok={} saw_run={} ms={}): GFW=0x{:04x} GFW_PLM=0x{:08x} FB=0x{:08x} BSI_FC=0x{:08x} AON_39C=0x{:08x} WPR2=0x{:x}/0x{:x} CPUCTL=0x{:08x} DMACTL=0x{:08x} IRQ=0x{:08x} SCTL=0x{:08x} DBG=0x{:08x} MB0=0x{:08x} MB1=0x{:08x} EXCI=0x{:08x} DMEM0=0x{:08x} SCR[14/21/25/35]=0x{:08x}/0x{:08x}({})/0x{:08x}/0x{:08x} PLM_D0/DC=0x{:08x}/0x{:08x} SE_M3=0x{:08x} RTPC0/1=0x{:x}/0x{:x} G0_STAT=0x{:x}",
        tag, gfw_ok, saw_running, done_ms, gfw_end, gfw_plm, fb_end, bsi_fc, aon_39c_post, wpr2_lo, wpr2_hi, gctl_end, dmactl_end, irqstat_end, sctl_end, dbg_end, mb0_end, mb1_end, exci_end, post_dmem0, s14, s21, decode_fwsec_scratch21(s21), s25, s35, plm_d0_post, plm_dc_post, se_m3_post, ring_tpc0, ring_tpc1, g0_s
    );
    if !gfw_ok {
        let mut scr_nz = String::new();
        for idx in 0u64..64 {
            let v = rd32(rb, b, 0x0000_1400 + idx * 4);
            if v != 0 && !is_badf(v) {
                let _ = write!(scr_nz, " [{:02}]=0x{:08x}", idx, v);
            }
        }
        if !scr_nz.is_empty() {
            let _ = writeln!(out, "  [{}] GSP_PBUS_SCRATCH_NZ:{}", tag, scr_nz);
        }
    }
    println!(
        "  [GSP-FWSEC {}] gfw_ok={} GFW=0x{:04x} FB=0x{:08x} DBG=0x{:08x} MB0=0x{:08x} EXCI=0x{:08x}",
        tag, gfw_ok, gfw_end, fb_end, dbg_end, mb0_end, exci_end
    );
    gfw_ok
}

/// Replays the GPU's own signed NV_PROM IFR ("NVGI" @ 0x0030_0000) onto SEC2 RISC-V
/// to boot GFW (DevInit + FWSEC -> GFW_SCRATCH 0x0011_8234 = 0x03ff, FB 8192 MiB, WPR2)
/// WITHOUT power-cycling or re-running FUSE_SENSE!
/// v1.3.0 fixes:
/// - Always restores cold PMC_DEVICE_ENABLE0 (0x0000_0600 = 0xFFFFFFFF) before SEC2 IFR!
/// - Releases SEC2 Falcon PRI lockdown (BCR=0) if DMEM/IMEM portal reads BADF before loading!
/// - Verifies exact DMEM[0] & IMEM[0] readback before restoring PRIV_SEC_EN=1/RDIS=1/(DSOV=1) and firing RISCV!
/// - Dumps SEC2 RISC-V BR_RETCODE / BCR window (0x0084_1658..0x0084_1674) after launch!
fn replay_nv_prom_ifr_and_wait_gfw_ex(
    out: &mut String,
    rb: &mut PciRootBridgeIo,
    gpu: &GpuFound,
    cold_pmc_en: u32,
    cold_pmc_dev: u32,
    restore_priv_sec_before_fire: bool,
    restore_rdis_before_fire: bool,
    restore_dsov_before_fire: bool,
    restore_fuse_plms_before_fire: bool,
    dump_dmem_on_fail: bool,
    tag: &str,
) -> bool {
    let b = gpu.bar0;

    let pmc_en_pre = rd32(rb, b, 0x0000_0200);
    let pmc_dev_pre = rd32(rb, b, 0x0000_0600);
    let gfw_pre = rd32(rb, b, 0x0011_8234);
    let bsi_pre = rd32(rb, b, 0x0011_80FC);
    let fb_pre = rd32(rb, b, 0x0011_83A4);
    let mut s2_eng = rd32(rb, b, 0x0084_03C0);
    let s2_hwcfg = rd32(rb, b, 0x0084_00F4);
    let s2_bcr = rd32(rb, b, 0x0084_1668);
    let s2_rcpu = rd32(rb, b, 0x0084_1388);
    let s2_rpc = rd32(rb, b, 0x0084_13EC);
    let s2_perr = rd32(rb, b, 0x0084_1500);
    let s2_mb0 = rd32(rb, b, 0x0084_0040);
    let s2_mb1 = rd32(rb, b, 0x0084_0044);
    let s2_hw_ver = rd32(rb, b, 0x0084_1658);
    let s2_hw_ret = rd32(rb, b, 0x0084_165C);
    let gsp_eng = rd32(rb, b, 0x0011_03C0);
    let gsp_bcr = rd32(rb, b, 0x0011_1668);
    let gsp_rcpu = rd32(rb, b, 0x0011_1388);

    let _ = writeln!(
        out,
        "  [{}] IFR_PRE: PMC_EN=0x{:08x}(cold=0x{:08x}) PMC_DEV=0x{:08x}(cold=0x{:08x}) GFW=0x{:04x} BSI15=0x{:08x} FB=0x{:08x}",
        tag, pmc_en_pre, cold_pmc_en, pmc_dev_pre, cold_pmc_dev, gfw_pre, bsi_pre, fb_pre
    );
    let _ = writeln!(
        out,
        "  [{}] IFR_PRE_SEC2: ENG=0x{:08x} HWCFG2=0x{:08x} BCR=0x{:08x} RCPU=0x{:08x} HW_BR_VER=0x{:08x} HW_BR_RET=0x{:08x} RPC=0x{:08x} PERR=0x{:08x} MB0=0x{:08x} MB1=0x{:08x}",
        tag, s2_eng, s2_hwcfg, s2_bcr, s2_rcpu, s2_hw_ver, s2_hw_ret, s2_rpc, s2_perr, s2_mb0, s2_mb1
    );
    let _ = writeln!(
        out,
        "  [{}] IFR_PRE_GSP:  ENG=0x{:08x} BCR=0x{:08x} RCPU=0x{:08x}",
        tag, gsp_eng, gsp_bcr, gsp_rcpu
    );

    // 1. ALWAYS restore cold PMC_DEVICE_ENABLE0 (0x0000_0600 -> 0xFFFFFFFF) & PMC_ENABLE if needed
    if cold_pmc_en != 0 && !is_badf(cold_pmc_en) && pmc_en_pre != cold_pmc_en {
        let _ = wr32(rb, b, 0x0000_0200, cold_pmc_en);
    }
    if cold_pmc_dev != 0 && !is_badf(cold_pmc_dev) && pmc_dev_pre != cold_pmc_dev {
        let _ = wr32(rb, b, 0x0000_0600, cold_pmc_dev);
    }
    boot::stall(Duration::from_millis(2));
    s2_eng = rd32(rb, b, 0x0084_03C0);
    let _ = writeln!(
        out,
        "  [{}] IFR_PMC_RESTORE: PMC_EN=0x{:08x} PMC_DEV=0x{:08x} SEC2_ENG=0x{:08x} SEC2_BCR=0x{:08x}",
        tag,
        rd32(rb, b, 0x0000_0200),
        rd32(rb, b, 0x0000_0600),
        s2_eng,
        rd32(rb, b, 0x0084_1668)
    );

    // 2. Clean SEC2 engine reset pulse + IMEM/DMEM scrub wait (ensures clean BROM state)
    if !is_badf(s2_eng) {
        let _ = wr32(rb, b, 0x0084_03C0, s2_eng | 1);
        for _ in 0..10 {
            let _ = rd32(rb, b, 0x0084_03C0);
        }
        let _ = wr32(rb, b, 0x0084_03C0, s2_eng & !1u32);
        for _ in 0..10 {
            let _ = rd32(rb, b, 0x0084_03C0);
        }
        let mut scrub_done = false;
        for _ in 0..500 {
            let hw = rd32(rb, b, 0x0084_00F4);
            if !is_badf(hw) && ((hw >> 12) & 1) == 0 {
                scrub_done = true;
                break;
            }
            boot::stall(Duration::from_micros(100));
        }
        let _ = writeln!(
            out,
            "  [{}] IFR_SEC2_RESET: scrub_done={} HWCFG2=0x{:08x} BCR=0x{:08x} RCPU=0x{:08x}",
            tag,
            scrub_done,
            rd32(rb, b, 0x0084_00F4),
            rd32(rb, b, 0x0084_1668),
            rd32(rb, b, 0x0084_1388)
        );
    }

    // 3. Read and strictly validate live NV_PROM ("NVGI" @ 0x0030_0000)
    let sig = rd32(rb, b, 0x0030_0000);
    let fixed1 = rd32(rb, b, 0x0030_0004);
    let fixed2 = rd32(rb, b, 0x0030_0008);
    let fixed_sz = ((fixed1 >> 16) & 0x7FFF) as usize;
    let total_sz = (fixed2 & 0x000F_FFFF) as usize;
    if sig != 0x4947_564E || fixed_sz != 0x24 || total_sz < 0x30 || total_sz > 0x4000 || (total_sz & 3) != 0 {
        let _ = writeln!(
            out,
            "  [{}] IFR_ABORT: invalid NV_PROM header sig=0x{:08x} fixed1=0x{:08x} fixed2=0x{:08x}",
            tag, sig, fixed1, fixed2
        );
        return false;
    }

    let n_words = total_sz / 4;
    let mut words = Vec::with_capacity(n_words);
    for i in 0..n_words {
        words.push(rd32(rb, b, 0x0030_0000 + (i as u64) * 4));
    }

    // 4. Dry-run pass: verify exact framing AND strict SEC2/0x12E0 address allowlist before any write
    let mut idx = fixed_sz / 4;
    let mut cmd_count = 0usize;
    let mut want_dmem0: Option<u32> = None;
    let mut want_imem0: Option<u32> = None;
    while idx < n_words {
        let hdr = words[idx];
        let flags = hdr & 3;
        let addr = hdr & 0x00FF_FFFC;
        let top = (hdr >> 24) & 0xFF;
        let addr_allowed = (addr >= 0x0084_0000 && addr < 0x0084_4000) || addr == 0x0000_12E0;
        if !addr_allowed {
            let _ = writeln!(
                out,
                "  [{}] IFR_ABORT: disallowed target addr=0x{:06x} at word {} (hdr=0x{:08x})",
                tag, addr, idx, hdr
            );
            return false;
        }
        match flags {
            0 => idx += 2,
            1 => {
                let cnt = (((top & 0x7E) >> 1) + 1) as usize;
                if addr == 0x0084_01C4 && want_dmem0.is_none() && idx + 1 < n_words {
                    want_dmem0 = Some(words[idx + 1]);
                }
                if addr == 0x0084_0184 && want_imem0.is_none() && idx + 1 < n_words {
                    want_imem0 = Some(words[idx + 1]);
                }
                idx += 1 + cnt;
            }
            2 | 3 => idx += 3,
            _ => unreachable!(),
        }
        cmd_count += 1;
    }
    if idx != n_words {
        let _ = writeln!(
            out,
            "  [{}] IFR_ABORT: framing mismatch end_word={} != n_words={}",
            tag, idx, n_words
        );
        return false;
    }
    let _ = writeln!(
        out,
        "  [{}] IFR_VALIDATED: sig=NVGI fixed1=0x{:08x} total_sz=0x{:x} cmds={} -> loading SEC2 SRAM...",
        tag, fixed1, total_sz, cmd_count
    );
    println!("  [IFR] Validated {} NV_PROM cmds ({} B) -> loading SEC2 SRAM...", cmd_count, total_sz);

    // 5. Pass A: Execute cmd 0..28 IN EXACT NVIDIA ORDER (including cmd 0: BCR=0x10 RISCV BRFETCH=0 BEFORE DMEM/IMEM!),
    //    deferring ONLY cmd 29 (STARTCPU @ 0x841388) so we can verify SRAM and restore PRIV_SEC_EN=1 right before launch!
    //    CRITICAL: Never write BCR=0 (FALCON) first — BCR_CTRL is write-once (sticky VALID=1) until next SEC2 reset!
    let mut start_mask: u32 = 0xFFFF_FFFE;
    let mut start_val: u32 = 0x0000_0001;
    let mut idx = fixed_sz / 4;
    while idx < n_words {
        let hdr = words[idx];
        let flags = hdr & 3;
        let addr = (hdr & 0x00FF_FFFC) as u64;
        let top = (hdr >> 24) & 0xFF;
        match flags {
            0 => {
                let _ = wr32(rb, b, addr, words[idx + 1]);
                if addr == 0x0084_1668 {
                    for _ in 0..100 {
                        if (rd32(rb, b, 0x0084_1668) & 1) != 0 {
                            break;
                        }
                        boot::stall(Duration::from_micros(50));
                    }
                    let _ = writeln!(
                        out,
                        "  [{}] IFR_BCR_SET: BCR=0x{:08x} HWCFG2=0x{:08x} DMEMC=0x{:08x} IMEMC=0x{:08x}",
                        tag,
                        rd32(rb, b, 0x0084_1668),
                        rd32(rb, b, 0x0084_00F4),
                        rd32(rb, b, 0x0084_01C0),
                        rd32(rb, b, 0x0084_0180)
                    );
                }
                idx += 2;
            }
            1 => {
                let cnt = (((top & 0x7E) >> 1) + 1) as usize;
                for k in 0..cnt {
                    let _ = wr32(rb, b, addr, words[idx + 1 + k]);
                }
                idx += 1 + cnt;
            }
            2 | 3 => {
                if addr == 0x0084_1388 {
                    start_mask = words[idx + 1];
                    start_val = words[idx + 2];
                } else {
                    let cur = rd32(rb, b, addr);
                    let _ = wr32(rb, b, addr, (cur & words[idx + 1]) | words[idx + 2]);
                }
                idx += 3;
            }
            _ => unreachable!(),
        }
    }

    // 6. Verify DMEM[0] & IMEM[0] readback (proves bytes actually landed in SEC2 SRAM!)
    let _ = wr32(rb, b, 0x0084_01C0, 0x0200_0000); // AINCR=1, offset 0
    let rb_dmem0 = rd32(rb, b, 0x0084_01C4);
    let _ = wr32(rb, b, 0x0084_0180, 0x0200_0000); // AINCR=1, offset 0
    let rb_imem0 = rd32(rb, b, 0x0084_0184);
    let _ = writeln!(
        out,
        "  [{}] IFR_SRAM_VERIFY: DMEM[0]=0x{:08x}(want=0x{:08x},ok={}) IMEM[0]=0x{:08x}(want=0x{:08x},ok={})",
        tag,
        rb_dmem0,
        want_dmem0.unwrap_or(0),
        Some(rb_dmem0) == want_dmem0,
        rb_imem0,
        want_imem0.unwrap_or(0),
        Some(rb_imem0) == want_imem0
    );

    // 7. Restore final security gates (Fuse PLMs / RDIS / PRIV_SEC_EN / optional DSOV) RIGHT BEFORE launching SEC2 RISC-V!
    // Clear FWSEC status/error scratches before STARTCPU so each sub-run reports fresh telemetry
    let _ = wr32(rb, b, 0x0000_1414, 0); // PBUS_SW_SCRATCH[05]
    let _ = wr32(rb, b, 0x0000_1438, 0); // PBUS_SW_SCRATCH[14]
    let _ = wr32(rb, b, 0x0000_1454, 0); // PBUS_SW_SCRATCH[21] (FWSEC-SB error code!)
    let _ = wr32(rb, b, 0x0000_148C, 0); // PBUS_SW_SCRATCH[35]

    // Lock DSOV & RDIS strictly BEFORE locking FUSE PLMs and PRIV_SEC_EN=1 so writes always land!
    if restore_dsov_before_fire {
        let _ = wr32(rb, b, 0x0082_0084, 1);
    }
    if restore_rdis_before_fire {
        let _ = wr32(rb, b, 0x0082_1058, 1);
    }
    if restore_fuse_plms_before_fire {
        for plm_off in [0x0082_00D0u64, 0x0082_00D8, 0x0082_00DC, 0x0082_00E0, 0x0082_00E4, 0x0082_00F4, 0x0082_3B1C] {
            let _ = wr32(rb, b, plm_off, 0xFFFF_FF8F);
        }
        let _ = wr32(rb, b, 0x0082_00F0, 0xFFFF_FFFC);
    }
    if restore_priv_sec_before_fire {
        let _ = wr32(rb, b, 0x0082_0164, 1);
        let _ = wr32(rb, b, 0x0082_0434, 1);
    }
    let hwcfg_before_fire = rd32(rb, b, 0x0084_00F4);
    let _ = writeln!(
        out,
        "  [{}] IFR_PRE_FIRE_SEC: HWCFG2=0x{:08x} BCR=0x{:08x} PRIV_SEC_EN={} RDIS={} DSOV={} PLM_D0=0x{:08x} G0_OPT=0x{:x} G0_STAT=0x{:x}",
        tag,
        hwcfg_before_fire,
        rd32(rb, b, 0x0084_1668),
        rd32(rb, b, 0x0082_0434),
        rd32(rb, b, 0x0082_1058),
        rd32(rb, b, 0x0082_0084),
        rd32(rb, b, 0x0082_00D0),
        rd32(rb, b, 0x0082_0760),
        rd32(rb, b, 0x0082_0C38)
    );

    // 8. Pass B: Fire cmd 29 (STARTCPU on SEC2 RISC-V)!
    let cur_rcpu = rd32(rb, b, 0x0084_1388);
    let _ = wr32(rb, b, 0x0084_1388, (cur_rcpu & start_mask) | start_val);

    // Immediate post-launch SEC2 telemetry + BCR/BR_RETCODE block (0x841658..0x841674)
    let post_bcr = rd32(rb, b, 0x0084_1668);
    let post_rcpu = rd32(rb, b, 0x0084_1388);
    let post_rpc = rd32(rb, b, 0x0084_13EC);
    let post_perr = rd32(rb, b, 0x0084_1500);
    let post_mb0 = rd32(rb, b, 0x0084_0040);
    let post_mb1 = rd32(rb, b, 0x0084_0044);
    let _ = writeln!(
        out,
        "  [{}] IFR_LAUNCHED: SEC2 BCR=0x{:08x} RCPU=0x{:08x} RPC=0x{:08x} PERR=0x{:08x} MB0=0x{:08x} MB1=0x{:08x}",
        tag, post_bcr, post_rcpu, post_rpc, post_perr, post_mb0, post_mb1
    );

    // 10. Poll GFW_BOOT progress for up to 3500 ms (25 ms ticks); early-exit at >=300ms if BROM explicitly halted with FAIL & GFW==0
    let mut last_gfw = gfw_pre;
    let mut gfw_ok = false;
    let mut done_ms = 0u32;
    for tick in 1u32..=140u32 {
        boot::stall(Duration::from_millis(25));
        let ms = tick * 25;
        done_ms = ms;
        let gfw_now = rd32(rb, b, 0x0011_8234);
        let gsp_ctl = rd32(rb, b, 0x0011_0100);
        if gfw_now != last_gfw {
            let fb_now = rd32(rb, b, 0x0011_83A4);
            let s2_now = rd32(rb, b, 0x0084_1388);
            let _ = writeln!(
                out,
                "  [{}] IFR_PROGRESS t={}ms: GFW 0x{:04x} -> 0x{:04x} | GSP_CPUCTL=0x{:08x} FB=0x{:08x} SEC2_RCPU=0x{:08x}",
                tag, ms, last_gfw, gfw_now, gsp_ctl, fb_now, s2_now
            );
            println!("  [IFR t={}ms] GFW=0x{:04x} GSP=0x{:08x} FB=0x{:08x}", ms, gfw_now, gsp_ctl, fb_now);
            last_gfw = gfw_now;
        }
        if !is_badf(gfw_now) && (gfw_now & 0xFF) == 0xFF {
            // Allow GSP up to 150ms to settle HALTED after setting GFW_BOOT=0xFF
            for _ in 0..6 {
                let gc = rd32(rb, b, 0x0011_0100);
                if !is_badf(gc) && (gc & 0x10) != 0 {
                    break;
                }
                boot::stall(Duration::from_millis(25));
            }
            gfw_ok = true;
            break;
        }
        if ms >= 300 && gfw_now == 0 {
            let s2_now = rd32(rb, b, 0x0084_1388);
            let ret_now = rd32(rb, b, 0x0084_165C);
            if !is_badf(s2_now) && (s2_now & 0x10) != 0 && !is_badf(ret_now) && (ret_now & 3) == 2 {
                break;
            }
        }
    }

    let gfw_end = rd32(rb, b, 0x0011_8234);
    let gsp_end = rd32(rb, b, 0x0011_0100);
    let fb_end = rd32(rb, b, 0x0011_83A4);
    let bsi_end = rd32(rb, b, 0x0011_80FC);
    let wpr2_lo = rd32(rb, b, 0x001F_A824);
    let wpr2_hi = rd32(rb, b, 0x001F_A828);
    let pmc_en_end = rd32(rb, b, 0x0000_0200);
    let pmc_dev_end = rd32(rb, b, 0x0000_0600);
    let s2_rcpu_end = rd32(rb, b, 0x0084_1388);
    let s2_rpc_end = rd32(rb, b, 0x0084_13EC);
    let s2_perr_end = rd32(rb, b, 0x0084_1500);
    let s2_mb0_end = rd32(rb, b, 0x0084_0040);
    let s2_mb1_end = rd32(rb, b, 0x0084_0044);
    let br_658 = rd32(rb, b, 0x0084_1658);
    let br_65c = rd32(rb, b, 0x0084_165C);
    let br_660 = rd32(rb, b, 0x0084_1660);
    let br_664 = rd32(rb, b, 0x0084_1664);
    let br_668 = rd32(rb, b, 0x0084_1668);
    let br_66c = rd32(rb, b, 0x0084_166C);
    let br_670 = rd32(rb, b, 0x0084_1670);
    let br_674 = rd32(rb, b, 0x0084_1674);
    let g0_o = rd32(rb, b, 0x0082_0760);
    let g0_s = rd32(rb, b, 0x0082_0C38);
    let dsov_e = rd32(rb, b, 0x0082_0084);
    let priv_e = rd32(rb, b, 0x0082_0434);
    let _ = writeln!(
        out,
        "  [{}] IFR_POST (gfw_ok={} ms={}): GFW=0x{:04x} GSP_CPUCTL=0x{:08x} FB=0x{:08x} BSI15=0x{:08x} WPR2=[0x{:08x}..0x{:08x}]",
        tag, gfw_ok, done_ms, gfw_end, gsp_end, fb_end, bsi_end, wpr2_lo, wpr2_hi
    );
    let _ = writeln!(
        out,
        "  [{}] IFR_POST_CTL: PMC_EN=0x{:08x} PMC_DEV=0x{:08x} SEC2_RCPU=0x{:08x} RPC=0x{:08x} PERR=0x{:08x} MB0=0x{:08x} MB1=0x{:08x}",
        tag, pmc_en_end, pmc_dev_end, s2_rcpu_end, s2_rpc_end, s2_perr_end, s2_mb0_end, s2_mb1_end
    );
    let _ = writeln!(
        out,
        "  [{}] IFR_SEC2_BROM: 658(VER)=0x{:08x} 65c(RET)=0x{:08x}(res={} ph=0x{:02x} syn=0x{:03x} info=0x{:04x}) 660=0x{:08x} 664=0x{:08x} 668(BCR)=0x{:08x} 66c=0x{:08x}",
        tag,
        br_658,
        br_65c,
        br_65c & 3,
        (br_65c >> 2) & 0x3F,
        (br_65c >> 8) & 0x3FF,
        (br_65c >> 16) & 0xFFFF,
        br_660,
        br_664,
        br_668,
        br_66c
    );
    let _ = writeln!(
        out,
        "  [{}] IFR_POST_SM:  DSOV={} PRIV_SEC_EN={} G0_OPT=0x{:x} G0_STAT=0x{:x}",
        tag, dsov_e, priv_e, g0_o, g0_s
    );
    if !gfw_ok && dump_dmem_on_fail {
        let mut s_f8 = String::new();
        let _ = wr32(rb, b, 0x0084_01C0, 0x0200_F800);
        for _ in 0..8 {
            let _ = write!(s_f8, " 0x{:08x}", rd32(rb, b, 0x0084_01C4));
        }
        let mut s_fa = String::new();
        let _ = wr32(rb, b, 0x0084_01C0, 0x0200_FA00);
        for _ in 0..8 {
            let _ = write!(s_fa, " 0x{:08x}", rd32(rb, b, 0x0084_01C4));
        }
        let _ = writeln!(out, "  [{}] IFR_POST_DMEM_F800:{}", tag, s_f8);
        let _ = writeln!(out, "  [{}] IFR_POST_DMEM_FA00:{}", tag, s_fa);
    }
    let _ = (br_670, br_674);
    println!(
        "  [IFR {}] gfw_ok={} GFW=0x{:04x} BR_RET=0x{:08x}(ph=0x{:02x} syn=0x{:03x}) G0=0x{:x}",
        tag,
        gfw_ok,
        gfw_end,
        br_65c,
        (br_65c >> 2) & 0x3F,
        (br_65c >> 8) & 0x3FF,
        g0_s
    );
    gfw_ok
}

fn replay_nv_prom_ifr_and_wait_gfw(
    out: &mut String,
    rb: &mut PciRootBridgeIo,
    gpu: &GpuFound,
    cold_pmc_en: u32,
    cold_pmc_dev: u32,
    restore_priv_sec_before_fire: bool,
    restore_rdis_before_fire: bool,
    restore_dsov_before_fire: bool,
    tag: &str,
) -> bool {
    replay_nv_prom_ifr_and_wait_gfw_ex(
        out,
        rb,
        gpu,
        cold_pmc_en,
        cold_pmc_dev,
        restore_priv_sec_before_fire,
        restore_rdis_before_fire,
        restore_dsov_before_fire,
        false,
        false,
        tag,
    )
}

/// Step 7 (v1.3.0): Fast off_ms=600ms RDTSC 48/48 SM Unlock + Full NV_FUSE Diff/Restore + Verified SEC2 IFR!
/// Returns true when 48/48 SM is live and verified ready for [Enter] boot-to-Windows.
fn run_step7_unlock_sm48_handoff(
    out: &mut String,
    gpu: &GpuFound,
    pch: &PchGpioInfo,
    mode: HandoffMode,
) -> bool {
    let mode_str = match mode {
        HandoffMode::RawUnlock => "W_MODE (raw 48SM unlock)",
        HandoffMode::PrivSecThenRaw => "V_MODE (48SM + PRIV_SEC_EN=1)",
        HandoffMode::UnlockThenIfr => "I_MODE (48SM + NV_PROM IFR GFW_BOOT)",
        HandoffMode::UnlockPrivSecIfr => "J_MODE (48SM + PRIV_SEC_EN=1 + NV_PROM IFR GFW_BOOT)",
        HandoffMode::FullFuseRestoreIfr => "N_MODE (48SM + FULL NV_FUSE DIFF/RESTORE + PMC_DEV + VERIFIED SEC2 IFR)",
        HandoffMode::FullFuseRestoreDsov1Ifr => "M_MODE (48SM + FULL NV_FUSE RESTORE + DSOV=1 + VERIFIED SEC2 IFR)",
    };
    let restore_priv_sec = matches!(
        mode,
        HandoffMode::PrivSecThenRaw
            | HandoffMode::UnlockPrivSecIfr
            | HandoffMode::FullFuseRestoreIfr
            | HandoffMode::FullFuseRestoreDsov1Ifr
    );
    let run_ifr = matches!(
        mode,
        HandoffMode::UnlockThenIfr
            | HandoffMode::UnlockPrivSecIfr
            | HandoffMode::FullFuseRestoreIfr
            | HandoffMode::FullFuseRestoreDsov1Ifr
    );
    let full_fuse_restore = matches!(
        mode,
        HandoffMode::FullFuseRestoreIfr | HandoffMode::FullFuseRestoreDsov1Ifr
    );
    let restore_dsov = matches!(mode, HandoffMode::FullFuseRestoreDsov1Ifr);

    let _ = writeln!(
        out,
        "\n=========================================================================="
    );
    let _ = writeln!(
        out,
        "--- SECTION U: STEP 7 FAST 600ms 48/48 SM UNLOCK & WINDOWS HAND-OFF ({}) ---",
        mode_str
    );
    let _ = writeln!(
        out,
        "=========================================================================="
    );

    let tsc_khz = calibrate_tsc_khz();
    let _ = writeln!(
        out,
        "  TSC_CALIB: {} ticks/ms (~{}.{} MHz) | cli_rdtsc_enabled={}",
        tsc_khz,
        tsc_khz / 1000,
        (tsc_khz % 1000) / 100,
        tsc_khz > 0
    );
    println!(
        "  [HANDOFF {}] RDTSC={}.{} MHz | off_ms=600ms (~3145.0 us)...",
        mode_str,
        tsc_khz / 1000,
        (tsc_khz % 1000) / 100
    );

    let (bars, cold_pmc_en, cold_pmc_dev, cold_fuses) = {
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
                let _ = writeln!(out, "  ABORT: cannot open PciRootBridgeIo.");
                return false;
            }
        };
        let b_cap = capture_gpu_bars(&mut rb, gpu);
        let (mut pe, mut pd) = (0u32, 0u32);
        let mut snap = Vec::new();
        if let Some(orig_cmd) = enable_mse_temp(out, &mut rb, gpu) {
            pe = rd32(&mut rb, gpu.bar0, 0x0000_0200);
            pd = rd32(&mut rb, gpu.bar0, 0x0000_0600);
            if full_fuse_restore {
                snap = snapshot_cold_nv_fuse(&mut rb, gpu.bar0);
            }
            restore_mse_temp(out, &mut rb, gpu, orig_cmd);
        }
        (b_cap, pe, pd, snap)
    };
    let _ = writeln!(
        out,
        "  SAVED_BIOS_PCI: CMD=0x{:04x} SUBSYS=0x{:08x} REBAR=0x{:08x} BAR0=0x{:08x} CAP={:?} DEVCTL=0x{:04x} LNKCTL=0x{:04x} LNKCTL2=0x{:04x} | COLD_PMC=0x{:08x}/0x{:08x} COLD_FUSES={}",
        bars.cmd, bars.subsys, bars.rebar_ctl, bars.bar0, bars.pcie_cap, bars.devctl, bars.lnkctl, bars.lnkctl2, cold_pmc_en, cold_pmc_dev, cold_fuses.len()
    );

    let off_ms: u64 = 600;
    let mut lo: u64 = 30_800; // 3080.0 us
    let mut hi: u64 = 32_200; // 3220.0 us
    let mut seen_no_return = false;
    let mut seen_alive = false;
    let mut in_servo = false;
    let mut t_servo: u64 = 31_450;
    let mut locked_tag: Option<String> = None;

    for shot in 1u32..=26u32 {
        let t_10: u64 = if shot == 1 {
            31_450
        } else if !in_servo && !(seen_no_return && seen_alive && hi.saturating_sub(lo) <= 25) && shot <= 9 {
            (lo + hi) / 2
        } else {
            if !in_servo {
                in_servo = true;
                t_servo = if seen_no_return && seen_alive {
                    core::cmp::min(hi, lo + 10)
                } else {
                    31_450
                };
                let _ = writeln!(
                    out,
                    "  [HANDOFF SERVO off=600ms] Locked [{}.{}..{}.{}]us -> 0.5us servo at {}.{}us",
                    lo / 10, lo % 10, hi / 10, hi % 10, t_servo / 10, t_servo % 10
                );
            }
            t_servo
        };

        let lbl = format!("W600_S{:02}_{}.{}us", shot, t_10 / 10, t_10 % 10);
        let res = run_power_cycle_step_precise(out, gpu, pch, &bars, off_ms, t_10, 60, tsc_khz, &lbl);

        if res == PowerCycleOutcome::Aborted {
            let _ = writeln!(out, "  HANDOFF ABORTED.");
            let _ = save_dump_to_usb(out, false);
            return false;
        }

        if res == PowerCycleOutcome::NoReturn {
            seen_no_return = true;
            if !in_servo {
                if t_10 > lo {
                    lo = t_10;
                }
                if !seen_alive && hi.saturating_sub(lo) <= 100 {
                    hi = core::cmp::min(36_000, hi + 1_000);
                }
            } else {
                t_servo = core::cmp::min(36_000, t_servo + 10);
            }
            boot::stall(Duration::from_millis(250));
            let _ = run_power_cycle_step_precise(out, gpu, pch, &bars, 300, 1_000_000, 0, 0, "W_RECOVER");
            boot::stall(Duration::from_millis(80));
            continue;
        }

        seen_alive = true;
        let (mut dsov, mut rdis, mut g0_opt, mut crc, mut gfw, mut plm_dc) =
            (1u32, 1u32, 1u32, 0x4555u32, 1u32, 0xFFFF_FF8Fu32);
        if let Ok(mut rb) = unsafe {
            boot::open_protocol::<PciRootBridgeIo>(
                OpenProtocolParams {
                    handle: gpu.rb_handle,
                    agent: boot::image_handle(),
                    controller: None,
                },
                OpenProtocolAttributes::GetProtocol,
            )
        } {
            if let Some(orig_cmd) = enable_mse_temp(out, &mut rb, gpu) {
                dsov = rd32(&mut rb, gpu.bar0, 0x0082_0084);
                rdis = rd32(&mut rb, gpu.bar0, 0x0082_1058);
                g0_opt = rd32(&mut rb, gpu.bar0, 0x0082_0760);
                crc = rd32(&mut rb, gpu.bar0, FUSE_CRC);
                gfw = rd32(&mut rb, gpu.bar0, 0x0011_8234);
                plm_dc = rd32(&mut rb, gpu.bar0, 0x0082_00DC);
                restore_mse_temp(out, &mut rb, gpu, orig_cmd);
            }
        }

        if dsov == 0 || g0_opt == 0 {
            let _ = writeln!(
                out,
                "  *** HANDOFF HIT [{}]: DSOV={} RDIS={} G0_OPT=0x{:x} CRC=0x{:04x} GFW=0x{:04x} PLM_DC=0x{:08x} ***",
                lbl, dsov, rdis, g0_opt, crc, gfw, plm_dc
            );
            println!(
                "  *** HIT [{}]: DSOV={} RDIS={} CRC=0x{:04x} -> writing 48/48 SM! ***",
                lbl, dsov, rdis, crc
            );
            locked_tag = Some(lbl);
            break;
        }

        if !in_servo {
            if t_10 < hi {
                hi = t_10;
            }
            if !seen_no_return && hi.saturating_sub(lo) <= 100 {
                lo = core::cmp::max(25_000, lo.saturating_sub(1_000));
            }
        } else if crc != 0x4555 || gfw == 0 {
            t_servo = core::cmp::max(25_000, t_servo.saturating_sub(5));
        } else {
            t_servo = core::cmp::max(25_000, t_servo.saturating_sub(15));
        }
        boot::stall(Duration::from_millis(80));
    }

    let Some(tag) = locked_tag else {
        let _ = writeln!(
            out,
            "  HANDOFF_MISS: No DSOV=0 within 26 shots (bracket=[{}.{}..{}.{}]us). Recovering stock GPU state...",
            lo / 10, lo % 10, hi / 10, hi % 10
        );
        println!("  [HANDOFF] No DSOV=0 within 26 shots -> recovering clean stock state...");
        let _ = run_power_cycle_step_precise(out, gpu, pch, &bars, 300, 1_000_000, 0, 0, "W_FAIL_RECOVER");
        if let Ok(mut rb) = unsafe {
            boot::open_protocol::<PciRootBridgeIo>(
                OpenProtocolParams {
                    handle: gpu.rb_handle,
                    agent: boot::image_handle(),
                    controller: None,
                },
                OpenProtocolAttributes::GetProtocol,
            )
        } {
            restore_gpu_pci_full(out, &mut rb, gpu, &bars, true);
        }
        let _ = save_dump_to_usb(out, false);
        boot::stall(Duration::from_millis(500));
        return false;
    };

    // Apply clean volatile 48/48 SM unlock + optional FULL NV_FUSE diff/restore + verified SEC2 IFR
    let pre_tag = format!("BEFORE_{}", tag);
    let post_tag = format!("AFTER_{}", tag);
    dump_glitch_security_snapshot(out, gpu, &pre_tag);

    let mut all_gpc_48sm = false;
    let mut gfw_final = 0u32;
    let mut fb_final = 0u32;
    if let Ok(mut rb) = unsafe {
        boot::open_protocol::<PciRootBridgeIo>(
            OpenProtocolParams {
                handle: gpu.rb_handle,
                agent: boot::image_handle(),
                controller: None,
            },
            OpenProtocolAttributes::GetProtocol,
        )
    } {
        if let Some(orig_cmd) = enable_mse_temp(out, &mut rb, gpu) {
            let b = gpu.bar0;

            // Step A: If full_fuse_restore, compute & print FULL NV_FUSE diff BEFORE any writes!
            let mut fuse_diffs: Vec<(u32, u32, u32)> = Vec::new();
            if full_fuse_restore && !cold_fuses.is_empty() {
                let _ = writeln!(out, "  [{}] === FULL NV_FUSE DIFF (0x820040..0x824FFC vs COLD BIOS POST) ===", tag);
                for &(off, cold_v) in &cold_fuses {
                    let cur_v = rd32(&mut rb, b, off as u64);
                    if cur_v != cold_v {
                        fuse_diffs.push((off, cold_v, cur_v));
                        if fuse_diffs.len() <= 140 {
                            let _ = writeln!(
                                out,
                                "    FUSE_DIFF 0x{:06x}: cold=0x{:08x} glitch=0x{:08x}",
                                off, cold_v, cur_v
                            );
                        }
                    }
                }
                let _ = writeln!(
                    out,
                    "  [{}] FUSE_DIFF_TOTAL: {} differing registers out of {} cold snapshots",
                    tag,
                    fuse_diffs.len(),
                    cold_fuses.len()
                );
                println!("  [FUSE_DIFF] Found {} differing NV_FUSE regs vs cold BIOS!", fuse_diffs.len());
            }

            // Step B: Enable EN_SW_OVERRIDE & open NV_FUSE PLMs while PRIV_SEC_EN==0
            let en_pre = rd32(&mut rb, b, 0x0082_0040);
            let _ = wr32(&mut rb, b, 0x0082_0040, 1);
            let en_post = rd32(&mut rb, b, 0x0082_0040);

            let d8_pre = rd32(&mut rb, b, 0x0082_00D8);
            let dc_pre = rd32(&mut rb, b, 0x0082_00DC);
            for plm_off in [0x0082_00D0u64, 0x0082_00D8, 0x0082_00DC, 0x0082_00E0, 0x0082_00E4, 0x0082_00F4] {
                let pv = rd32(&mut rb, b, plm_off);
                if !is_badf(pv) && ((pv >> 4) & 1) == 0 {
                    let _ = wr32(&mut rb, b, plm_off, 0xFFFF_FFFF);
                }
            }
            let d8_post = rd32(&mut rb, b, 0x0082_00D8);
            let dc_post = rd32(&mut rb, b, 0x0082_00DC);

            // Step C: Unlock 48/48 SM (G0..G5 OPT/DEF/CP/CTRL/OVR = 0)
            if rd32(&mut rb, b, 0x0082_0350) != 0 {
                let _ = wr32(&mut rb, b, 0x0082_0350, 0x0000_0000);
            }
            for g in 0usize..6usize {
                let g64 = g as u64;
                if g == 0 || rd32(&mut rb, b, 0x0082_0760 + 4 * g64) != 0 {
                    let _ = wr32(&mut rb, b, 0x0082_0760 + 4 * g64, 0x0000_0000);
                }
                if rd32(&mut rb, b, TPC_DEF_OFFS[g]) != 0 {
                    let _ = wr32(&mut rb, b, TPC_DEF_OFFS[g], 0x0000_0000);
                }
                if rd32(&mut rb, b, TPC_CP_OFFS[g]) != 0 {
                    let _ = wr32(&mut rb, b, TPC_CP_OFFS[g], 0x0000_0000);
                }
                if rd32(&mut rb, b, 0x0082_0838 + 4 * g64) != 0 {
                    let _ = wr32(&mut rb, b, 0x0082_0838 + 4 * g64, 0x0000_0000);
                }
                if rd32(&mut rb, b, 0x0082_0A40 + 4 * g64) != 0 {
                    let _ = wr32(&mut rb, b, 0x0082_0A40 + 4 * g64, 0x0000_0000);
                }
            }

            let _ = writeln!(
                out,
                "  [{}] UNLOCK_WRITE: EN_SW 0x{:x}->0x{:x} | D8 0x{:08x}->0x{:08x} | DC 0x{:08x}->0x{:08x}",
                tag, en_pre, en_post, d8_pre, d8_post, dc_pre, dc_post
            );

            // Step D: Restore ALL other diffing NV_FUSE shadows (0x820100..0x824FFC) EXCEPT TPC floorsweep, PRIV_SEC_EN, RDIS!
            let mut rdis_in_diff = false;
            if full_fuse_restore && !fuse_diffs.is_empty() {
                let mut restored_ok = 0u32;
                let mut restored_tried = 0u32;
                for &(off, cold_v, cur_v) in &fuse_diffs {
                    if off == 0x0082_1058 {
                        rdis_in_diff = true;
                        continue;
                    }
                    if off < 0x0082_0100 || off == 0x0082_0434 || is_floorsweep_tpc_reg(off) {
                        continue;
                    }
                    // Skip FEAT / PLM / status / read-only FPF decode? Try restoring non-status fuse shadows safely!
                    restored_tried += 1;
                    let _ = wr32(&mut rb, b, off as u64, cold_v);
                    // Live TPC guard: if restoring any undocumented mirror register flips GPC0 STAT away from 0x30, revert immediately!
                    if rd32(&mut rb, b, 0x0082_0C38) != 0x30 {
                        let _ = wr32(&mut rb, b, off as u64, cur_v);
                        let _ = writeln!(
                            out,
                            "    FUSE_RESTORE_SKIP_TPC 0x{:06x}: reverted 0x{:08x} -> 0x{:08x} (kept G0_STAT=0x{:x})",
                            off,
                            cold_v,
                            cur_v,
                            rd32(&mut rb, b, 0x0082_0C38)
                        );
                        continue;
                    }
                    let after_v = rd32(&mut rb, b, off as u64);
                    if after_v == cold_v {
                        restored_ok += 1;
                    }
                    if restored_tried <= 100 {
                        let _ = writeln!(
                            out,
                            "    FUSE_RESTORE 0x{:06x}: 0x{:08x} -> 0x{:08x} (want 0x{:08x} ok={})",
                            off, cur_v, after_v, cold_v, after_v == cold_v
                        );
                    }
                }
                let _ = writeln!(
                    out,
                    "  [{}] FUSE_RESTORE_SUMMARY: {}/{} matched | SEC2_HWCFG2_NOW=0x{:08x}",
                    tag,
                    restored_ok,
                    restored_tried,
                    rd32(&mut rb, b, 0x0084_00F4)
                );
            }

            let boot0 = rd32(&mut rb, b, 0x0000_0000);
            let pmc_en = rd32(&mut rb, b, 0x0000_0200);
            let gfw = rd32(&mut rb, b, 0x0011_8234);
            let prom0 = rd32(&mut rb, b, 0x0030_0000);
            let prom1 = rd32(&mut rb, b, 0x0030_0004);
            let ptop_g = rd32(&mut rb, b, 0x0002_2430);
            let ptop_t = rd32(&mut rb, b, 0x0002_2434);
            let priv_pre = rd32(&mut rb, b, 0x0082_0434);
            let crc_now = rd32(&mut rb, b, FUSE_CRC);
            let _ = writeln!(
                out,
                "  [{}] PRE_OS_DIAG: BOOT0=0x{:08x} PMC_EN=0x{:08x} GFW=0x{:04x} NV_PROM=0x{:08x}:0x{:08x} PTOP={}x{} PRIV_SEC_EN=0x{:x} CRC=0x{:04x}",
                tag, boot0, pmc_en, gfw, prom0, prom1, ptop_g, ptop_t, priv_pre, crc_now
            );

            if run_ifr {
                // Note: PRIV_SEC_EN / RDIS / DSOV are restored INSIDE replay_nv_prom_ifr_and_wait_gfw
                // AFTER loading & verifying SEC2 SRAM, RIGHT BEFORE firing SEC2 RISC-V!
                let _ = replay_nv_prom_ifr_and_wait_gfw(
                    out,
                    &mut rb,
                    gpu,
                    cold_pmc_en,
                    cold_pmc_dev,
                    restore_priv_sec,
                    rdis_in_diff,
                    restore_dsov,
                    &tag,
                );
            } else if restore_priv_sec {
                let _ = wr32(&mut rb, b, 0x0082_0434, 1);
                let priv_post = rd32(&mut rb, b, 0x0082_0434);
                let g0_o = rd32(&mut rb, b, 0x0082_0760);
                let g0_s = rd32(&mut rb, b, 0x0082_0C38);
                let dc_after = rd32(&mut rb, b, 0x0082_00DC);
                let _ = writeln!(
                    out,
                    "  [{}] PRIV_SEC_RESTORE: PRIV_SEC_EN 0x{:x}->0x{:x} | G0_OPT=0x{:x} G0_STAT=0x{:x} PLM_DC=0x{:08x}",
                    tag, priv_pre, priv_post, g0_o, g0_s, dc_after
                );
            }

            restore_mse_temp(out, &mut rb, gpu, orig_cmd);
        }

        // Restore FULL BIOS POST PCI config space + gentle Link Retrain
        restore_gpu_pci_full(out, &mut rb, gpu, &bars, true);

        // Final post-IFR & post-retrain read-only verification across ALL 6 GPCs
        if let Some(orig_cmd) = enable_mse_temp(out, &mut rb, gpu) {
            let b = gpu.bar0;
            let boot0 = rd32(&mut rb, b, 0x0000_0000);
            let opt_gpc = rd32(&mut rb, b, 0x0082_0350);
            let dsov_f = rd32(&mut rb, b, 0x0082_0084);
            let priv_f = rd32(&mut rb, b, 0x0082_0434);
            let crc_f = rd32(&mut rb, b, FUSE_CRC);
            gfw_final = rd32(&mut rb, b, 0x0011_8234);
            fb_final = rd32(&mut rb, b, 0x0011_83A4);
            let gsp_f = rd32(&mut rb, b, 0x0011_0100);
            let mut ok6 = !is_badf(boot0) && boot0 == 0xB740_00A1 && opt_gpc == 0;
            let mut st_arr = [0u32; 6];
            let mut op_arr = [0u32; 6];
            for g in 0usize..6usize {
                op_arr[g] = rd32(&mut rb, b, 0x0082_0760 + 4 * (g as u64));
                st_arr[g] = rd32(&mut rb, b, 0x0082_0C38 + 4 * (g as u64));
                if op_arr[g] != 0 || st_arr[g] != 0x30 {
                    ok6 = false;
                }
            }
            restore_mse_temp(out, &mut rb, gpu, orig_cmd);
            all_gpc_48sm = ok6;
            let _ = writeln!(
                out,
                "  [{}] FINAL_HANDOFF_VERIFY: PASS={} GFW=0x{:04x} GSP=0x{:08x} FB=0x{:08x} BOOT0=0x{:08x} DSOV={} PRIV_SEC_EN={} CRC=0x{:04x} OPT_GPC=0x{:x} G0..G5_OPT=[{:x},{:x},{:x},{:x},{:x},{:x}] G0..G5_STAT=[{:x},{:x},{:x},{:x},{:x},{:x}]",
                tag, ok6, gfw_final, gsp_f, fb_final, boot0, dsov_f, priv_f, crc_f, opt_gpc,
                op_arr[0], op_arr[1], op_arr[2], op_arr[3], op_arr[4], op_arr[5],
                st_arr[0], st_arr[1], st_arr[2], st_arr[3], st_arr[4], st_arr[5]
            );
        }
    }

    dump_glitch_security_snapshot(out, gpu, &post_tag);
    match save_dump_to_usb(out, false) {
        Ok(n) => println!("  SAVED OK: \\ga104m_preos_dump.txt ({} bytes)", n),
        Err(e) => println!("  SAVE ERROR: {}", e),
    }
    boot::stall(Duration::from_millis(500));

    let gfw_done = !is_badf(gfw_final) && (gfw_final & 0xFF) == 0xFF;
    if all_gpc_48sm && gfw_done {
        println!();
        println!("================================================================");
        println!(" *** JACKPOT! 48/48 SM + GFW_BOOT=0x{:04x} (FB={} MiB) READY! ***", gfw_final, fb_final);
        println!(" ALL 6 GPCs = 0x30 | GFW COMPLETE | FULL PCI CONFIG RESTORED");
        println!(" >>> DO NOT PRESS [R] (cold reboot resets GPU back to 46 SM)! <<<");
        println!(" >>> Press [Enter] NOW -> Windows Boot Manager -> open GPU-Z! <<<");
        println!("================================================================");
    } else if all_gpc_48sm {
        println!();
        println!("================================================================");
        println!(" *** 48/48 SM LIVE (GFW=0x{:04x}, FB=0x{:x}) ***", gfw_final, fb_final);
        println!(" >>> Check dump (FUSE_DIFF + BR_RET) or try [M] / [Enter]! <<<");
        println!("================================================================");
    } else {
        println!("  [HANDOFF] WARNING: Final G0..G5 not all 0x30 (GFW=0x{:04x}). Check dump!", gfw_final);
    }
    all_gpc_48sm
}

/// Helper: acquires a clean off_ms=600ms DSOV=0 shot via RDTSC servo (typically 1-3 shots),
/// remembering the winning timing in `hint_t_10` so subsequent stages hit on shot #1!
fn acquire_dsov0_shot(
    out: &mut String,
    gpu: &GpuFound,
    pch: &PchGpioInfo,
    bars: &SavedGpuBars,
    tsc_khz: u64,
    stage_prefix: &str,
    max_shots: u32,
    hint_t_10: &mut u64,
) -> Option<String> {
    let off_ms: u64 = 600;
    let mut servo = GlitchServo::new(*hint_t_10);

    for shot in 1u32..=max_shots {
        let t_10 = servo.next_delay(shot);

        let lbl = format!("{}_S{:02}_{}.{}us", stage_prefix, shot, t_10 / 10, t_10 % 10);
        let res = run_power_cycle_step_precise(out, gpu, pch, bars, off_ms, t_10, 60, tsc_khz, &lbl);
        if res == PowerCycleOutcome::Aborted {
            return None;
        }
        if res == PowerCycleOutcome::NoReturn {
            servo.record_no_return(t_10);
            boot::stall(Duration::from_millis(200));
            let _ = run_power_cycle_step_precise(out, gpu, pch, bars, 300, 1_000_000, 0, 0, "S_RECOVER");
            boot::stall(Duration::from_millis(60));
            continue;
        }

        let (mut dsov, mut g0_opt, mut g0_stat, mut crc, mut gfw) = (1u32, 1u32, 0x31u32, 0x4555u32, 1u32);
        if let Ok(mut rb) = unsafe {
            boot::open_protocol::<PciRootBridgeIo>(
                OpenProtocolParams {
                    handle: gpu.rb_handle,
                    agent: boot::image_handle(),
                    controller: None,
                },
                OpenProtocolAttributes::GetProtocol,
            )
        } {
            if let Some(orig_cmd) = enable_mse_temp(out, &mut rb, gpu) {
                dsov = rd32(&mut rb, gpu.bar0, 0x0082_0084);
                g0_opt = rd32(&mut rb, gpu.bar0, 0x0082_0760);
                g0_stat = rd32(&mut rb, gpu.bar0, 0x0082_0C38);
                crc = rd32(&mut rb, gpu.bar0, FUSE_CRC);
                gfw = rd32(&mut rb, gpu.bar0, 0x0011_8234);
                restore_mse_temp(out, &mut rb, gpu, orig_cmd);
            }
        }
        if (dsov == 0 || g0_opt == 0) && (g0_stat == 0x31 || g0_stat == 0x30) {
            *hint_t_10 = t_10;
            let _ = writeln!(out, "  *** ACQUIRED [{}]: DSOV={} G0_OPT=0x{:x} G0_STAT=0x{:x} CRC=0x{:04x} GFW=0x{:04x} ***", lbl, dsov, g0_opt, g0_stat, crc, gfw);
            println!("  *** HIT [{}]: DSOV={} CRC=0x{:04x} ***", lbl, dsov, crc);
            return Some(lbl);
        }
        servo.record_alive_miss(t_10, crc, gfw);
        boot::stall(Duration::from_millis(60));
    }
    None
}

/// Fast bounded adaptive binary edge-finder for ultra-short `off_ms` (e.g. 2ms / 10ms) testing
/// whether partial capacitor discharge at the VRM knee can reach DSOV=0 WITHOUT latching SCPM_MON=1!
/// Uses `SoftBrownoutBracket` (500..3600 us, auto-expanding 0..5000 us, ~1.5 us resolution in 12 shots)
/// and aborts early if shot 1 shows bulk caps kept GPU alive with zero POR (FUSEADDR unchanged).
/// Returns Some(tag) if it lands on a DSOV=0 && SEC_MON==0 gold state (leaving GPU in that state).
fn probe_soft_brownout_scpm0(
    out: &mut String,
    gpu: &GpuFound,
    pch: &PchGpioInfo,
    bars: &SavedGpuBars,
    tsc_khz: u64,
    off_ms: u64,
    tag_prefix: &str,
) -> Option<String> {
    let mut bracket = SoftBrownoutBracket::new();
    let _ = writeln!(
        out,
        "\n  --- SOFT_BROWNOUT_PROBE [{} off_ms={}ms]: searching edge (500..3600us adaptive) for DSOV=0 & SEC_MON==0 ---",
        tag_prefix, off_ms
    );
    for shot in 1u32..=12u32 {
        let t_10 = bracket.next_delay();
        let lbl = format!("{}_S{:02}_{}.{}us", tag_prefix, shot, t_10 / 10, t_10 % 10);
        let res = run_power_cycle_step_precise(out, gpu, pch, bars, off_ms, t_10, 60, tsc_khz, &lbl);
        if res == PowerCycleOutcome::Aborted {
            return None;
        }
        if res == PowerCycleOutcome::NoReturn {
            bracket.record_no_return(t_10);
            boot::stall(Duration::from_millis(150));
            let _ = run_power_cycle_step_precise(out, gpu, pch, bars, 300, 1_000_000, 0, 0, "SB_RECOVER");
            boot::stall(Duration::from_millis(60));
            if bracket.converged() {
                break;
            }
            continue;
        }
        let (mut dsov, mut crc, mut gfw, mut faddr, mut priv_sec, mut sec_mon, mut scpm_m, mut pod_m) =
            (1u32, 0u32, 0u32, 0x23Fu32, 1u32, 0u32, 0u32, 0u32);
        if let Ok(mut rb) = unsafe {
            boot::open_protocol::<PciRootBridgeIo>(
                OpenProtocolParams {
                    handle: gpu.rb_handle,
                    agent: boot::image_handle(),
                    controller: None,
                },
                OpenProtocolAttributes::GetProtocol,
            )
        } {
            if let Some(orig_cmd) = enable_mse_temp(out, &mut rb, gpu) {
                let b = gpu.bar0;
                dsov = rd32(&mut rb, b, 0x0082_0084);
                crc = rd32(&mut rb, b, FUSE_CRC);
                gfw = rd32(&mut rb, b, 0x0011_8234);
                faddr = rd32(&mut rb, b, FUSE_ADDR);
                priv_sec = rd32(&mut rb, b, 0x0082_0434);
                sec_mon = rd32(&mut rb, b, 0x0082_5800);
                scpm_m = rd32(&mut rb, b, 0x0082_5898);
                pod_m = rd32(&mut rb, b, 0x0082_58A0);
                restore_mse_temp(out, &mut rb, gpu, orig_cmd);
            }
        }
        let _ = writeln!(
            out,
            "  [{}] SOFT_OBS: DSOV={} PRIV={} FADDR=0x{:03x} CRC=0x{:04x} GFW=0x{:04x} SEC_MON=0x{:x} SCPM_M=0x{:x} POD_M=0x{:08x}",
            lbl, dsov, priv_sec, faddr, crc, gfw, sec_mon, scpm_m, pod_m
        );
        if dsov == 0 && sec_mon == 0 && scpm_m == 0 {
            let _ = writeln!(out, "  *** GOLD_DISCOVERY [{}]: DSOV=0 WITH SEC_MON=0 & SCPM_M=0! ***", lbl);
            println!("  *** GOLD [{}]: DSOV=0 WITH SEC_MON=0 (SCPM CLEAN)! ***", lbl);
            return Some(lbl);
        }
        if dsov == 0 {
            let _ = writeln!(out, "  [{}] SOFT_DSOV0_WITH_SECMON=0x{:x} (edge found, stopping bracket)", lbl, sec_mon);
            return None;
        }
        // Note: run_power_cycle_step_precise resets FUSE_ADDR 0x101->0x23F if POR didn't happen,
        // so check res == Normal && gfw == 0x03ff (cold BIOS GFW survived untouched => zero POR!)
        if shot == 1 && res == PowerCycleOutcome::Normal && (gfw & 0xFF) == 0xFF && scpm_m == 0 {
            let _ = writeln!(out, "  [{}] SOFT_NO_POR_CAPS_HELD (GFW=0x{:04x} survived -> skipping off_ms={}ms)", lbl, gfw, off_ms);
            break;
        }
        bracket.record_alive_miss(t_10);
        if bracket.converged() {
            let _ = writeln!(out, "  [{}] SOFT_BRACKET_CONVERGED: lo={}.{}us hi={}.{}us (no DSOV=0)", lbl, bracket.lo / 10, bracket.lo % 10, bracket.hi / 10, bracket.hi % 10);
            break;
        }
        boot::stall(Duration::from_millis(50));
    }
    None
}

/// Helper: unlocks 48/48 SM and optionally restores all diffing writable NV_FUSE shadows
/// (excluding TPC + PRIV_SEC_EN + RDIS, and when `keep_debug_mode == true` also preserving all
/// 6 *_DEBUG_DIS fuses at 0 so SEC2 & GSP remain in DBGMODE=1!).
/// Uses exact non-contiguous TPC_DEF_OFFS / TPC_CP_OFFS and unlocks all 14 FUSE/FEAT PLMs.
/// Returns whether RDIS (0x821058) differed from cold BIOS.
fn unlock_48sm_and_restore_fuses(
    out: &mut String,
    rb: &mut PciRootBridgeIo,
    b: u64,
    cold_fuses: &[(u32, u32)],
    restore_non_tpc: bool,
    keep_debug_mode: bool,
    tag: &str,
) -> bool {
    let _ = wr32(rb, b, 0x0082_0040, 1); // EN_SW_OVERRIDE = 1
    for &plm_off in &FUSE_ALL_PLMS {
        let pv = rd32(rb, b, plm_off);
        if !is_badf(pv) && ((pv >> 4) & 1) == 0 {
            let _ = wr32(rb, b, plm_off, 0xFFFF_FFFF);
        }
    }
    // Unlock 48/48 SM across all 6 GPCs using exact non-contiguous DEF/CP tables
    if rd32(rb, b, 0x0082_0350) != 0 {
        let _ = wr32(rb, b, 0x0082_0350, 0);
    }
    for g in 0usize..6usize {
        let g64 = g as u64;
        if g == 0 || rd32(rb, b, 0x0082_0760 + 4 * g64) != 0 {
            let _ = wr32(rb, b, 0x0082_0760 + 4 * g64, 0);
        }
        for reg in [TPC_DEF_OFFS[g], TPC_CP_OFFS[g], 0x0082_0838 + 4 * g64, 0x0082_0A40 + 4 * g64] {
            if rd32(rb, b, reg) != 0 {
                let _ = wr32(rb, b, reg, 0);
            }
        }
    }

    let mut rdis_in_diff = false;
    if restore_non_tpc && !cold_fuses.is_empty() {
        let mut ok_cnt = 0u32;
        let mut tried_cnt = 0u32;
        let mut dbg_kept = 0u32;
        let mut mismatch_cnt = 0u32;
        for &(off, cold_v) in cold_fuses {
            let cur_v = rd32(rb, b, off as u64);
            if cur_v == cold_v {
                continue;
            }
            if off == 0x0082_1058 {
                rdis_in_diff = true;
                continue;
            }
            if off < 0x0082_0100 || off == 0x0082_0434 || off == 0x0082_0164 || is_floorsweep_tpc_reg(off) {
                continue;
            }
            if keep_debug_mode && is_debug_dis_fuse(off) {
                dbg_kept += 1;
                continue;
            }
            tried_cnt += 1;
            let _ = wr32(rb, b, off as u64, cold_v);
            if rd32(rb, b, 0x0082_0C38) != 0x30 {
                let _ = wr32(rb, b, off as u64, cur_v);
                let _ = writeln!(out, "  [{}] SKIP_TPC_MIRROR 0x{:06x}", tag, off);
                continue;
            }
            let after_v = rd32(rb, b, off as u64);
            if after_v == cold_v {
                ok_cnt += 1;
            } else if mismatch_cnt < 16 {
                mismatch_cnt += 1;
                let _ = writeln!(
                    out,
                    "  [{}] FUSE_MISMATCH 0x{:06x}: pre=0x{:08x} want=0x{:08x} post=0x{:08x}",
                    tag, off, cur_v, cold_v, after_v
                );
            }
        }
        let _ = writeln!(
            out,
            "  [{}] FUSE_RESTORE(keep_dbg={}): {}/{} matched (dbg_kept={}) | SEC2_HWCFG2=0x{:08x} GSP_HWCFG2=0x{:08x} G0_STAT=0x{:x}",
            tag,
            keep_debug_mode,
            ok_cnt,
            tried_cnt,
            dbg_kept,
            rd32(rb, b, 0x0084_00F4),
            rd32(rb, b, 0x0011_00F4),
            rd32(rb, b, 0x0082_0C38)
        );
    }
    rdis_in_diff
}

/// Step 9 (v2.3.3): 3-Stage Clean GSP FWSEC-DEBUG SB19 + Ultra-Short Soft-Brownout SCPM=0 Engine ([N] PRIMARY)
/// Stops IMMEDIATELY on the first stage that achieves 48/48 SM + GFW_BOOT=0x03ff!
///   Stage 1: Clean single-shot FWSEC-DEBUG SB19 (SPI 0x26E00, PRIV=0, BME+SUBSYS+FBIF_TRANSCFG0, desc_off=0;
///            only attempts raw desc_off=0x9200 fallback if S1A left PLM_D0/DC untouched at 0xffffffff).
///   Stage 2: Clean single-shot FWSEC-DEBUG SB19 (SPI 0x26E00, PRIV=1 + all 14 COLD_BIOS PLMs).
///   Stage 3: Ultra-short VRM-knee Soft-Brownout SCPM=0 discovery probe (`off_ms = 2ms & 10ms`, adaptive
///            500..3600 us / 1.5 us bracket — avoids v1.0.0's proven 30..300ms dead band; auto-fires
///            FWSEC-PROD SB19 immediately if DSOV=0 && SEC_MON==0 is found).
///   Fallback: Saves full telemetry FIRST, then auto-recovers GPU cleanly to stock (GFW=0x03ff, FB=8192 MiB)
///             so Windows NEVER sees Code 43!
fn run_step9_v20_full_hybrid_engine(out: &mut String, gpu: &GpuFound, pch: &PchGpioInfo) -> bool {
    let _ = writeln!(
        out,
        "\n=========================================================================="
    );
    let _ = writeln!(
        out,
        "--- SECTION W: STEP 9 v2.3.3 CLEAN FWSEC-DEBUG SB19 + PRI-RING TELEM + ULTRA-SHORT (2/10ms) SCPM=0 PROBE + ZERO-CODE-43 ---"
    );
    let _ = writeln!(
        out,
        "=========================================================================="
    );

    let tsc_khz = calibrate_tsc_khz();
    let _ = writeln!(out, "  TSC_CALIB: {} ticks/ms (~{}.{} MHz)", tsc_khz, tsc_khz / 1000, (tsc_khz % 1000) / 100);
    println!("  [v2.3.3 FWSEC-DEBUG SB19] Clean FWSEC-DEBUG + PRI-Ring Telem + 2/10ms Soft-Brownout + Zero-Code-43");

    let (bars, cold_boot0, cold_pmc_en, cold_pmc_dev, cold_e218, cold_fuses, cold_plms) = {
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
                let _ = writeln!(out, "  ABORT: cannot open PciRootBridgeIo.");
                return false;
            }
        };
        let b_cap = capture_gpu_bars(&mut rb, gpu);
        let (mut cb0, mut pe, mut pd, mut e218) = (0u32, 0u32, 0u32, 0x0877_0092u32);
        let mut snap = Vec::new();
        let mut plms = Vec::with_capacity(FUSE_ALL_PLMS.len());
        if let Some(orig_cmd) = enable_mse_temp(out, &mut rb, gpu) {
            cb0 = rd32(&mut rb, gpu.bar0, 0x0000_0000);
            pe = rd32(&mut rb, gpu.bar0, 0x0000_0200);
            pd = rd32(&mut rb, gpu.bar0, 0x0000_0600);
            e218 = rd32(&mut rb, gpu.bar0, 0x0000_E218);
            for &po in &FUSE_ALL_PLMS {
                let pv = rd32(&mut rb, gpu.bar0, po);
                if !is_badf(pv) && pv != 0xDEAD_BEEF {
                    plms.push((po, pv));
                }
            }
            dump_boot_chain_diagnostics(out, &mut rb, gpu.bar0, "COLD_BIOS");
            dump_gfw_fmc_telemetry(out, &mut rb, gpu.bar0, "COLD_BIOS");
            let (s, _bf) = snapshot_cold_nv_fuse_full(&mut rb, gpu.bar0);
            snap = s;
            restore_mse_temp(out, &mut rb, gpu, orig_cmd);
        }
        (b_cap, cb0, pe, pd, e218, snap, plms)
    };
    let _ = writeln!(
        out,
        "  COLD_SNAP: BOOT0=0x{:08x} PMC=0x{:08x}/0x{:08x} E218=0x{:08x} REBAR_REG=0x{:03x} READABLE_FUSES={} COLD_PLMS={}",
        cold_boot0, cold_pmc_en, cold_pmc_dev, cold_e218, bars.rebar_ctl_reg, cold_fuses.len(), cold_plms.len()
    );

    let mut jackpot = false;
    let mut last_tag = String::from("NONE");
    let mut hint_t_10: u64 = 31_240; // Exact req=3124.0us (act~3135.4us) — dead center of v2.1/v2.2/v2.3 shot-1 hits!

    // ===== STAGE 1: CLEAN GSP FWSEC-DEBUG (SPI 0x26E00, PRIV=0, FULL PCI/SUBSYS + BME=1 + FBIF_TRANSCFG0) =====
    println!("  [STAGE 1/3] GSP FWSEC-DEBUG (PRIV=0, BME+SUBSYS+TRANSCFG0): SB19 (off=0) + raw off=0x9200...");
    if let Some(tag1) = acquire_dsov0_shot(out, gpu, pch, &bars, tsc_khz, "S1", 14, &mut hint_t_10) {
        last_tag = tag1;
        if let Ok(mut rb) = unsafe {
            boot::open_protocol::<PciRootBridgeIo>(
                OpenProtocolParams {
                    handle: gpu.rb_handle,
                    agent: boot::image_handle(),
                    controller: None,
                },
                OpenProtocolAttributes::GetProtocol,
            )
        } {
            restore_gpu_pci_full(out, &mut rb, gpu, &bars, false);
            if let Some(orig_cmd) = enable_mse_bme_temp(out, &mut rb, gpu) {
                let b = gpu.bar0;
                let _ = wr32(&mut rb, b, 0x0000_E208, 0x0000_0000);
                let rdis_diff = unlock_48sm_and_restore_fuses(out, &mut rb, b, &cold_fuses, true, true, "S1");
                let _ = wr32(&mut rb, b, 0x0000_1464, 0);
                if launch_gsp_fwsec_direct(
                    out, &mut rb, gpu, 0x0002_6E00, 0x19, true, 0, cold_pmc_en, cold_pmc_dev, cold_e218,
                    &cold_plms, false, false, false, false, "S1A_DBG_P0_SB19"
                ) {
                    let _ = wr32(&mut rb, b, 0x0082_0084, 1);
                    if rdis_diff { let _ = wr32(&mut rb, b, 0x0082_1058, 1); }
                    for &(po, pv) in &cold_plms { let _ = wr32(&mut rb, b, po, pv); }
                    let _ = wr32(&mut rb, b, 0x0082_0164, 1);
                    let _ = wr32(&mut rb, b, 0x0082_0434, 1);
                    jackpot = true;
                } else {
                    // Check FWSEC 0x3aeb PLM re-lock signature (#169): if S1A mutated PLM_D0/DC,
                    // skip dirty S1B so we don't contaminate telemetry on a partially-locked GPU!
                    let d0_after_s1a = rd32(&mut rb, b, 0x0082_00D0);
                    let dc_after_s1a = rd32(&mut rb, b, 0x0082_00DC);
                    if d0_after_s1a != 0xFFFF_FFFF || dc_after_s1a != 0xFFFF_FFFF {
                        let _ = writeln!(
                            out,
                            "  [S1] S1A_REACHED_FWSEC_3AEB: PLM_D0=0x{:08x} PLM_DC=0x{:08x} (skipping dirty S1B -> fresh shot for S2)",
                            d0_after_s1a, dc_after_s1a
                        );
                    } else {
                        let _ = wr32(&mut rb, b, 0x0000_1464, 0x0014_0000);
                        if launch_gsp_fwsec_direct(
                            out, &mut rb, gpu, 0x0002_6E00, 0x19, true, 0x0000_9200, cold_pmc_en, cold_pmc_dev, cold_e218,
                            &cold_plms, false, false, false, false, "S1B_DBG_P0_SB19_OFF92"
                        ) {
                            let _ = wr32(&mut rb, b, 0x0082_0084, 1);
                            if rdis_diff { let _ = wr32(&mut rb, b, 0x0082_1058, 1); }
                            for &(po, pv) in &cold_plms { let _ = wr32(&mut rb, b, po, pv); }
                            let _ = wr32(&mut rb, b, 0x0082_0164, 1);
                            let _ = wr32(&mut rb, b, 0x0082_0434, 1);
                            jackpot = true;
                        }
                    }
                }
                if !jackpot {
                    dump_gfw_fmc_telemetry(out, &mut rb, b, "S1_POST_GSP_DBG_P0");
                }
                restore_mse_temp(out, &mut rb, gpu, orig_cmd);
            }
        }
    }

    // ===== STAGE 2: SINGLE CLEAN GSP FWSEC-DEBUG (SPI 0x26E00, PRIV=1, ZERO LOCK-LEAK REPEATS!) =====
    if !jackpot {
        println!("  [STAGE 2/3] GSP FWSEC-DEBUG (PRIV=1, clean single-shot SB19 + full COLD PLMs)...");
        if let Some(tag2) = acquire_dsov0_shot(out, gpu, pch, &bars, tsc_khz, "S2", 14, &mut hint_t_10) {
            last_tag = tag2;
            if let Ok(mut rb) = unsafe {
                boot::open_protocol::<PciRootBridgeIo>(
                    OpenProtocolParams {
                        handle: gpu.rb_handle,
                        agent: boot::image_handle(),
                        controller: None,
                    },
                    OpenProtocolAttributes::GetProtocol,
                )
            } {
                restore_gpu_pci_full(out, &mut rb, gpu, &bars, false);
                if let Some(orig_cmd) = enable_mse_bme_temp(out, &mut rb, gpu) {
                    let b = gpu.bar0;
                    let _ = wr32(&mut rb, b, 0x0000_E208, 0x0000_0000);
                    let rdis_diff = unlock_48sm_and_restore_fuses(out, &mut rb, b, &cold_fuses, true, true, "S2");
                    let _ = wr32(&mut rb, b, 0x0000_1464, 0);
                    if launch_gsp_fwsec_direct(
                        out, &mut rb, gpu, 0x0002_6E00, 0x19, true, 0, cold_pmc_en, cold_pmc_dev, cold_e218,
                        &cold_plms, true, rdis_diff, true, false, "S2A_DBG_P1_SB19"
                    ) {
                        jackpot = true;
                    } else {
                        dump_gfw_fmc_telemetry(out, &mut rb, b, "S2_POST_GSP_DBG_P1");
                    }
                    restore_mse_temp(out, &mut rb, gpu, orig_cmd);
                }
            }
        }
    }

    // ===== STAGE 3: ULTRA-SHORT VRM-KNEE SOFT-BROWNOUT SCPM=0 PROBE (off_ms = 2ms & 10ms) =====
    // v1.0.0 already proved 30ms/80ms/300ms trip SCPM_M=1 at 3191..3215us without DSOV=0; test the
    // untested ultra-short capacitor knee (2ms & 10ms, adaptive 500..3600us bracket). If ANY shot
    // hits DSOV=0 && SEC_MON==0, immediately restore PROD fuses (48 SM) and fire FWSEC-PROD SB19!
    if !jackpot {
        println!("  [STAGE 3/3] Ultra-Short Soft-Brownout SCPM=0 Probe (off_ms = 2ms, 10ms)...");
        for &(sb_off_ms, sb_tag) in &[(2u64, "S3_OFF2"), (10u64, "S3_OFF10")] {
            if let Some(gold_tag) = probe_soft_brownout_scpm0(out, gpu, pch, &bars, tsc_khz, sb_off_ms, sb_tag) {
                last_tag = gold_tag;
                if let Ok(mut rb) = unsafe {
                    boot::open_protocol::<PciRootBridgeIo>(
                        OpenProtocolParams {
                            handle: gpu.rb_handle,
                            agent: boot::image_handle(),
                            controller: None,
                        },
                        OpenProtocolAttributes::GetProtocol,
                    )
                } {
                    restore_gpu_pci_full(out, &mut rb, gpu, &bars, false);
                    if let Some(orig_cmd) = enable_mse_bme_temp(out, &mut rb, gpu) {
                        let b = gpu.bar0;
                        let _ = wr32(&mut rb, b, 0x0000_E208, 0x0000_0000);
                        let rdis_diff = unlock_48sm_and_restore_fuses(out, &mut rb, b, &cold_fuses, true, false, "S3_GOLD");
                        if launch_gsp_fwsec_direct(
                            out, &mut rb, gpu, 0x0003_5BAC, 0x19, true, 0, cold_pmc_en, cold_pmc_dev, cold_e218,
                            &cold_plms, true, rdis_diff, true, false, "S3_GOLD_PROD_SB19"
                        ) {
                            jackpot = true;
                        } else {
                            dump_gfw_fmc_telemetry(out, &mut rb, b, "S3_GOLD_POST");
                        }
                        restore_mse_temp(out, &mut rb, gpu, orig_cmd);
                    }
                }
                break;
            }
        }
    }

    // Restore full PCI config space & run FINAL_HANDOFF_VERIFY
    let mut all_gpc_48sm = false;
    let mut gfw_final = 0u32;
    let mut fb_final = 0u32;
    if let Ok(mut rb) = unsafe {
        boot::open_protocol::<PciRootBridgeIo>(
            OpenProtocolParams {
                handle: gpu.rb_handle,
                agent: boot::image_handle(),
                controller: None,
            },
            OpenProtocolAttributes::GetProtocol,
        )
    } {
        restore_gpu_pci_full(out, &mut rb, gpu, &bars, true);
        if let Some(orig_cmd) = enable_mse_temp(out, &mut rb, gpu) {
            let b = gpu.bar0;
            let boot0 = rd32(&mut rb, b, 0x0000_0000);
            let opt_gpc = rd32(&mut rb, b, 0x0082_0350);
            let dsov_f = rd32(&mut rb, b, 0x0082_0084);
            let priv_f = rd32(&mut rb, b, 0x0082_0434);
            let crc_f = rd32(&mut rb, b, FUSE_CRC);
            gfw_final = rd32(&mut rb, b, 0x0011_8234);
            fb_final = rd32(&mut rb, b, 0x0011_83A4);
            let gsp_f = rd32(&mut rb, b, 0x0011_0100);
            let mut ok6 = !is_badf(boot0) && boot0 == cold_boot0 && opt_gpc == 0;
            let mut st_arr = [0u32; 6];
            let mut op_arr = [0u32; 6];
            for g in 0usize..6usize {
                op_arr[g] = rd32(&mut rb, b, 0x0082_0760 + 4 * (g as u64));
                st_arr[g] = rd32(&mut rb, b, 0x0082_0C38 + 4 * (g as u64));
                if op_arr[g] != 0 || st_arr[g] != 0x30 {
                    ok6 = false;
                }
            }
            restore_mse_temp(out, &mut rb, gpu, orig_cmd);
            all_gpc_48sm = ok6;
            let _ = writeln!(
                out,
                "  [{}] FINAL_HANDOFF_VERIFY: PASS={} JACKPOT={} GFW=0x{:04x} GSP=0x{:08x} FB=0x{:08x} BOOT0=0x{:08x} DSOV={} PRIV_SEC_EN={} CRC=0x{:04x} G0..G5_OPT=[{:x},{:x},{:x},{:x},{:x},{:x}] G0..G5_STAT=[{:x},{:x},{:x},{:x},{:x},{:x}]",
                last_tag, ok6, jackpot, gfw_final, gsp_f, fb_final, boot0, dsov_f, priv_f, crc_f,
                op_arr[0], op_arr[1], op_arr[2], op_arr[3], op_arr[4], op_arr[5],
                st_arr[0], st_arr[1], st_arr[2], st_arr[3], st_arr[4], st_arr[5]
            );
        }
    }

    let gfw_done = !is_badf(gfw_final) && (gfw_final & 0xFF) == 0xFF;

    // ANTI-CODE-43 GUARD: If none of the 3 stages achieved BOTH 48/48 SM + GFW_BOOT=0x03ff,
    // save full telemetry FIRST, then automatically recover the GPU to a 100% clean stock GFW=0x03ff
    // state so booting Windows NEVER hits NVIDIA Code 43!
    if !(all_gpc_48sm && gfw_done) {
        let _ = save_dump_to_usb(out, false);
        println!("  [ZERO-CODE-43 GUARD] Restoring clean stock GPU (GFW=0x03ff) so Windows driver loads cleanly...");
        let _ = run_power_cycle_step_precise(out, gpu, pch, &bars, 300, 1_000_000, 0, 0, "ANTI_C43_RECOVER");
        let (mut rec_gfw, mut rec_fb, mut rec_boot0) = (0u32, 0u32, 0u32);
        if let Ok(mut rb) = unsafe {
            boot::open_protocol::<PciRootBridgeIo>(
                OpenProtocolParams {
                    handle: gpu.rb_handle,
                    agent: boot::image_handle(),
                    controller: None,
                },
                OpenProtocolAttributes::GetProtocol,
            )
        } {
            restore_gpu_pci_full(out, &mut rb, gpu, &bars, true);
            if let Some(orig_cmd) = enable_mse_temp(out, &mut rb, gpu) {
                let b = gpu.bar0;
                for _ in 0..80 {
                    rec_boot0 = rd32(&mut rb, b, 0x0000_0000);
                    rec_gfw = rd32(&mut rb, b, 0x0011_8234);
                    rec_fb = rd32(&mut rb, b, 0x0011_83A4);
                    if !is_badf(rec_gfw) && (rec_gfw & 0xFF) == 0xFF && rec_fb == 0x2000 {
                        break;
                    }
                    boot::stall(Duration::from_millis(25));
                }
                restore_mse_temp(out, &mut rb, gpu, orig_cmd);
            }
        }
        let rec_ok = rec_boot0 == cold_boot0 && (rec_gfw & 0xFF) == 0xFF;
        let _ = writeln!(
            out,
            "  [ANTI_CODE43_RECOVERY] SAFE_STOCK={} BOOT0=0x{:08x} GFW=0x{:04x} FB=0x{:08x} ({} MiB)",
            rec_ok, rec_boot0, rec_gfw, rec_fb, rec_fb
        );
        match save_dump_to_usb(out, false) {
            Ok(n) => println!("  SAVED OK: \\ga104m_preos_dump.txt ({} bytes)", n),
            Err(e) => println!("  SAVE ERROR: {}", e),
        }
        boot::stall(Duration::from_millis(500));
        println!();
        println!("================================================================");
        println!(" *** 3-STAGE FWSEC-DEBUG SB19 DONE | ANTI-CODE-43 STOCK RECOVERY={} ***", rec_ok);
        println!(" GPU IS CLEAN & HEALTHY (GFW=0x{:04x}, FB={} MiB) -> ZERO CODE 43!", rec_gfw, rec_fb);
        println!(" >>> Press [Enter] to boot straight into Windows & send dump! <<<");
        println!("================================================================");
        return false;
    }

    match save_dump_to_usb(out, false) {
        Ok(n) => println!("  SAVED OK: \\ga104m_preos_dump.txt ({} bytes)", n),
        Err(e) => println!("  SAVE ERROR: {}", e),
    }
    boot::stall(Duration::from_millis(500));

    println!();
    println!("================================================================");
    println!(" *** JACKPOT! 48/48 SM + GFW_BOOT=0x{:04x} (FB={} MiB) READY! ***", gfw_final, fb_final);
    println!(" ALL 6 GPCs = 0x30 | GFW COMPLETE | FULL PCI CONFIG RESTORED");
    println!(" >>> DO NOT PRESS [R] (cold reboot resets GPU back to 46 SM)! <<<");
    println!(" >>> Press [Enter] NOW -> Windows Boot Manager -> open GPU-Z! <<<");
    println!("================================================================");
    true
}

/// Step 8 (v1.2.0): GFW Revival Lab ([K]) — runs two fast hardware experiments in one boot:
///   K1: 0.5-us micro-scan across the gap between GFW=0x0000 (DSOV=0) and GFW=0x0001 (DSOV=1)
///       to check if ANY timing has DSOV==0 AND hardware IFR already started (GFW >= 1)!
///   K2: PCIe Secondary Bus Reset (SBR on Root Port 00:01.0 Bridge Control 0x3E bit 6) right
///       after 48/48 SM unlock to test if Hot Reset boots GFW=0x03ff while preserving 48 SM!
fn run_step8_gfw_revival_lab(out: &mut String, gpu: &GpuFound, pch: &PchGpioInfo) -> bool {
    let _ = writeln!(
        out,
        "\n=========================================================================="
    );
    let _ = writeln!(
        out,
        "--- SECTION V: STEP 8 GFW REVIVAL LAB (K1 MICRO-GAP + K2 PCIE SBR) ---"
    );
    let _ = writeln!(
        out,
        "=========================================================================="
    );

    let tsc_khz = calibrate_tsc_khz();
    let bars = {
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
            Err(_) => return false,
        };
        capture_gpu_bars(&mut rb, gpu)
    };

    // K1: Find DSOV=0 edge at off_ms=600ms, then walk UP in 0.5 us steps into GFW=0x0001!
    println!("  [K1] Locating off_ms=600ms DSOV=0 edge and scanning +0.5us toward GFW=0x0001...");
    let off_ms = 600u64;
    let mut lo = 30_600u64;
    let mut hi = 32_100u64;
    let mut dsov0_t: Option<u64> = None;

    for shot in 1u32..=10u32 {
        let t_10 = if shot == 1 { 31_300 } else { (lo + hi) / 2 };
        let lbl = format!("K1_BIN{:02}_{}.{}us", shot, t_10 / 10, t_10 % 10);
        let res = run_power_cycle_step_precise(out, gpu, pch, &bars, off_ms, t_10, 60, tsc_khz, &lbl);
        if res == PowerCycleOutcome::Aborted {
            let _ = save_dump_to_usb(out, false);
            return false;
        }
        if res == PowerCycleOutcome::NoReturn {
            lo = t_10;
            boot::stall(Duration::from_millis(250));
            let _ = run_power_cycle_step_precise(out, gpu, pch, &bars, 300, 1_000_000, 0, 0, "K1_REC");
            boot::stall(Duration::from_millis(80));
            continue;
        }
        let (mut dsov, mut gfw) = (1u32, 0u32);
        if let Ok(mut rb) = unsafe {
            boot::open_protocol::<PciRootBridgeIo>(
                OpenProtocolParams { handle: gpu.rb_handle, agent: boot::image_handle(), controller: None },
                OpenProtocolAttributes::GetProtocol,
            )
        } {
            if let Some(oc) = enable_mse_temp(out, &mut rb, gpu) {
                dsov = rd32(&mut rb, gpu.bar0, 0x0082_0084);
                gfw = rd32(&mut rb, gpu.bar0, 0x0011_8234);
                restore_mse_temp(out, &mut rb, gpu, oc);
            }
        }
        if dsov == 0 {
            dsov0_t = Some(t_10);
            if gfw != 0 {
                let _ = writeln!(out, "  *** K1 GOLD HIT [{}]: DSOV=0 AND GFW=0x{:04x}!! ***", lbl, gfw);
                break;
            }
            lo = t_10;
        } else {
            hi = t_10;
        }
        if hi.saturating_sub(lo) <= 20 && dsov0_t.is_some() {
            break;
        }
        boot::stall(Duration::from_millis(80));
    }

    if let Some(base_t) = dsov0_t {
        let _ = writeln!(out, "  [K1] Walking +0.5us from DSOV=0 base={}.{}us (up to +8.0us)...", base_t / 10, base_t % 10);
        for step in 1u64..=14u64 {
            let t_10 = base_t + step * 5;
            let lbl = format!("K1_UP{:02}_{}.{}us", step, t_10 / 10, t_10 % 10);
            let res = run_power_cycle_step_precise(out, gpu, pch, &bars, off_ms, t_10, 60, tsc_khz, &lbl);
            if res == PowerCycleOutcome::NoReturn || res == PowerCycleOutcome::Aborted {
                let _ = run_power_cycle_step_precise(out, gpu, pch, &bars, 300, 1_000_000, 0, 0, "K1_UPREC");
                continue;
            }
            let (mut dsov, mut gfw, mut gsp) = (1u32, 0u32, 0u32);
            if let Ok(mut rb) = unsafe {
                boot::open_protocol::<PciRootBridgeIo>(
                    OpenProtocolParams { handle: gpu.rb_handle, agent: boot::image_handle(), controller: None },
                    OpenProtocolAttributes::GetProtocol,
                )
            } {
                if let Some(oc) = enable_mse_temp(out, &mut rb, gpu) {
                    dsov = rd32(&mut rb, gpu.bar0, 0x0082_0084);
                    gfw = rd32(&mut rb, gpu.bar0, 0x0011_8234);
                    gsp = rd32(&mut rb, gpu.bar0, 0x0011_0100);
                    restore_mse_temp(out, &mut rb, gpu, oc);
                }
            }
            let _ = writeln!(out, "  [K1_SCAN] {} -> DSOV={} GFW=0x{:04x} GSP=0x{:08x}", lbl, dsov, gfw, gsp);
            if dsov == 0 && gfw != 0 {
                let _ = writeln!(out, "  *** K1 JACKPOT: DSOV=0 WITH HARDWARE GFW=0x{:04x}!! ***", gfw);
                println!("  *** K1 JACKPOT: DSOV=0 + GFW=0x{:04x}! ***", gfw);
                break;
            }
            if dsov == 1 && gfw != 0 && step >= 3 {
                let _ = writeln!(out, "  [K1] Reached DSOV=1 GFW=0x{:04x} boundary at {}.{}us -> moving to K2 SBR.", gfw, t_10 / 10, t_10 % 10);
                break;
            }
            boot::stall(Duration::from_millis(80));
        }
    }

    // K2: Latch DSOV=0 -> write 48/48 SM -> fire PCIe SBR (Secondary Bus Reset on Root Port)
    println!("  [K2] Testing PCIe SBR (Hot Reset) after 48/48 SM unlock...");
    let target_t = dsov0_t.unwrap_or(31_220);
    let mut k2_ready = false;
    for attempt in 0u64..4u64 {
        let t_try = target_t.saturating_sub(attempt * 5);
        let lbl = format!("K2_PREP{}_{}.{}us", attempt, t_try / 10, t_try % 10);
        let res = run_power_cycle_step_precise(out, gpu, pch, &bars, off_ms, t_try, 60, tsc_khz, &lbl);
        if res == PowerCycleOutcome::NoReturn {
            let _ = run_power_cycle_step_precise(out, gpu, pch, &bars, 300, 1_000_000, 0, 0, "K2_REC");
            continue;
        }
        if let Ok(mut rb) = unsafe {
            boot::open_protocol::<PciRootBridgeIo>(
                OpenProtocolParams { handle: gpu.rb_handle, agent: boot::image_handle(), controller: None },
                OpenProtocolAttributes::GetProtocol,
            )
        } {
            if let Some(oc) = enable_mse_temp(out, &mut rb, gpu) {
                let b = gpu.bar0;
                if rd32(&mut rb, b, 0x0082_0084) == 0 {
                    let _ = wr32(&mut rb, b, 0x0082_0040, 1);
                    let _ = wr32(&mut rb, b, 0x0082_00D8, 0xFFFF_FFFF);
                    let _ = wr32(&mut rb, b, 0x0082_00DC, 0xFFFF_FFFF);
                    let _ = wr32(&mut rb, b, 0x0082_0760, 0x0000_0000);
                    let g0_s = rd32(&mut rb, b, 0x0082_0C38);
                    let _ = writeln!(out, "  [K2_PRE_SBR] 48/48 SM armed: G0_OPT=0x{:x} G0_STAT=0x{:x}", rd32(&mut rb, b, 0x0082_0760), g0_s);
                    k2_ready = g0_s == 0x30;
                }
                restore_mse_temp(out, &mut rb, gpu, oc);
            }
        }
        if k2_ready {
            break;
        }
    }

    let mut sbr_48sm_gfw = false;
    if k2_ready {
        if let Ok(mut rb) = unsafe {
            boot::open_protocol::<PciRootBridgeIo>(
                OpenProtocolParams { handle: gpu.rb_handle, agent: boot::image_handle(), controller: None },
                OpenProtocolAttributes::GetProtocol,
            )
        } {
            if let Some((rp_b, rp_d, rp_f)) = find_parent_root_port(&mut rb, gpu.bus) {
                let bctl_dw = rd_pci32(&mut rb, rp_b, rp_d, rp_f, 0x3C).unwrap_or(0);
                let bctl = ((bctl_dw >> 16) & 0xFFFF) as u16;
                let _ = wr_pci16(&mut rb, rp_b, rp_d, rp_f, 0x3E, bctl | 0x0040);
                boot::stall(Duration::from_millis(15));
                let _ = wr_pci16(&mut rb, rp_b, rp_d, rp_f, 0x3E, bctl & !0x0040);
                let mut back_ms = None;
                for ms in 1u32..=1000u32 {
                    boot::stall(Duration::from_millis(1));
                    let id = rd_pci32(&mut rb, gpu.bus, gpu.dev, gpu.fun, 0x00).unwrap_or(0xFFFF_FFFF);
                    if id == ((gpu.did as u32) << 16 | (gpu.vid as u32)) {
                        back_ms = Some(ms);
                        break;
                    }
                }
                boot::stall(Duration::from_millis(300));
                restore_gpu_pci_full(out, &mut rb, gpu, &bars, true);
                if let Some(oc) = enable_mse_temp(out, &mut rb, gpu) {
                    let b = gpu.bar0;
                    let gfw = rd32(&mut rb, b, 0x0011_8234);
                    let gsp = rd32(&mut rb, b, 0x0011_0100);
                    let fb = rd32(&mut rb, b, 0x0011_83A4);
                    let dsov = rd32(&mut rb, b, 0x0082_0084);
                    let priv_e = rd32(&mut rb, b, 0x0082_0434);
                    let g0_o = rd32(&mut rb, b, 0x0082_0760);
                    let g0_s = rd32(&mut rb, b, 0x0082_0C38);
                    restore_mse_temp(out, &mut rb, gpu, oc);
                    let _ = writeln!(
                        out,
                        "  [K2_POST_SBR] back_ms={:?} GFW=0x{:04x} GSP=0x{:08x} FB=0x{:08x} DSOV={} PRIV_SEC_EN={} G0_OPT=0x{:x} G0_STAT=0x{:x}",
                        back_ms, gfw, gsp, fb, dsov, priv_e, g0_o, g0_s
                    );
                    println!(
                        "  [K2_POST_SBR] back={:?}ms GFW=0x{:04x} FB=0x{:x} G0_OPT=0x{:x} G0_STAT=0x{:x}",
                        back_ms, gfw, fb, g0_o, g0_s
                    );
                    sbr_48sm_gfw = g0_o == 0 && g0_s == 0x30 && !is_badf(gfw) && (gfw & 0xFF) == 0xFF;
                }
            }
        }
    }

    let _ = save_dump_to_usb(out, false);
    boot::stall(Duration::from_millis(500));
    println!("  [K] Step 8 GFW Revival Lab finished & saved to \\ga104m_preos_dump.txt!");
    sbr_48sm_gfw
}

/// Step 6: Multi-off_ms Nanosecond RDTSC (cli + SBREG fence) DSOV=0 Sniper + Live 48SM + FLR Test.
/// Eliminates UEFI timer-interrupt jitter (~10-20 us) down to <0.1 us and tests 4 discharge phases
/// (300ms, 80ms, 30ms, 600ms) with 0.5 us closed-loop servo. Stops immediately upon DSOV=0/RDIS=0/G0_OPT=0!
fn run_step6_rdtsc_multi_off_sniper(out: &mut String, gpu: &GpuFound, pch: &PchGpioInfo) {
    let _ = writeln!(
        out,
        "\n=========================================================================="
    );
    let _ = writeln!(
        out,
        "--- SECTION T: STEP 6 RDTSC (CLI+FENCE) MULTI-OFF_MS 0.5-us SNIPER ---"
    );
    let _ = writeln!(
        out,
        "=========================================================================="
    );

    let tsc_khz = calibrate_tsc_khz();
    let _ = writeln!(
        out,
        "  TSC_CALIB: {} ticks/ms (~{}.{} MHz) | cli_rdtsc_enabled={}",
        tsc_khz,
        tsc_khz / 1000,
        (tsc_khz % 1000) / 100,
        tsc_khz > 0
    );
    println!(
        "  [RDTSC] Calibrated: {}.{} MHz (cli+fence={})",
        tsc_khz / 1000,
        (tsc_khz % 1000) / 100,
        tsc_khz > 0
    );

    let bars = {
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
                let _ = writeln!(out, "  ABORT: cannot open PciRootBridgeIo.");
                return;
            }
        };
        capture_gpu_bars(&mut rb, gpu)
    };

    // 4 discharge regimes: (off_ms, lo_tenths_us, hi_tenths_us, max_bin_shots, servo_shots)
    let regimes: &[(u64, u64, u64, u32, u32)] = &[
        (300, 28_000, 34_000, 8, 14),
        (80,  12_000, 34_000, 8, 10),
        (30,   4_000, 34_000, 8, 10),
        (600, 28_000, 34_000, 7, 10),
    ];

    for &(off_ms, init_lo, init_hi, bin_cap, servo_cap) in regimes {
        let _ = writeln!(
            out,
            "\n  === REGIME off_ms={}ms (search={}.{}..{}.{} us) ===",
            off_ms,
            init_lo / 10, init_lo % 10,
            init_hi / 10, init_hi % 10
        );
        println!(
            "  [REGIME off={}ms] binary + 0.5us RDTSC servo ({}..{} us)...",
            off_ms, init_lo / 10, init_hi / 10
        );

        let mut lo = init_lo;
        let mut hi = init_hi;
        let mut in_servo = false;
        let mut t_servo = (lo + hi) / 2;
        let mut dumped_crc_for_regime = false;
        let total_shots = bin_cap + servo_cap;

        for shot in 1u32..=total_shots {
            let t_10: u64 = if !in_servo && hi > lo && (hi - lo) > 25 && shot <= bin_cap {
                (lo + hi) / 2
            } else {
                if !in_servo {
                    in_servo = true;
                    t_servo = core::cmp::min(hi, lo + 10);
                    let _ = writeln!(
                        out,
                        "  [SERVO off={}ms] Locked [{}.{}..{}.{}]us -> 0.5us sniper at {}.{}us",
                        off_ms, lo / 10, lo % 10, hi / 10, hi % 10, t_servo / 10, t_servo % 10
                    );
                }
                t_servo
            };

            let lbl = format!("R{}_S{:02}_{}.{}us", off_ms, shot, t_10 / 10, t_10 % 10);
            let res = run_power_cycle_step_precise(out, gpu, pch, &bars, off_ms, t_10, 60, tsc_khz, &lbl);

            if res == PowerCycleOutcome::Aborted {
                let _ = writeln!(out, "  RDTSC SNIPER ABORTED.");
                let _ = save_dump_to_usb(out, false);
                return;
            }

            if res == PowerCycleOutcome::NoReturn {
                if !in_servo {
                    if t_10 > lo && t_10 < hi {
                        lo = t_10;
                    }
                } else {
                    // +1.0 us nudge up
                    t_servo = core::cmp::min(35_000, t_servo + 10);
                }
                boot::stall(Duration::from_millis(250));
                let _ = run_power_cycle_step_precise(out, gpu, pch, &bars, 300, 1_000_000, 0, 0, "R_RECOVER");
                boot::stall(Duration::from_millis(80));
                continue;
            }

            let (mut dsov, mut rdis, mut g0_opt, mut crc, mut plm_dc) = (1u32, 1u32, 1u32, 0x4555u32, 0xFFFF_FF8Fu32);
            if let Ok(mut rb) = unsafe {
                boot::open_protocol::<PciRootBridgeIo>(
                    OpenProtocolParams {
                        handle: gpu.rb_handle,
                        agent: boot::image_handle(),
                        controller: None,
                    },
                    OpenProtocolAttributes::GetProtocol,
                )
            } {
                if let Some(orig_cmd) = enable_mse_temp(out, &mut rb, gpu) {
                    dsov = rd32(&mut rb, gpu.bar0, 0x0082_0084);
                    rdis = rd32(&mut rb, gpu.bar0, 0x0082_1058);
                    g0_opt = rd32(&mut rb, gpu.bar0, 0x0082_0760);
                    crc = rd32(&mut rb, gpu.bar0, FUSE_CRC);
                    plm_dc = rd32(&mut rb, gpu.bar0, 0x0082_00DC);
                    restore_mse_temp(out, &mut rb, gpu, orig_cmd);
                }
            }

            // JACKPOT: DSOV==0 OR RDIS==0 OR G0_OPT==0!
            if dsov == 0 || rdis == 0 || g0_opt == 0 {
                let _ = writeln!(
                    out,
                    "  *** RDTSC JACKPOT [{}]: DSOV={} RDIS={} G0_OPT=0x{:x} CRC=0x{:04x} PLM_DC=0x{:08x} ***",
                    lbl, dsov, rdis, g0_opt, crc, plm_dc
                );
                println!(
                    "  *** RDTSC JACKPOT [{}]: DSOV={} RDIS={} G0_OPT=0x{:x} CRC=0x{:04x} ***",
                    lbl, dsov, rdis, g0_opt, crc
                );
                let _ = probe_volatile_sm48_now(out, gpu, &lbl);
                test_pcie_flr_revival(out, gpu, &bars, &lbl);
                return;
            }

            if crc != 0x4555 && !dumped_crc_for_regime {
                dumped_crc_for_regime = true;
                let tag = format!("CRC{:04X}_{}", crc, lbl);
                dump_glitch_security_snapshot(out, gpu, &tag);
            }

            if !in_servo {
                if t_10 < hi && t_10 > lo {
                    hi = t_10;
                }
            } else if crc != 0x4555 {
                // -0.5 us razor step down!
                t_servo = core::cmp::max(500, t_servo.saturating_sub(5));
            } else {
                // -2.0 us step down toward CRC-flip / Goldilocks
                t_servo = core::cmp::max(500, t_servo.saturating_sub(20));
            }
            boot::stall(Duration::from_millis(80));
        }

        let _ = writeln!(
            out,
            "  REGIME off={}ms DONE: bracket=[{}.{}..{}.{}]us final_servo={}.{}us",
            off_ms, lo / 10, lo % 10, hi / 10, hi % 10, t_servo / 10, t_servo % 10
        );
    }

    let _ = writeln!(out, "  STEP 6 RDTSC MULTI-OFF SNIPER COMPLETE (no DSOV=0 latched across 4 regimes).");
    println!("  [RDTSC] All 4 regimes finished! Saving to USB...");
    let _ = save_dump_to_usb(out, false);
}

/// Step 5: Adaptive Binary-Search DSOV=0 / FLOORSWEEP_PLM Hunter + Live 48 SM Proof (max 20 shots).
/// Automatically tracks thermal/capacitor drift between 2900..3350 us:
///   - Phase 1 (binary bracket): narrows lo..hi to <=15 us around the exact cliff
///   - Phase 2 (fine jitter micro-sweep): scans [edge-30..edge+30] in 10 us steps until DSOV=0!
/// Also tests PLM_DC=0xFFFFFFFF on the first open-PLM DSOV=1 shot (one-time control probe).
fn run_step5_adaptive_dsov_hunter(out: &mut String, gpu: &GpuFound, pch: &PchGpioInfo) {
    let _ = writeln!(
        out,
        "\n=========================================================================="
    );
    let _ = writeln!(
        out,
        "--- SECTION S: STEP 5 ADAPTIVE BINARY-SEARCH DSOV=0 HUNTER + LIVE 48SM ---"
    );
    let _ = writeln!(
        out,
        "=========================================================================="
    );
    let bars = {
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
                let _ = writeln!(out, "  ABORT: cannot open PciRootBridgeIo.");
                return;
            }
        };
        capture_gpu_bars(&mut rb, gpu)
    };

    let mut lo: u64 = 2900;
    let mut hi: u64 = 3350;
    let mut in_servo = false;
    let mut t_servo: u64 = 3205;
    let mut dumped_crc_flip = false;

    for shot in 1u32..=28u32 {
        let t_us: u64 = if !in_servo && hi > lo && (hi - lo) > 3 && shot <= 8 {
            (lo + hi) / 2
        } else {
            if !in_servo {
                in_servo = true;
                t_servo = core::cmp::min(hi, lo + 2);
                let _ = writeln!(
                    out,
                    "  [SERVO] Bracket locked [{}..{}] -> entering 1-us closed-loop sniper at {}us!",
                    lo, hi, t_servo
                );
                println!("  [SERVO] Locked [{}..{}] -> 1-us sniper starting at {}us!", lo, hi, t_servo);
            }
            t_servo
        };

        let lbl = format!("H{:02}_{}us", shot, t_us);
        println!(
            "  [SNIPER {}/28] {}us (bracket=[{}..{}] servo={})...",
            shot, t_us, lo, hi, in_servo
        );
        let res = run_power_cycle_step_us(out, gpu, pch, &bars, 300, t_us, 60, &lbl);

        if res == PowerCycleOutcome::Aborted {
            let _ = writeln!(out, "  SNIPER ABORTED at shot {}.", shot);
            let _ = save_dump_to_usb(out, false);
            return;
        }

        if res == PowerCycleOutcome::NoReturn {
            if !in_servo {
                if t_us > lo && t_us < hi {
                    lo = t_us;
                }
            } else {
                // Too early -> nudge UP by +2 us (never jump over the 7-us Goldilocks window!)
                t_servo = core::cmp::min(3380, t_servo + 2);
            }
            boot::stall(Duration::from_millis(300));
            let _ = run_power_cycle_step_us(out, gpu, pch, &bars, 300, 100_000, 0, "H_RECOVER");
            boot::stall(Duration::from_millis(100));
            continue;
        }

        // GPU returned! Inspect DSOV, RDIS, G0_OPT, CRC, and PLM_DC right now
        let (mut dsov, mut rdis, mut g0_opt, mut crc, mut plm_dc) = (1u32, 1u32, 1u32, 0x4555u32, 0xFFFF_FF8Fu32);
        if let Ok(mut rb) = unsafe {
            boot::open_protocol::<PciRootBridgeIo>(
                OpenProtocolParams {
                    handle: gpu.rb_handle,
                    agent: boot::image_handle(),
                    controller: None,
                },
                OpenProtocolAttributes::GetProtocol,
            )
        } {
            if let Some(orig_cmd) = enable_mse_temp(out, &mut rb, gpu) {
                dsov = rd32(&mut rb, gpu.bar0, 0x0082_0084);
                rdis = rd32(&mut rb, gpu.bar0, 0x0082_1058);
                g0_opt = rd32(&mut rb, gpu.bar0, 0x0082_0760);
                crc = rd32(&mut rb, gpu.bar0, FUSE_CRC);
                plm_dc = rd32(&mut rb, gpu.bar0, 0x0082_00DC);
                restore_mse_temp(out, &mut rb, gpu, orig_cmd);
            }
        }

        // JACKPOT CONDITION: DSOV==0 OR RDIS==0 OR G0_OPT==0!
        if dsov == 0 || rdis == 0 || g0_opt == 0 {
            let _ = writeln!(
                out,
                "  *** SNIPER HIT GOLDILOCKS at shot {} ({}us): DSOV={} RDIS={} G0_OPT=0x{:x} CRC=0x{:04x} PLM_DC=0x{:08x} ***",
                shot, t_us, dsov, rdis, g0_opt, crc, plm_dc
            );
            println!(
                "  *** GOLDILOCKS HIT ({}us): DSOV={} RDIS={} G0_OPT=0x{:x} CRC=0x{:04x} ***",
                t_us, dsov, rdis, g0_opt, crc
            );
            let _ = probe_volatile_sm48_now(out, gpu, &lbl);
            return;
        }

        // First CRC!=0x4555 hit (e.g. 0x4557): dump full security snapshot to see what fuse bits flipped!
        if crc != 0x4555 && !dumped_crc_flip {
            dumped_crc_flip = true;
            let crc_tag = format!("CRC{:04X}_{}us", crc, t_us);
            dump_glitch_security_snapshot(out, gpu, &crc_tag);
        }

        // Alive with DSOV=1 -> step DOWN carefully toward the exact DSOV=0 razor edge!
        if !in_servo {
            if t_us < hi && t_us > lo {
                hi = t_us;
            }
        } else if crc != 0x4555 {
            // Right above Goldilocks (CRC=0x4557)! Nudge DOWN by just 1 us!
            t_servo = core::cmp::max(2880, t_servo.saturating_sub(1));
        } else {
            // Slightly above CRC-flip zone -> nudge DOWN by 3 us
            t_servo = core::cmp::max(2880, t_servo.saturating_sub(3));
        }
        boot::stall(Duration::from_millis(100));
    }

    let _ = writeln!(
        out,
        "  SNIPER FINISHED 28 shots without latching DSOV=0 (bracket=[{}..{}], final_servo={}us).",
        lo, hi, t_servo
    );
    println!(
        "  [SNIPER] Finished 28 shots (bracket=[{}..{}], servo={}us). Saved to USB!",
        lo, hi, t_servo
    );
    let _ = save_dump_to_usb(out, false);
}

/// Step 4B: Live Volatile 46 -> 48 SM (GPC0.TPC0) SW-Override Proof Test (ZERO OTP BURN!).
/// Triggers DSOV=0 at the Golden Window, then tests STRICTLY VOLATILE NV_FUSE shadow writes
/// (EN_SW_OVERRIDE=1, OPT_TPC_GPC0_DISABLE=0, stray DEF/CP/CTRL/OVR cleanup) and verifies
/// whether STATUS_OPT_TPC_GPC0 (0x820C38) drops to 0x30 (48/48 SM live!).
fn run_step4_volatile_sm48_proof(
    out: &mut String,
    gpu: &GpuFound,
    pch: &PchGpioInfo,
    preferred_us: Option<u64>,
) {
    let _ = writeln!(
        out,
        "\n=========================================================================="
    );
    let _ = writeln!(
        out,
        "--- SECTION R: STEP 4B LIVE VOLATILE 46->48 SM PROOF TEST (ZERO OTP BURN) ---"
    );
    let _ = writeln!(
        out,
        "=========================================================================="
    );
    let bars = {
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
                let _ = writeln!(out, "  ABORT: cannot open PciRootBridgeIo.");
                return;
            }
        };
        capture_gpu_bars(&mut rb, gpu)
    };

    // Build candidate list prioritizing preferred_us (if any) and proven 3000 us
    let mut candidates: [u64; 6] = [3000, 3050, 3100, 3150, 3200, 2950];
    if let Some(pref) = preferred_us {
        candidates[0] = pref;
        candidates[1] = 3000;
    }

    let mut hit_us: Option<u64> = None;
    for &t_us in &candidates {
        let lbl = format!("SM48_{}us", t_us);
        let res = run_power_cycle_step_us(out, gpu, pch, &bars, 300, t_us, 60, &lbl);
        if res == PowerCycleOutcome::NoReturn {
            boot::stall(Duration::from_millis(300));
            let _ = run_power_cycle_step_us(out, gpu, pch, &bars, 300, 100_000, 0, "SM48_RECOVER");
            continue;
        }
        if res == PowerCycleOutcome::GlitchHit {
            let mut dsov_zero = false;
            if let Ok(mut rb) = unsafe {
                boot::open_protocol::<PciRootBridgeIo>(
                    OpenProtocolParams {
                        handle: gpu.rb_handle,
                        agent: boot::image_handle(),
                        controller: None,
                    },
                    OpenProtocolAttributes::GetProtocol,
                )
            } {
                if let Some(orig_cmd) = enable_mse_temp(out, &mut rb, gpu) {
                    dsov_zero = rd32(&mut rb, gpu.bar0, 0x0082_0084) == 0;
                    restore_mse_temp(out, &mut rb, gpu, orig_cmd);
                }
            }
            if dsov_zero {
                hit_us = Some(t_us);
                break;
            }
        }
        boot::stall(Duration::from_millis(120));
    }

    let Some(t_hit) = hit_us else {
        let _ = writeln!(out, "  SM48_PROOF: could not latch DSOV=0 on candidate list.");
        println!("  [SM48] Could not latch DSOV=0 on candidate list.");
        let _ = save_dump_to_usb(out, false);
        return;
    };

    let _ = writeln!(out, "  SM48_PROOF: LATCHED DSOV=0 at {}us!", t_hit);
    let _ = probe_volatile_sm48_now(out, gpu, "SM48");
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

                    // Log Intel PEG bridges covering bus >= 1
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

                    // NVIDIA Display Controller (class 0x03)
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

    // Section A: PCI Config Space (standard + extended)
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
        let _ = writeln!(
            out,
            "ABORT MMIO: BAR0=0x{:08x} unassigned",
            gpu.bar0
        );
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

    // Section B: Core / Boot / Falcon / WPR / PDI
    let _ = writeln!(out, "\n--- SECTION B: Core / Boot / Falcon / WPR / PDI ---");
    for &(name, off) in &[
        ("PMC_BOOT_0", 0x0000_0000u64),
        ("PMC_ENABLE", 0x0000_0200),
        ("PMC_DEVICE_ENABLE0", 0x0000_0600),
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
        ("SEC2_ENGINE", 0x0084_03C0),
        ("SEC2_HWCFG2", 0x0084_00F4),
        ("SEC2_RISCV_BCR", 0x0084_1668),
        ("SEC2_RISCV_CPUCTL", 0x0084_1388),
        ("FUSE_VER_DECODE", 0x0082_41C0),
        ("PDI_LO", 0x0082_0344),
        ("PDI_HI", 0x0082_0348),
    ] {
        log_named(out, &mut rb, bar0, name, off);
    }

    // Section C: NV_FUSE core, timings & FULL 0x820000..0x8200fc PLM scan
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

    // Section D: Resense & Security Block (0x821000..0x821120)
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

    // Section E: Complete Floorsweep Matrix (GPC0..6 + Media NVDEC/NVJPG + L2)
    let _ = writeln!(out, "\n--- SECTION E: Complete Floorsweep Matrix (GPC / TPC / Media / L2) ---");
    let _ = log_named(out, &mut rb, bar0, "OPT_GPC_DISABLE", 0x0082_0350);
    let _ = log_named(out, &mut rb, bar0, "OPT_GPC_DEFECTIVE", 0x0082_05C4);
    let _ = log_named(out, &mut rb, bar0, "OPT_GPC_DISABLE_CP", 0x0082_022C);
    let _ = log_named(out, &mut rb, bar0, "STAT_GPC", 0x0082_0C1C);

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
        let def = rd32(&mut rb, bar0, TPC_DEF_OFFS[g as usize]);
        let cp = rd32(&mut rb, bar0, TPC_CP_OFFS[g as usize]);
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

    // Section F: Samsung 8N On-Die Security Monitors (SCPM & POD inside NV_FUSE!)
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

    // Section G: FEAT & APP08 Cluster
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

    // Section H: BSI / PGC6 / XVE / PWM_VID / PMGR I2C2 / PTRIM_GPC AVFS / PTOP / PPRIV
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

fn dump_acpi_gnvs(out: &mut String, gpu_subsys: u32) -> Option<PchGpioInfo> {
    let _ = writeln!(out, "\n--- SECTION I: ACPI RSDP / DSDT Dynamic GNVS (AORUS P1PE/P1RE) ---");

    let rsdp_ptr = system::with_config_table(|entries| {
        entries
            .iter()
            .find(|e| e.guid == ACPI2_GUID)
            .map(|e| e.address as u64)
    });

    let Some(rsdp_addr) = rsdp_ptr else {
        let _ = writeln!(out, "  ACPI2_GUID RSDP not found in EFI config table.");
        return None;
    };
    let _ = writeln!(out, "  ACPI 2.0 RSDP @ 0x{:016x}", rsdp_addr);

    if !is_acpi_reclaim_or_nvs(rsdp_addr, 36) {
        let _ = writeln!(out, "  SKIP: RSDP address not in validated ACPI memory map region.");
        return None;
    }

    let rsdp = unsafe { core::slice::from_raw_parts(rsdp_addr as *const u8, 36) };
    if &rsdp[0..8] != b"RSD PTR " {
        let _ = writeln!(out, "  SKIP: invalid RSDP signature.");
        return None;
    }
    let xsdt_addr = u64::from_le_bytes(rsdp[24..32].try_into().unwrap());
    let _ = writeln!(out, "  XSDT @ 0x{:016x}", xsdt_addr);
    if xsdt_addr == 0 || !is_acpi_reclaim_or_nvs(xsdt_addr, 36) {
        let _ = writeln!(out, "  SKIP: XSDT address out of validated ACPI region.");
        return None;
    }

    let xsdt_hdr = unsafe { core::slice::from_raw_parts(xsdt_addr as *const u8, 36) };
    if &xsdt_hdr[0..4] != b"XSDT" {
        let _ = writeln!(out, "  SKIP: bad XSDT signature.");
        return None;
    }
    let xsdt_len = u32::from_le_bytes(xsdt_hdr[4..8].try_into().unwrap()) as usize;
    if xsdt_len < 36 || xsdt_len > 65536 || !is_acpi_reclaim_or_nvs(xsdt_addr, xsdt_len as u64) {
        let _ = writeln!(out, "  SKIP: unusual XSDT length {}.", xsdt_len);
        return None;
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
        return None;
    }

    let facp = unsafe { core::slice::from_raw_parts(facp_addr as *const u8, 148) };
    let dsdt32 = u32::from_le_bytes(facp[40..44].try_into().unwrap()) as u64;
    let dsdt64 = u64::from_le_bytes(facp[140..148].try_into().unwrap());
    let dsdt_addr = if dsdt64 != 0 { dsdt64 } else { dsdt32 };
    let _ = writeln!(out, "  DSDT @ 0x{:016x}", dsdt_addr);

    if dsdt_addr == 0 || !is_acpi_reclaim_or_nvs(dsdt_addr, 36) {
        let _ = writeln!(out, "  SKIP: DSDT address out of validated ACPI region.");
        return None;
    }

    let dsdt_hdr = unsafe { core::slice::from_raw_parts(dsdt_addr as *const u8, 36) };
    let dsdt_len = u32::from_le_bytes(dsdt_hdr[4..8].try_into().unwrap()) as usize;
    if &dsdt_hdr[0..4] != b"DSDT"
        || dsdt_len < 64
        || dsdt_len > 2 * 1024 * 1024
        || !is_acpi_reclaim_or_nvs(dsdt_addr, dsdt_len as u64)
    {
        let _ = writeln!(out, "  SKIP: invalid DSDT header/length ({}).", dsdt_len);
        return None;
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
        return None;
    }

    let _ = writeln!(out, "  GNVS dynamic base = 0x{:08x}", gnvs_base);
    if !is_acpi_nvs_range(gnvs_base, 0x0B00) {
        let _ = writeln!(
            out,
            "  SKIP: GNVS 0x{:08x} is NOT EfiACPIMemoryNVS in UEFI memory map.",
            gnvs_base
        );
        return None;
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

    // Section K: Read-only Intel Alder Lake-P PCH GPIO lock/state check (via DSDT PNVB -> PNVA.SBRG)
    let _ = writeln!(out, "\n--- SECTION K: PCH GPIO P1PE/P1RE Lock & Live State (READ-ONLY) ---");
    let pnvb_needle = [0x08u8, b'P', b'N', b'V', b'B', 0x0C];
    let mut pnvb = 0u64;
    if let Some(pos) = dsdt.windows(pnvb_needle.len()).position(|w| w == pnvb_needle) {
        if pos + 10 <= dsdt.len() {
            pnvb = u32::from_le_bytes(dsdt[pos + 6..pos + 10].try_into().unwrap()) as u64;
        }
    }
    if pnvb == 0 || !is_acpi_nvs_range(pnvb, 0x100) {
        let _ = writeln!(out, "  SKIP: PNVB=0x{:08x} not found or not EfiACPIMemoryNVS.", pnvb);
        return None;
    }
    let pnva = unsafe { core::slice::from_raw_parts(pnvb as *const u8, 0x100) };
    let sbrg = u32::from_le_bytes(pnva[0x9C..0xA0].try_into().unwrap()) as u64;
    let _ = writeln!(out, "  PNVB=0x{:08x} -> PNVA.SBRG(+0x9c)=0x{:08x}", pnvb, sbrg);
    if sbrg != 0xFD00_0000 {
        let _ = writeln!(out, "  SKIP: unexpected SBRG != 0xFD000000 (refusing PCH MMIO read).");
        return None;
    }

    let pch_rd = |off: u64| -> u32 {
        unsafe { core::ptr::read_volatile((sbrg + off) as *const u32) }
    };
    let pad_own = pch_rd(0x006D_0030);
    let pad_lock = pch_rd(0x006D_0090);
    let pad_lock_tx = pch_rd(0x006D_0094);
    let hostsw = pch_rd(0x006D_00B8);
    let p1pe_dw0 = pch_rd(0x006D_0900);
    let p1pe_dw1 = pch_rd(0x006D_0904);
    let pad1_dw0 = pch_rd(0x006D_0910);
    let p1re_dw0 = pch_rd(0x006D_0920);
    let p1re_dw1 = pch_rd(0x006D_0924);

    let _ = writeln!(out, "  GPCL[8] PAD_OWN        0x{:08x} = 0x{:08x} (pad0_own={} pad2_own={})", sbrg + 0x6D_0030, pad_own, pad_own & 3, (pad_own >> 8) & 3);
    let _ = writeln!(out, "  GPCL[8] PADCFG_LOCK    0x{:08x} = 0x{:08x} (pad0_lk={} pad2_lk={})", sbrg + 0x6D_0090, pad_lock, pad_lock & 1, (pad_lock >> 2) & 1);
    let _ = writeln!(out, "  GPCL[8] PADCFG_LOCK_TX 0x{:08x} = 0x{:08x} (pad0_txlk={} pad2_txlk={})", sbrg + 0x6D_0094, pad_lock_tx, pad_lock_tx & 1, (pad_lock_tx >> 2) & 1);
    let _ = writeln!(out, "  GPCL[8] HOSTSW_OWN     0x{:08x} = 0x{:08x} (pad0={} pad2={})", sbrg + 0x6D_00B8, hostsw, hostsw & 1, (hostsw >> 2) & 1);
    let _ = writeln!(
        out,
        "  P1PE (PWRG)  DW0       0x{:08x} = 0x{:08x} (TX={} RX={} TXDIS={} RXDIS={} PMODE={}) | DW1=0x{:08x}",
        sbrg + 0x6D_0900,
        p1pe_dw0,
        p1pe_dw0 & 1,
        (p1pe_dw0 >> 1) & 1,
        (p1pe_dw0 >> 8) & 1,
        (p1pe_dw0 >> 9) & 1,
        (p1pe_dw0 >> 10) & 7,
        p1pe_dw1
    );
    let _ = writeln!(out, "  PAD1 (adj)   DW0       0x{:08x} = 0x{:08x}", sbrg + 0x6D_0910, pad1_dw0);
    let _ = writeln!(
        out,
        "  P1RE (RSTG)  DW0       0x{:08x} = 0x{:08x} (TX={} RX={} TXDIS={} RXDIS={} PMODE={}) | DW1=0x{:08x}",
        sbrg + 0x6D_0920,
        p1re_dw0,
        p1re_dw0 & 1,
        (p1re_dw0 >> 1) & 1,
        (p1re_dw0 >> 8) & 1,
        (p1re_dw0 >> 9) & 1,
        (p1re_dw0 >> 10) & 7,
        p1re_dw1
    );
    let board_verified = is_supported_aorus_pch_board(gpu_subsys, sbrg, p1pe, p1pp, p1re, p1rp);
    let _ = writeln!(
        out,
        "  BOARD_GUARD: gpu_subsys=0x{:08x} sbrg=0x{:08x} p1pe=0x{:08x}(pol={}) p1re=0x{:08x}(pol={}) -> board_verified={}",
        gpu_subsys, sbrg, p1pe, p1pp, p1re, p1rp, board_verified
    );
    println!(
        "  PCH GPIO: P1PE(TX={},txlk={}) P1RE(TX={},txlk={}) board_verified={}",
        p1pe_dw0 & 1,
        pad_lock_tx & 1,
        p1re_dw0 & 1,
        (pad_lock_tx >> 2) & 1,
        board_verified
    );
    Some(PchGpioInfo {
        sbrg,
        p1pe_unlocked: (pad_lock_tx & 1) == 0 && (pad_own & 3) == 0,
        p1re_unlocked: ((pad_lock_tx >> 2) & 1) == 0 && ((pad_own >> 8) & 3) == 0,
        board_verified,
        p1pe_dw0,
        p1re_dw0,
    })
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
/// Captures a strictly read-only BAR0 snapshot of NV_FUSE (`0x820000..0x825BFC`, hard-capped
/// below `0x825C00` so `KFUSE_KEYS` is never read) and PGC6 (`0x118000..0x1183FC`).
fn capture_fuse_pgc6_windows_ro(rb: &mut PciRootBridgeIo, bar0: u64) -> (Vec<(u32, u32)>, Vec<(u32, u32)>) {
    let mut fuse_win = Vec::with_capacity(((FUSE_DIFF_END_EXCL - FUSE_DIFF_START) / 4) as usize);
    let mut off = FUSE_DIFF_START;
    while off < FUSE_DIFF_END_EXCL {
        if is_safe_fuse_diff_offset(off) {
            fuse_win.push((off, rd32(rb, bar0, off as u64)));
        }
        off += 4;
    }
    let mut pgc6_win = Vec::with_capacity(((PGC6_DIFF_END_EXCL - PGC6_DIFF_START) / 4) as usize);
    let mut poff = PGC6_DIFF_START;
    while poff < PGC6_DIFF_END_EXCL {
        pgc6_win.push((poff, rd32(rb, bar0, poff as u64)));
        poff += 4;
    }
    (fuse_win, pgc6_win)
}

fn log_window_snapshot(out: &mut String, prefix: &str, tag: &str, snap: &[(u32, u32)]) {
    let (mut readable, mut nonzero, mut zero, mut bad5040, mut bad_other) = (0u32, 0u32, 0u32, 0u32, 0u32);
    for &(off, val) in snap {
        if val == 0xBADF_5040 {
            bad5040 += 1;
        } else if is_badf_poison(val) {
            bad_other += 1;
        } else {
            readable += 1;
            if val == 0 {
                zero += 1;
            } else {
                nonzero += 1;
                let _ = writeln!(out, "  {}_WIN[{}] 0x{:08x} = 0x{:08x}", prefix, tag, off, val);
            }
        }
    }
    let _ = writeln!(
        out,
        "  {}_SUMMARY[{}]: total={} readable={} (nonzero={} zero={}) badf5040={} badf_other={}",
        prefix, tag, snap.len(), readable, nonzero, zero, bad5040, bad_other
    );
}

/// Strictly read-only (`0` GPU/PCH writes) NV_FUSE (`0x820000..0x825BFC`) + PGC6 (`0x118000..0x1183FC`)
/// baseline dump. Safe on ALL boards (laptop or desktop, including BOARD_GUARD read-only mode).
fn dump_fuse_pgc6_window_readonly(out: &mut String, gpu: &GpuFound, tag: &str) {
    let _ = writeln!(
        out,
        "\n--- SECTION L: READ-ONLY NV_FUSE (0x820000..0x825BFC, KFUSE SKIPPED) + PGC6 (0x118000..0x1183FC) [{}] ---",
        tag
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
    let b = gpu.bar0;
    let dsov = rd32(&mut rb, b, 0x0082_0084);
    let priv_sec = rd32(&mut rb, b, 0x0082_0434);
    let rdis = rd32(&mut rb, b, 0x0082_1058);
    let sec_mon = rd32(&mut rb, b, 0x0082_5800);
    let aon_39c = rd32(&mut rb, b, 0x0011_839C);
    let _ = writeln!(
        out,
        "  WIN_META[{}]: DSOV=0x{:08x} PRIV_SEC_EN=0x{:08x} RESENSE_DIS=0x{:08x} SEC_MON=0x{:08x} AON_39C=0x{:08x}",
        tag, dsov, priv_sec, rdis, sec_mon, aon_39c
    );
    let (fuse_win, pgc6_win) = capture_fuse_pgc6_windows_ro(&mut rb, b);
    restore_mse_temp(out, &mut rb, gpu, orig_cmd);
    log_window_snapshot(out, "FUSE", tag, &fuse_win);
    log_window_snapshot(out, "PGC6", tag, &pgc6_win);
}

/// BOARD_GUARD-gated (AORUS 17 XE4 only) read-only `DSOV=0, PRIV_SEC_EN=0` vs `COLD_STOCK`
/// BAR0 window diff (`NV_FUSE 0x820000..0x825BFC` skipping `KFUSE_KEYS` + `PGC6 0x118000..0x1183FC`).
/// Performs zero fuse writes during glitch state and immediately restores `SAFE_STOCK` (`GFW=0x03ff`).
fn run_dsov0_readonly_window_diff(out: &mut String, gpu: &GpuFound, pch: &PchGpioInfo) {
    let _ = writeln!(
        out,
        "\n=========================================================================="
    );
    let _ = writeln!(
        out,
        "--- SECTION Q: READ-ONLY DSOV=0 VS COLD_STOCK NV_FUSE (0x820000..0x825BFC) + PGC6 (0x118000..0x1183FC) DIFF ---"
    );
    let _ = writeln!(
        out,
        "=========================================================================="
    );
    if !pch.board_verified || !pch.p1pe_unlocked || !pch.p1re_unlocked {
        let _ = writeln!(out, "  ABORT: BOARD_GUARD active (AORUS 17 XE4 required).");
        return;
    }
    let tsc_khz = calibrate_tsc_khz();
    println!("  [Q] Capturing COLD_STOCK NV_FUSE (0x820000..0x825BFC) + PGC6 (0x118000..0x1183FC)...");
    let (bars, cold_boot0, cold_fuse, cold_pgc6) = {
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
                let _ = writeln!(out, "  ABORT: cannot open PciRootBridgeIo.");
                return;
            }
        };
        let b_cap = capture_gpu_bars(&mut rb, gpu);
        let Some(orig_cmd) = enable_mse_temp(out, &mut rb, gpu) else {
            return;
        };
        let cb0 = rd32(&mut rb, gpu.bar0, 0x0000_0000);
        let (cf, cp) = capture_fuse_pgc6_windows_ro(&mut rb, gpu.bar0);
        restore_mse_temp(out, &mut rb, gpu, orig_cmd);
        (b_cap, cb0, cf, cp)
    };
    log_window_snapshot(out, "FUSE", "COLD_STOCK", &cold_fuse);
    log_window_snapshot(out, "PGC6", "COLD_STOCK", &cold_pgc6);

    println!("  [Q] Acquiring single DSOV=0 shot (zero fuse writes)...");
    let mut hint_t_10: u64 = 31_240;
    if let Some(hit_lbl) = acquire_dsov0_shot(out, gpu, pch, &bars, tsc_khz, "QDIFF", 14, &mut hint_t_10) {
        let _ = writeln!(out, "  [QDIFF] Acquired DSOV=0 shot: {}", hit_lbl);
        let (gl_fuse, gl_pgc6) = if let Ok(mut rb) = unsafe {
            boot::open_protocol::<PciRootBridgeIo>(
                OpenProtocolParams {
                    handle: gpu.rb_handle,
                    agent: boot::image_handle(),
                    controller: None,
                },
                OpenProtocolAttributes::GetProtocol,
            )
        } {
            if let Some(orig_cmd) = enable_mse_temp(out, &mut rb, gpu) {
                let b = gpu.bar0;
                let dsov = rd32(&mut rb, b, 0x0082_0084);
                let priv_sec = rd32(&mut rb, b, 0x0082_0434);
                let rdis = rd32(&mut rb, b, 0x0082_1058);
                let sec_mon = rd32(&mut rb, b, 0x0082_5800);
                let aon_39c = rd32(&mut rb, b, 0x0011_839C);
                let _ = writeln!(
                    out,
                    "  WIN_META[DSOV0]: DSOV=0x{:08x} PRIV_SEC_EN=0x{:08x} RESENSE_DIS=0x{:08x} SEC_MON=0x{:08x} AON_39C=0x{:08x}",
                    dsov, priv_sec, rdis, sec_mon, aon_39c
                );
                let res = capture_fuse_pgc6_windows_ro(&mut rb, b);
                restore_mse_temp(out, &mut rb, gpu, orig_cmd);
                res
            } else {
                (Vec::new(), Vec::new())
            }
        } else {
            (Vec::new(), Vec::new())
        };

        if !gl_fuse.is_empty() {
            let (mut unlocked_nz, mut unlocked_zero, mut changed) = (0u32, 0u32, 0u32);
            let mut uz_other: Vec<u32> = Vec::new();
            for (&(off, cv), &(_, gv)) in cold_fuse.iter().zip(gl_fuse.iter()) {
                if cv == gv {
                    continue;
                }
                let kind = if is_badf_poison(cv) && !is_badf_poison(gv) {
                    if gv == 0 {
                        unlocked_zero += 1;
                        "UNLOCKED_ZERO"
                    } else {
                        unlocked_nz += 1;
                        "UNLOCKED_NZ"
                    }
                } else {
                    changed += 1;
                    "CHANGED"
                };
                if kind != "UNLOCKED_ZERO" || is_hot_fuse_ctrl_offset(off) || cv != 0xBADF_5040 {
                    let _ = writeln!(
                        out,
                        "  DIFF_FUSE 0x{:08x}: cold=0x{:08x} -> dsov0=0x{:08x} [{}]",
                        off, cv, gv, kind
                    );
                } else {
                    uz_other.push(off);
                }
            }
            for chunk in uz_other.chunks(12) {
                let _ = write!(out, "  DIFF_FUSE_UZ_OTHER:");
                for &off in chunk {
                    let _ = write!(out, " 0x{:08x}", off);
                }
                let _ = writeln!(out);
            }
            let _ = writeln!(
                out,
                "  DIFF_FUSE_SUMMARY: unlocked_nz={} unlocked_zero={} (uz_other={}) changed={}",
                unlocked_nz, unlocked_zero, uz_other.len(), changed
            );
            log_window_snapshot(out, "FUSE", "DSOV0", &gl_fuse);
        }

        if !gl_pgc6.is_empty() {
            let (mut p_unlocked, mut p_changed) = (0u32, 0u32);
            for (&(off, cv), &(_, gv)) in cold_pgc6.iter().zip(gl_pgc6.iter()) {
                if cv == gv {
                    continue;
                }
                let kind = if is_badf_poison(cv) && !is_badf_poison(gv) {
                    p_unlocked += 1;
                    "UNLOCKED"
                } else {
                    p_changed += 1;
                    "CHANGED"
                };
                let _ = writeln!(
                    out,
                    "  DIFF_PGC6 0x{:08x}: cold=0x{:08x} -> dsov0=0x{:08x} [{}]",
                    off, cv, gv, kind
                );
            }
            let _ = writeln!(
                out,
                "  DIFF_PGC6_SUMMARY: unlocked={} changed={}",
                p_unlocked, p_changed
            );
            log_window_snapshot(out, "PGC6", "DSOV0", &gl_pgc6);
        }
    } else {
        let _ = writeln!(out, "  [QDIFF] Failed to acquire DSOV=0 shot within 14 attempts.");
    }

    // Always restore clean stock GPU (GFW=0x03ff) so Windows loads cleanly (Zero Code 43).
    let _ = save_dump_to_usb(out, false);
    println!("  [Q] Restoring clean stock GPU (SAFE_STOCK, GFW=0x03ff)...");
    let _ = run_power_cycle_step_precise(out, gpu, pch, &bars, 300, 1_000_000, 0, 0, "QDIFF_RECOVER");
    let (mut rec_gfw, mut rec_fb, mut rec_boot0) = (0u32, 0u32, 0u32);
    if let Ok(mut rb) = unsafe {
        boot::open_protocol::<PciRootBridgeIo>(
            OpenProtocolParams {
                handle: gpu.rb_handle,
                agent: boot::image_handle(),
                controller: None,
            },
            OpenProtocolAttributes::GetProtocol,
        )
    } {
        restore_gpu_pci_full(out, &mut rb, gpu, &bars, true);
        if let Some(orig_cmd) = enable_mse_temp(out, &mut rb, gpu) {
            let b = gpu.bar0;
            for _ in 0..80 {
                rec_boot0 = rd32(&mut rb, b, 0x0000_0000);
                rec_gfw = rd32(&mut rb, b, 0x0011_8234);
                rec_fb = rd32(&mut rb, b, 0x0011_83A4);
                if !is_badf(rec_gfw) && (rec_gfw & 0xFF) == 0xFF && rec_fb == 0x2000 {
                    break;
                }
                boot::stall(Duration::from_millis(25));
            }
            restore_mse_temp(out, &mut rb, gpu, orig_cmd);
        }
    }
    let rec_ok = rec_boot0 == cold_boot0 && (rec_gfw & 0xFF) == 0xFF;
    let _ = writeln!(
        out,
        "  [QDIFF_RECOVERY] SAFE_STOCK={} BOOT0=0x{:08x} GFW=0x{:04x} FB=0x{:08x}",
        rec_ok, rec_boot0, rec_gfw, rec_fb
    );
    match save_dump_to_usb(out, false) {
        Ok(n) => println!("  SAVED OK: \\ga104m_preos_dump.txt ({} bytes) | SAFE_STOCK={}", n, rec_ok),
        Err(e) => println!("  SAVE ERROR: {}", e),
    }
}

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

    // Mandatory restore of original FUSEADDR on every exit path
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

    // Print rows in compact 8-dword lines (exact, copy-pasteable)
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

    // Avoid AMI Aptio V Fat.efi SetInfo(rename) corruption: back up via clean read + write + flush!
    if rotate_backup && fs.try_exists(main_path).unwrap_or(false) {
        if let Ok(old_bytes) = fs.read(main_path) {
            if !old_bytes.is_empty() && old_bytes.len() <= 512 * 1024 {
                if let Err(e) = fs.write(prev_path, &old_bytes) {
                    println!("  BACKUP_WARN: failed to write _prev.txt: {:?}", e);
                }
            }
        }
    }

    fs.write(main_path, content.as_bytes())
        .map_err(|e| format!("write failed: {:?}", e))?;
    drop(fs);
    // Let USB flash controller FTL commit flushed FAT32 sectors before continuing
    boot::stall(Duration::from_millis(300));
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
        println!("  WARNING: No NVIDIA GPU found on PCI buses 0..16!");
        let _ = writeln!(report, "WARNING: No NVIDIA GPU found on PCI buses 0..16!");
    } else {
        println!("  Found {} NVIDIA GPU(s). Dumping cold pre-OS registers...", gpus.len());
        for gpu in &gpus {
            dump_gpu_readonly(&mut report, gpu);
        }
    }

    println!("[2/3] Inspecting ACPI DSDT / GNVS / PCH GPIO (AORUS P1PE/P1RE)...");
    let gpu_subsys = gpus.first().map(|g| g.subsys).unwrap_or(0);
    let pch_info = dump_acpi_gnvs(&mut report, gpu_subsys);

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
    println!("Options:");
    if !fuserows_done && !gpus.is_empty() {
        println!("  [F] Run guarded 2-pass CMD_READ 768 fuse rows (safe, restores FUSEADDR)");
    }
    if !gpus.is_empty() {
        println!("  [D] Read-only NV_FUSE (0x820000..0x825BFC, KFUSE skipped) + PGC6 (0x118000..0x1183FC) dump (ALL boards)");
    }
    if let Some(ref pch) = pch_info {
        if !pch.board_verified {
            println!("  [READ-ONLY GUARD] PCH GPIO writes disabled: board/GNVS does not match verified AORUS 17 XE4.");
        }
        if pch.board_verified && pch.p1re_unlocked && !gpus.is_empty() {
            println!("  [P] Step 1  Pure PERST# pulse (50ms on P1RE 0xFD6D0920; power UNTOUCHED)");
        }
        if pch.board_verified && pch.p1pe_unlocked && pch.p1re_unlocked && !gpus.is_empty() {
            println!("  [N] *** RECOMMENDED v2.3.4: CLEAN FWSEC-DEBUG SB19 + PRI-RING TELEM + 2/10ms SCPM=0 PROBE + ZERO-CODE-43 ***");
            println!("  [Q] Read-only DSOV=0 vs COLD_STOCK NV_FUSE + PGC6 window diff (zero fuse writes + SAFE_STOCK recovery)");
            println!("  [M] Legacy v1.3: Single-shot Full NV_FUSE Restore + NV_PROM IFR");
            println!("  [I] Legacy v1.2: 48/48 SM + SEC2 IFR (no full fuse diff/restore)");
            println!("  [J] Legacy v1.2: 48/48 SM + PRIV_SEC_EN=1 + SEC2 IFR");
            println!("  [K] Step 8  GFW Revival Lab (K1 0.5us gap scan + K2 PCIe SBR test)");
            println!("  [W] Legacy v1.1: raw 48/48 SM unlock (no IFR)");
            println!("  [V] Legacy v1.1: 48/48 SM + PRIV_SEC_EN=1 (no IFR)");
            println!("  [A] Step 6  Full 4-regime RDTSC Sniper + 48SM + FLR test (v1.0.0)");
            println!("  [H] Step 5  Legacy 1-us boot::stall sniper");
            println!("  [S] Step 4A Golden-Window full map (3400 -> 2800 us)");
            println!("  [U] Step 4B Fixed-list live 46->48 SM test");
            println!("  [G] Step 3A Pre-FWSEC (GFW=0x0001) read-only audit");
            println!("  [Z] Step 3B Decoupled-L23R zoom (5000 -> 0 us)");
            println!("  [C] Step 2A Control power cycle (100ms)");
            println!("  [E] Step 2B Early PERST# sweep (100/50 -> 0 ms)");
        }
    }
    println!("  [R] Reboot system (COLD reboot - resets GPU to stock 46 SM)");
    println!("  [Enter / Esc] Exit to UEFI Boot Manager (USE AFTER [N]/[M] TO BOOT WINDOWS!)");

    let key_n_lo = Char16::try_from('n').unwrap();
    let key_n_hi = Char16::try_from('N').unwrap();
    let key_m_lo = Char16::try_from('m').unwrap();
    let key_m_hi = Char16::try_from('M').unwrap();
    let key_i_lo = Char16::try_from('i').unwrap();
    let key_i_hi = Char16::try_from('I').unwrap();
    let key_j_lo = Char16::try_from('j').unwrap();
    let key_j_hi = Char16::try_from('J').unwrap();
    let key_k_lo = Char16::try_from('k').unwrap();
    let key_k_hi = Char16::try_from('K').unwrap();
    let key_w_lo = Char16::try_from('w').unwrap();
    let key_w_hi = Char16::try_from('W').unwrap();
    let key_v_lo = Char16::try_from('v').unwrap();
    let key_v_hi = Char16::try_from('V').unwrap();
    let key_f_lo = Char16::try_from('f').unwrap();
    let key_f_hi = Char16::try_from('F').unwrap();
    let key_d_lo = Char16::try_from('d').unwrap();
    let key_d_hi = Char16::try_from('D').unwrap();
    let key_q_lo = Char16::try_from('q').unwrap();
    let key_q_hi = Char16::try_from('Q').unwrap();
    let key_p_lo = Char16::try_from('p').unwrap();
    let key_p_hi = Char16::try_from('P').unwrap();
    let key_a_lo = Char16::try_from('a').unwrap();
    let key_a_hi = Char16::try_from('A').unwrap();
    let key_h_lo = Char16::try_from('h').unwrap();
    let key_h_hi = Char16::try_from('H').unwrap();
    let key_s_lo = Char16::try_from('s').unwrap();
    let key_s_hi = Char16::try_from('S').unwrap();
    let key_u_lo = Char16::try_from('u').unwrap();
    let key_u_hi = Char16::try_from('U').unwrap();
    let key_g_lo = Char16::try_from('g').unwrap();
    let key_g_hi = Char16::try_from('G').unwrap();
    let key_z_lo = Char16::try_from('z').unwrap();
    let key_z_hi = Char16::try_from('Z').unwrap();
    let key_c_lo = Char16::try_from('c').unwrap();
    let key_c_hi = Char16::try_from('C').unwrap();
    let key_e_lo = Char16::try_from('e').unwrap();
    let key_e_hi = Char16::try_from('E').unwrap();
    let key_r_lo = Char16::try_from('r').unwrap();
    let key_r_hi = Char16::try_from('R').unwrap();
    let key_cr = Char16::try_from('\r').unwrap();
    let mut perst_done = false;
    let mut ctrl_passed = false;
    let mut sweep_done = false;
    let mut prefwsec_done = false;
    let mut zoom_done = false;
    let mut gw_best: Option<u64> = None;
    let mut sm48_handoff_ready = false;
    let mut reboot_warned = false;

    let pch_perst_ok = pch_info
        .as_ref()
        .map(|p| p.board_verified && p.p1re_unlocked)
        .unwrap_or(false);
    let pch_pwr_ok = pch_info
        .as_ref()
        .map(|p| p.board_verified && p.p1pe_unlocked && p.p1re_unlocked)
        .unwrap_or(false);

    loop {
        match wait_key() {
            Some(Key::Printable(c)) if (c == key_n_lo || c == key_n_hi) && pch_pwr_ok && !gpus.is_empty() => {
                if let Some(ref pch) = pch_info {
                    sm48_handoff_ready = run_step9_v20_full_hybrid_engine(&mut report, &gpus[0], pch);
                    reboot_warned = false;
                }
            }
            Some(Key::Printable(c)) if (c == key_m_lo || c == key_m_hi) && pch_pwr_ok && !gpus.is_empty() => {
                if let Some(ref pch) = pch_info {
                    sm48_handoff_ready = run_step7_unlock_sm48_handoff(&mut report, &gpus[0], pch, HandoffMode::FullFuseRestoreIfr);
                    reboot_warned = false;
                }
            }
            Some(Key::Printable(c)) if (c == key_i_lo || c == key_i_hi) && pch_pwr_ok && !gpus.is_empty() => {
                if let Some(ref pch) = pch_info {
                    sm48_handoff_ready = run_step7_unlock_sm48_handoff(&mut report, &gpus[0], pch, HandoffMode::UnlockThenIfr);
                    reboot_warned = false;
                }
            }
            Some(Key::Printable(c)) if (c == key_j_lo || c == key_j_hi) && pch_pwr_ok && !gpus.is_empty() => {
                if let Some(ref pch) = pch_info {
                    sm48_handoff_ready = run_step7_unlock_sm48_handoff(&mut report, &gpus[0], pch, HandoffMode::UnlockPrivSecIfr);
                    reboot_warned = false;
                }
            }
            Some(Key::Printable(c)) if (c == key_k_lo || c == key_k_hi) && pch_pwr_ok && !gpus.is_empty() => {
                if let Some(ref pch) = pch_info {
                    sm48_handoff_ready = run_step8_gfw_revival_lab(&mut report, &gpus[0], pch);
                    reboot_warned = false;
                }
            }
            Some(Key::Printable(c)) if (c == key_w_lo || c == key_w_hi) && pch_pwr_ok && !gpus.is_empty() => {
                if let Some(ref pch) = pch_info {
                    sm48_handoff_ready = run_step7_unlock_sm48_handoff(&mut report, &gpus[0], pch, HandoffMode::RawUnlock);
                    reboot_warned = false;
                }
            }
            Some(Key::Printable(c)) if (c == key_v_lo || c == key_v_hi) && pch_pwr_ok && !gpus.is_empty() => {
                if let Some(ref pch) = pch_info {
                    sm48_handoff_ready = run_step7_unlock_sm48_handoff(&mut report, &gpus[0], pch, HandoffMode::PrivSecThenRaw);
                    reboot_warned = false;
                }
            }
            Some(Key::Printable(c)) if (c == key_f_lo || c == key_f_hi) && !fuserows_done && !gpus.is_empty() => {
                println!("Running guarded 2-pass CMD_READ (0x000..0x2FF)...");
                dump_fuserows_guarded(&mut report, &gpus[0]);
                fuserows_done = true;
                match save_dump_to_usb(&report, false) {
                    Ok(n) => println!("UPDATED OK: \\ga104m_preos_dump.txt ({} bytes)", n),
                    Err(e) => println!("SAVE ERROR: {}", e),
                }
                println!("Done! Press [A] for Step 5, [R] to reboot, or [Enter/Esc] to exit.");
            }
            Some(Key::Printable(c)) if (c == key_d_lo || c == key_d_hi) && !gpus.is_empty() => {
                println!("Running strictly read-only NV_FUSE (0x820000..0x825BFC) + PGC6 (0x118000..0x1183FC) dump...");
                dump_fuse_pgc6_window_readonly(&mut report, &gpus[0], "COLD_RO");
                match save_dump_to_usb(&report, false) {
                    Ok(n) => println!("UPDATED OK: \\ga104m_preos_dump.txt ({} bytes)", n),
                    Err(e) => println!("SAVE ERROR: {}", e),
                }
                println!("Done! Press [R] to reboot, or [Enter/Esc] to exit.");
            }
            Some(Key::Printable(c)) if (c == key_q_lo || c == key_q_hi) && pch_pwr_ok && !gpus.is_empty() => {
                if let Some(ref pch) = pch_info {
                    run_dsov0_readonly_window_diff(&mut report, &gpus[0], pch);
                    println!("Done! GPU recovered to SAFE_STOCK. Press [Enter] to boot OS or [R] to reboot.");
                }
            }
            Some(Key::Printable(c)) if (c == key_p_lo || c == key_p_hi) && pch_perst_ok && !perst_done && !gpus.is_empty() => {
                if let Some(ref pch) = pch_info {
                    test_pure_perst_pulse(&mut report, &gpus[0], pch);
                    perst_done = true;
                    match save_dump_to_usb(&report, false) {
                        Ok(n) => println!("UPDATED OK: \\ga104m_preos_dump.txt ({} bytes)", n),
                        Err(e) => println!("SAVE ERROR: {}", e),
                    }
                    println!("Done! Press [A] for Step 5, [R] to reboot, or [Enter/Esc] to exit.");
                }
            }
            Some(Key::Printable(c)) if (c == key_a_lo || c == key_a_hi) && pch_pwr_ok && !gpus.is_empty() => {
                if let Some(ref pch) = pch_info {
                    run_step6_rdtsc_multi_off_sniper(&mut report, &gpus[0], pch);
                    println!("Step 6 RDTSC Sniper finished & saved to \\ga104m_preos_dump.txt! Press [R] to cold reboot.");
                }
            }
            Some(Key::Printable(c)) if (c == key_h_lo || c == key_h_hi) && pch_pwr_ok && !gpus.is_empty() => {
                if let Some(ref pch) = pch_info {
                    run_step5_adaptive_dsov_hunter(&mut report, &gpus[0], pch);
                    println!("Step 5 Hunter finished & saved to \\ga104m_preos_dump.txt! Press [R] to cold reboot.");
                }
            }
            Some(Key::Printable(c)) if (c == key_s_lo || c == key_s_hi) && pch_pwr_ok && !gpus.is_empty() => {
                if let Some(ref pch) = pch_info {
                    gw_best = run_step4_golden_window_scan(&mut report, &gpus[0], pch);
                    println!("Step 4A done! Press [U] for live 48SM test, or [R] to cold reboot.");
                }
            }
            Some(Key::Printable(c)) if (c == key_u_lo || c == key_u_hi) && pch_pwr_ok && !gpus.is_empty() => {
                if let Some(ref pch) = pch_info {
                    run_step4_volatile_sm48_proof(&mut report, &gpus[0], pch, gw_best);
                    println!("Step 4B finished & saved! Press [R] to cold reboot.");
                }
            }
            Some(Key::Printable(c)) if (c == key_g_lo || c == key_g_hi) && pch_pwr_ok && !prefwsec_done && !gpus.is_empty() => {
                if let Some(ref pch) = pch_info {
                    if run_prefwsec_plm_audit(&mut report, &gpus[0], pch) {
                        prefwsec_done = true;
                        ctrl_passed = true;
                    }
                    println!("Step 3A done! Press [A] for Step 4, or [R] to cold reboot.");
                }
            }
            Some(Key::Printable(c)) if (c == key_z_lo || c == key_z_hi) && pch_pwr_ok && !zoom_done && !gpus.is_empty() => {
                if let Some(ref pch) = pch_info {
                    run_step3_decoupled_us_zoom(&mut report, &gpus[0], pch);
                    zoom_done = true;
                    println!("Step 3B zoom finished & saved! Press [R] to cold reboot.");
                }
            }
            Some(Key::Printable(c)) if (c == key_c_lo || c == key_c_hi) && pch_pwr_ok && !gpus.is_empty() => {
                if let Some(ref pch) = pch_info {
                    let res = run_step2_control(&mut report, &gpus[0], pch);
                    if res == PowerCycleOutcome::Normal {
                        ctrl_passed = true;
                        println!("Step 2A Control PASSED! Press [A], or [R] to reboot.");
                    } else if res == PowerCycleOutcome::GlitchHit {
                        println!("!!! GLITCH HIT during Control! Saved to USB. Press [R] to reboot.");
                    } else {
                        println!("Step 2A Control did not return cleanly. Saved to USB. Press [R] to reboot.");
                    }
                }
            }
            Some(Key::Printable(c)) if (c == key_e_lo || c == key_e_hi) && pch_pwr_ok && !sweep_done && !gpus.is_empty() => {
                if let Some(ref pch) = pch_info {
                    run_step2_early_perst_sweep(&mut report, &gpus[0], pch, ctrl_passed);
                    sweep_done = true;
                    println!("Step 2B finished & saved to \\ga104m_preos_dump.txt! Press [R] to cold reboot.");
                }
            }
            Some(Key::Printable(c)) if c == key_r_lo || c == key_r_hi => {
                if sm48_handoff_ready && !reboot_warned {
                    reboot_warned = true;
                    println!("  WARNING: 48/48 SM is LIVE! [R] cold reboot resets back to 46 SM!");
                    println!("  Press [Enter] to boot Windows at 48 SM, or press [R] again to confirm reboot.");
                } else {
                    println!("Flushing USB cache (1s) before cold reboot...");
                    boot::stall(Duration::from_millis(1000));
                    runtime::reset(ResetType::COLD, Status::SUCCESS, None);
                }
            }
            Some(Key::Printable(c)) if c == key_cr => break,
            Some(Key::Special(ScanCode::ESCAPE)) => break,
            _ => {}
        }
    }

    Status::SUCCESS
}
