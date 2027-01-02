#![no_std]

#[cfg(test)]
extern crate std;

/// Hardware identity guard constants for GIGABYTE AORUS 17 XE4 (GA-RX7PXE4).
pub const AORUS_17_XE4_SUBSYS: u32 = 0x79AD_1458;
pub const AORUS_SBRG: u64 = 0xFD00_0000;
pub const AORUS_P1PE_GNVS: u32 = 0x0908_0000;
pub const AORUS_P1RE_GNVS: u32 = 0x0908_0002;

/// Non-contiguous GA10x TPC DEFECTIVE fuse offsets for GPC0..GPC6
/// (matches dump_gpu_readonly and nv-uefi-unlocker cmp_fuse_core.rs).
pub const TPC_DEF_OFFS: [u64; 7] = [
    0x0082_05C8,
    0x0082_0508,
    0x0082_050C,
    0x0082_0514,
    0x0082_0564,
    0x0082_05AC,
    0x0082_0B84,
];

/// Non-contiguous GA10x TPC DISABLE_CP fuse offsets for GPC0..GPC6
/// (matches dump_gpu_readonly and nv-uefi-unlocker cmp_fuse_core.rs).
pub const TPC_CP_OFFS: [u64; 7] = [
    0x0082_0230,
    0x0082_0504,
    0x0082_05F4,
    0x0082_05A0,
    0x0082_04C4,
    0x0082_04CC,
    0x0082_0B8C,
];

/// Complete GA10x NV_FUSE + FEAT + Security Monitor PLM set captured during COLD_BIOS
/// so unlock/relock never misses OPTB_F0_PLM (0x8200F0) or FEAT_OVR_PLM (0x823804).
pub const FUSE_ALL_PLMS: [u64; 14] = [
    0x0082_00D0,
    0x0082_00D4,
    0x0082_00D8,
    0x0082_00DC,
    0x0082_00E0,
    0x0082_00E4,
    0x0082_00E8,
    0x0082_00EC,
    0x0082_00F0,
    0x0082_00F4,
    0x0082_00F8,
    0x0082_00FC,
    0x0082_3804,
    0x0082_3B1C,
];

/// Strictly read-only NV_FUSE BAR0 diff window (`0x0082_0000..0x0082_5C00`, 5,888 dwords).
/// Hard-capped below `0x0082_5C00` so `KFUSE_KEYS` (`0x0082_5C0C`) and `0x0082_5C00..0x0082_5FFF`
/// are NEVER read.
pub const FUSE_DIFF_START: u32 = 0x0082_0000;
pub const FUSE_DIFF_END_EXCL: u32 = 0x0082_5C00;

/// Strictly read-only PGC6 / AON BAR0 diff window (`0x0011_8000..0x0011_8400`, 256 dwords).
/// Covers `PGC6_BSI`, `GFW_BOOT` (`0x118234`), `BSI_OVR` (`0x1182ac/b0`), and `GC6_AON` (`0x11839c`).
pub const PGC6_DIFF_START: u32 = 0x0011_8000;
pub const PGC6_DIFF_END_EXCL: u32 = 0x0011_8400;

/// Returns true iff `off` is a 4-byte aligned BAR0 offset inside the safe read-only NV_FUSE
/// diff window (`0x820000..0x825BFC`), explicitly excluding `KFUSE` (`0x825C00..0x825FFF`).
pub const fn is_safe_fuse_diff_offset(off: u32) -> bool {
    (off & 3) == 0 && off >= FUSE_DIFF_START && off < FUSE_DIFF_END_EXCL
}

/// Returns true for high-interest fuse-controller / sense / resense / FEAT-APP08 / SEC_MON
/// sub-ranges where even `0xbadf5040 -> 0x00000000` (`UNLOCKED_ZERO`) transitions should be
/// logged as full `DIFF_FUSE` lines:
/// `0x820000..=0x8200FC` (fuse ctrl + PLMs), `0x820B00..=0x820BFC` (`CMD_SENSE_CTRL`),
/// `0x821000..=0x8210FC` (`RESENSE_DIS`), `0x823800..=0x823BFC` (`FEAT`/`APP08` gates/PLMs),
/// and `0x825800..=0x825BFC` (`SEC_MON`/`SCPM`/`POD`, strictly below `KFUSE` `0x825C00`).
pub const fn is_hot_fuse_ctrl_offset(off: u32) -> bool {
    (off >= 0x0082_0000 && off <= 0x0082_00FC)
        || (off >= 0x0082_0B00 && off <= 0x0082_0BFC)
        || (off >= 0x0082_1000 && off <= 0x0082_10FC)
        || (off >= 0x0082_3800 && off <= 0x0082_3BFC)
        || (off >= 0x0082_5800 && off <= 0x0082_5BFC)
}

/// Returns true for NVIDIA PRI/BAR0 poison values (`0xbadfxxxx`).
pub const fn is_badf_poison(val: u32) -> bool {
    (val & 0xFFFF_0000) == 0xBADF_0000
}

/// Decodes GA10x `FWSEC` exit status in `PBUS_SW_SCRATCH[21] (0x1454) & 0xFFFF`
/// (from static GA10x `FWSEC-DEBUG` / `FWSEC-PROD` disassembly).
pub const fn decode_fwsec_scratch21(scr21: u32) -> &'static str {
    match scr21 & 0xFFFF {
        0x0000 => "OK(0x0000)",
        0x00B3 => "ERR_0x00B3(0x137090_BIT17_CLEAR)",
        0x00B7 => "ERR_0x00B7(PRE_HANDOFF_100CE0_1180F4_1FA800)",
        0x00B8 => "ERR_0x00B8(STAGE0_205C_CHECK)",
        0x00BA => "ERR_0x00BA(AON_0x11839C_NEITHER_01_NOR_FF)",
        0x00BB => "ERR_0x00BB(REG_0x1728_NONZERO)",
        0x0213 => "ERR_0x0213(PRIV_SEC_EN_0x820434_ZERO)",
        0x02E9 => "ERR_0x02E9(SEC_MON_0x825800_BIT0)",
        0x02EF => "ERR_0x02EF(SEC_MON_0x825800_BIT1_FUSE_SCPM)",
        0x02F0 => "ERR_0x02F0(SEC_MON_0x825800_BIT2)",
        _ => "UNKNOWN_SCR21",
    }
}

/// Strict board identity & PCH GPIO pad guard.
/// Refuses PCH GPIO power/reset writes on any laptop whose GPU SUBSYS, SBRG, or GNVS P1PE/P1RE
/// pad IDs/polarities do not match the verified AORUS 17 XE4 mapping.
pub fn is_supported_aorus_pch_board(
    gpu_subsys: u32,
    sbrg: u64,
    p1pe: u32,
    p1pp: u8,
    p1re: u32,
    p1rp: u8,
) -> bool {
    gpu_subsys == AORUS_17_XE4_SUBSYS
        && sbrg == AORUS_SBRG
        && p1pe == AORUS_P1PE_GNVS
        && p1re == AORUS_P1RE_GNVS
        && p1pp == 0
        && p1rp == 0
}

/// Returns true ONLY for GA10x GPC/TPC floorsweep registers that must stay unlocked (48/48 SM)
/// during cold NV_FUSE security restoration. Uses exact non-contiguous DEF/CP tables so
/// unrelated FBP/FBIO/Display/PCIe fuses (e.g. 0x8205CC, 0x8205D0, 0x820234) are never clobbered.
pub fn is_floorsweep_tpc_reg(off: u32) -> bool {
    if off == 0x0082_0350
        || (0x0082_0760..=0x0082_0778).contains(&off)
        || (0x0082_0838..=0x0082_0850).contains(&off)
        || (0x0082_0A40..=0x0082_0A58).contains(&off)
        || (0x0082_0C38..=0x0082_0C50).contains(&off)
    {
        return true;
    }
    let off64 = off as u64;
    TPC_DEF_OFFS.iter().any(|&x| x == off64) || TPC_CP_OFFS.iter().any(|&x| x == off64)
}

/// Computes Falcon V3 RSA-3K signature index from live NV_FUSE_OPT_FPF_GSP_UCODE{id}_VERSION
/// matching nova-core / open-gpu-kernel-modules (`fls(fuse_val)` -> popcount of lower bits in `sig_versions`).
pub fn decode_v3_sig_index(fuse_val: u32, sig_versions: u16, sig_count: u8) -> Option<usize> {
    let ver = if fuse_val == 0 {
        0u32
    } else {
        32u32 - fuse_val.leading_zeros()
    };
    if ver >= 16 {
        return None;
    }
    let bit = 1u32 << ver;
    if ((sig_versions as u32) & bit) == 0 {
        return None;
    }
    let idx = ((sig_versions as u32) & (bit - 1)).count_ones() as usize;
    if idx < (sig_count as usize) {
        Some(idx)
    } else {
        None
    }
}

/// Patches Falcon V3 DMEM mapper (`"DMAP"` = `0x5041_4D44`) `init_cmd` (`+0x2C` = word +11) and
/// writes the 24-byte `FWSECLIC_READ_VBIOS_DESC {1, 24, vbios_desc_off, 0, 0, 2}` into `cmd_in_buffer`.
/// Matches `NVIDIA/open-gpu-kernel-modules` (`kern_vbios_tu102.c`) and Linux Nouveau (`fwsec.c`).
pub fn patch_fwsec_dmem_dmap(
    dmem_words: &mut [u32],
    cmd_override: u32,
    patch_read_vbios_desc: bool,
    vbios_desc_off: u32,
) -> (bool, bool) {
    let mut dmap_patched = false;
    let mut vbios_desc_patched = false;
    if cmd_override == 0 && !patch_read_vbios_desc {
        return (false, false);
    }
    for w_idx in 0..dmem_words.len().saturating_sub(14) {
        if dmem_words[w_idx] == 0x5041_4D44 {
            if cmd_override != 0 {
                dmem_words[w_idx + 11] = cmd_override;
                dmap_patched = true;
            }
            if patch_read_vbios_desc {
                let cin_off = dmem_words[w_idx + 2] as usize;
                let cin_sz = dmem_words[w_idx + 3] as usize;
                if (cin_off & 3) == 0 && cin_sz >= 24 && (cin_off + 24) <= dmem_words.len() * 4 {
                    let cw = cin_off / 4;
                    dmem_words[cw] = 1;                  // version = 1
                    dmem_words[cw + 1] = 24;             // size = 24 (0x18)
                    dmem_words[cw + 2] = vbios_desc_off; // gfwImageOffset lo
                    dmem_words[cw + 3] = 0;              // gfwImageOffset hi = 0
                    dmem_words[cw + 4] = 0;              // gfwImageSize = 0
                    dmem_words[cw + 5] = 2;              // flags = 2 (NV_PROM BAR0+0x300000)
                    vbios_desc_patched = true;
                }
            }
            break;
        }
    }
    (dmap_patched, vbios_desc_patched)
}

/// Deterministic timing bracket/servo for `acquire_dsov0_shot` (units = 0.1 us).
/// Fixes v2.3.1 hot-drift slowdown (3155..3200 us) by starting with hi = 32_200 and
/// expanding +15.0 us immediately after 2 consecutive NO_RETURN shots before seeing alive.
#[derive(Clone, Copy, Debug)]
pub struct GlitchServo {
    pub hint_t_10: u64,
    pub lo: u64,
    pub hi: u64,
    pub seen_no_return: bool,
    pub seen_alive: bool,
    pub consec_nr: u32,
    pub in_servo: bool,
    pub t_servo: u64,
}

impl GlitchServo {
    pub fn new(hint_t_10: u64) -> Self {
        Self {
            hint_t_10,
            lo: 31_000,
            hi: 32_200,
            seen_no_return: false,
            seen_alive: false,
            consec_nr: 0,
            in_servo: false,
            t_servo: hint_t_10,
        }
    }

    pub fn next_delay(&mut self, shot: u32) -> u64 {
        if shot == 1 {
            self.hint_t_10
        } else if shot == 2 && self.seen_no_return && !self.seen_alive {
            core::cmp::min(32_200, self.hint_t_10 + 40)
        } else if shot == 2 && self.seen_alive && !self.seen_no_return {
            core::cmp::max(30_800, self.hint_t_10.saturating_sub(40))
        } else if !self.in_servo && !self.seen_alive && self.consec_nr >= 2 {
            // Hot-drift galloping escape (+30 us, then +60 us, +120 us...) to clear NR band rapidly
            let step = 300u64 << (self.consec_nr - 2).min(2);
            core::cmp::min(36_000, self.lo + step)
        } else if !self.in_servo
            && !(self.seen_no_return && self.seen_alive && self.hi.saturating_sub(self.lo) <= 25)
            && shot <= 7
        {
            (self.lo + self.hi) / 2
        } else {
            if !self.in_servo {
                self.in_servo = true;
                self.t_servo = if self.seen_no_return && self.seen_alive {
                    core::cmp::min(self.hi, self.lo + 15)
                } else {
                    self.hint_t_10
                };
            }
            self.t_servo
        }
    }

    pub fn record_no_return(&mut self, t_10: u64) {
        self.seen_no_return = true;
        self.consec_nr += 1;
        if !self.in_servo {
            if t_10 > self.lo {
                self.lo = t_10;
            }
            if !self.seen_alive && self.hi.saturating_sub(self.lo) <= 100 {
                self.hi = core::cmp::min(36_000, self.hi + 1_000);
            }
        } else {
            self.t_servo = core::cmp::min(36_000, self.t_servo + 25);
        }
    }

    pub fn record_alive_miss(&mut self, t_10: u64, crc: u32, gfw: u32) {
        self.seen_alive = true;
        self.consec_nr = 0;
        if !self.in_servo {
            if t_10 < self.hi {
                self.hi = t_10;
            }
            if !self.seen_no_return && self.hi.saturating_sub(self.lo) <= 100 {
                self.lo = core::cmp::max(25_000, self.lo.saturating_sub(1_000));
            }
        } else if crc != 0x4555 || gfw == 0 {
            self.t_servo = core::cmp::max(25_000, self.t_servo.saturating_sub(5));
        } else {
            self.t_servo = core::cmp::max(25_000, self.t_servo.saturating_sub(15));
        }
    }
}

/// Adaptive binary edge-finder for ultra-short `off_ms` (e.g. 2ms / 10ms) soft-brownout probes
/// (units = 0.1 us). Brackets `[500..3600 us]` initially and auto-expands down to `0 us` or up to
/// `5000 us` if the board's VRM/capacitor wakeup edge lies outside the initial window.
/// Over 12 shots on `[500..3600 us]`, achieves `~1.5 us` resolution (finer than a `3-6 us` glitch window).
#[derive(Clone, Copy, Debug)]
pub struct SoftBrownoutBracket {
    pub lo: u64,
    pub hi: u64,
    pub seen_nr: bool,
    pub seen_alive: bool,
}

impl SoftBrownoutBracket {
    pub fn new() -> Self {
        Self {
            lo: 5_000,  // 500.0 us
            hi: 40_000, // 4000.0 us
            seen_nr: false,
            seen_alive: false,
        }
    }

    pub fn next_delay(&self) -> u64 {
        (self.lo + self.hi) / 2
    }

    pub fn record_no_return(&mut self, t_10: u64) {
        self.seen_nr = true;
        if t_10 > self.lo {
            self.lo = t_10;
        }
        if !self.seen_alive && self.hi.saturating_sub(self.lo) <= 2_500 {
            self.hi = core::cmp::min(50_000, self.hi + 10_000);
        }
    }

    pub fn record_alive_miss(&mut self, t_10: u64) {
        self.seen_alive = true;
        if t_10 < self.hi {
            self.hi = t_10;
        }
        if !self.seen_nr && self.hi.saturating_sub(self.lo) <= 2_500 {
            self.lo = self.lo.saturating_sub(5_000);
        }
    }

    pub fn converged(&self) -> bool {
        self.seen_nr && self.seen_alive && self.hi.saturating_sub(self.lo) <= 15
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_board_guard_blocks_non_aorus_laptops() {
        assert!(is_supported_aorus_pch_board(
            AORUS_17_XE4_SUBSYS,
            AORUS_SBRG,
            AORUS_P1PE_GNVS,
            0,
            AORUS_P1RE_GNVS,
            0
        ));
        assert!(!is_supported_aorus_pch_board(
            0x3AC2_17AA,
            AORUS_SBRG,
            AORUS_P1PE_GNVS,
            0,
            AORUS_P1RE_GNVS,
            0
        ));
        assert!(!is_supported_aorus_pch_board(
            AORUS_17_XE4_SUBSYS,
            AORUS_SBRG,
            0x0908_0004,
            0,
            AORUS_P1RE_GNVS,
            0
        ));
        assert!(!is_supported_aorus_pch_board(
            AORUS_17_XE4_SUBSYS,
            AORUS_SBRG,
            AORUS_P1PE_GNVS,
            1,
            AORUS_P1RE_GNVS,
            0
        ));
    }

    #[test]
    fn test_tpc_floorsweep_non_contiguous_ga104() {
        for &off in &TPC_DEF_OFFS {
            assert!(is_floorsweep_tpc_reg(off as u32), "missing DEF 0x{:x}", off);
        }
        for &off in &TPC_CP_OFFS {
            assert!(is_floorsweep_tpc_reg(off as u32), "missing CP 0x{:x}", off);
        }
        for bad in [0x0082_05CC, 0x0082_05D0, 0x0082_05D4, 0x0082_0234, 0x0082_0238] {
            assert!(!is_floorsweep_tpc_reg(bad), "collateral reg 0x{:x} falsely matched", bad);
        }
    }

    #[test]
    fn test_v3_sig_index_and_dmap_sb19_patch() {
        assert_eq!(decode_v3_sig_index(0x3, 0x7, 3), Some(2));
        assert_eq!(decode_v3_sig_index(0x1, 0x7, 3), Some(1));
        assert_eq!(decode_v3_sig_index(0x0, 0x7, 3), Some(0));
        assert_eq!(decode_v3_sig_index(0xFFFF_FFFF, 0x7, 3), None);

        let mut dmem = std::vec![0u32; 0x800 / 4];
        let dw = 0x560 / 4;
        dmem[dw] = 0x5041_4D44;
        dmem[dw + 2] = 0x0000_07C0;
        dmem[dw + 3] = 0x0000_0040;
        let (dp, vp) = patch_fwsec_dmem_dmap(&mut dmem, 0x19, true, 0);
        assert!(dp && vp);
        assert_eq!(dmem[dw + 11], 0x19);
        let cw = 0x7C0 / 4;
        assert_eq!(&dmem[cw..cw + 6], &[1, 24, 0, 0, 0, 2]);
    }

    fn simulate_servo(edge: u64, width: u64) -> Option<(u32, u32)> {
        let mut s = GlitchServo::new(31_240);
        let mut nr = 0u32;
        for shot in 1..=14 {
            let t = s.next_delay(shot);
            if t < edge {
                nr += 1;
                s.record_no_return(t);
            } else if t <= edge + width {
                return Some((shot, nr));
            } else {
                s.record_alive_miss(t, 0x4555, 0x03ff);
            }
        }
        None
    }

    #[test]
    fn test_glitch_servo_nominal_hot_and_cold_drift() {
        let (shots, nr) = simulate_servo(31_220, 80).expect("nominal hit");
        assert_eq!(shots, 1);
        assert_eq!(nr, 0);

        let (shots_hot, nr_hot) = simulate_servo(31_800, 50).expect("hot drift hit");
        assert!(shots_hot <= 7, "hot drift too slow: {} shots", shots_hot);
        assert!(nr_hot <= 4, "hot drift too many NR: {}", nr_hot);

        let (shots_cold, _) = simulate_servo(30_750, 50).expect("cold drift hit");
        assert!(shots_cold <= 10, "cold drift too slow: {} shots", shots_cold);

        let (shots_nar, _) = simulate_servo(31_250, 30).expect("narrow hit");
        assert!(shots_nar <= 8, "narrow too slow: {} shots", shots_nar);
    }

    #[test]
    fn test_glitch_servo_moving_thermal_ramp_and_cooldown() {
        // Real v2.3.0 AORUS thermal ramp: edge drifts +1.5 us (+15) every shot while shooting
        let mut s = GlitchServo::new(31_240);
        let mut hit = None;
        for shot in 1..=14 {
            let edge = 31_400 + (shot as u64 - 1) * 15;
            let t = s.next_delay(shot);
            if t < edge {
                s.record_no_return(t);
            } else if t <= edge + 50 {
                hit = Some(shot);
                break;
            } else {
                s.record_alive_miss(t, 0x4555, 0x03ff);
            }
        }
        assert!(hit.is_some(), "servo failed to catch +1.5 us/shot thermal ramp");

        // Cooldown drop: hint from hot stage (3180 us), GPU cooled back to 3123 us
        let mut s2 = GlitchServo::new(31_800);
        let mut hit2 = None;
        for shot in 1..=14 {
            let t = s2.next_delay(shot);
            if t < 31_220 {
                s2.record_no_return(t);
            } else if t <= 31_270 {
                hit2 = Some(shot);
                break;
            } else {
                s2.record_alive_miss(t, 0x4555, 0x03ff);
            }
        }
        assert!(hit2.is_some(), "servo failed to catch -55 us cooldown drop");
    }

    #[test]
    fn test_soft_brownout_bracket_resolution() {
        // Verify 12-shot bracket resolves narrow 4.0 us windows across low (350us), mid (2403us),
        // AORUS-30ms (3214us), and high (3800us) edges.
        for &(edge, width) in &[
            (3_500u64, 40u64),
            (24_030, 40),
            (32_140, 40),
            (38_000, 40),
        ] {
            let mut b = SoftBrownoutBracket::new();
            let mut hit = false;
            for _ in 1..=14 {
                let t = b.next_delay();
                if t < edge {
                    b.record_no_return(t);
                } else if t <= edge + width {
                    hit = true;
                    break;
                } else {
                    b.record_alive_miss(t);
                }
                if b.converged() {
                    break;
                }
            }
            assert!(
                hit || b.hi.saturating_sub(b.lo) <= 25,
                "bracket failed for edge={} (lo={} hi={})",
                edge, b.lo, b.hi
            );
        }
    }

    #[test]
    fn test_safe_fuse_diff_range_excludes_kfuse_keys() {
        assert_eq!(FUSE_DIFF_START, 0x0082_0000);
        assert_eq!(FUSE_DIFF_END_EXCL, 0x0082_5C00);
        assert!(is_safe_fuse_diff_offset(0x0082_0000));
        assert!(is_safe_fuse_diff_offset(0x0082_5800));
        assert!(is_safe_fuse_diff_offset(0x0082_5BFC));
        // KFUSE region (0x825C00..0x825FFF, including KFUSE_KEYS 0x825C0C) MUST be excluded
        assert!(!is_safe_fuse_diff_offset(0x0082_5C00));
        assert!(!is_safe_fuse_diff_offset(0x0082_5C0C));
        assert!(!is_safe_fuse_diff_offset(0x0082_5FFC));
        // Unaligned & out-of-range offsets rejected
        assert!(!is_safe_fuse_diff_offset(0x0082_0002));
        assert!(!is_safe_fuse_diff_offset(0x0081_FFFC));
        assert!(is_badf_poison(0xBADF_5040));
        assert!(is_badf_poison(0xBADF_510C));
        assert!(!is_badf_poison(0x0000_0000));
        assert!(!is_badf_poison(0xFFFF_FFFF));
        assert!(is_hot_fuse_ctrl_offset(0x0082_0060));
        assert!(is_hot_fuse_ctrl_offset(0x0082_0B7C));
        assert!(is_hot_fuse_ctrl_offset(0x0082_1058));
        assert!(is_hot_fuse_ctrl_offset(0x0082_3B24));
        assert!(is_hot_fuse_ctrl_offset(0x0082_5898));
        assert!(is_hot_fuse_ctrl_offset(0x0082_5BFC));
        assert!(!is_hot_fuse_ctrl_offset(0x0082_0760));
        assert!(!is_hot_fuse_ctrl_offset(0x0082_5C00));
        assert!(!is_hot_fuse_ctrl_offset(0x0082_5C0C));
    }

    #[test]
    fn test_decode_fwsec_scratch21_codes() {
        assert_eq!(decode_fwsec_scratch21(0x0000_0000), "OK(0x0000)");
        assert_eq!(
            decode_fwsec_scratch21(0x0000_00BA),
            "ERR_0x00BA(AON_0x11839C_NEITHER_01_NOR_FF)"
        );
        assert_eq!(
            decode_fwsec_scratch21(0x0000_02EF),
            "ERR_0x02EF(SEC_MON_0x825800_BIT1_FUSE_SCPM)"
        );
        assert_eq!(
            decode_fwsec_scratch21(0x0000_0213),
            "ERR_0x0213(PRIV_SEC_EN_0x820434_ZERO)"
        );
        assert_eq!(
            decode_fwsec_scratch21(0xABCD_02E9),
            "ERR_0x02E9(SEC_MON_0x825800_BIT0)"
        );
    }
}
