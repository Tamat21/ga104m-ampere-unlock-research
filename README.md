# GA104M (`RTX 3070 Ti Laptop`, `10de:24a0`) — Pure-Software Zero-Solder PCH Power-Glitch, Live Volatile `46 -> 48 SM` Unlock, SEC2 BROM / Direct GSP FWSEC & Pre-OS Fuse Research

[![Status](https://img.shields.io/badge/Status-BREAKTHROUGH%20IN%20PROGRESS%20(4%2F5%20Steps%20Proved)-brightgreen?style=for-the-badge)](reports/ga104m_pch_glitch_48sm_breakthrough_report.md)
[![Silicon](https://img.shields.io/badge/GA104M%20Silicon-46%20%E2%86%92%2048%20SM%20(6144%20CUDA)%20Live%20Volatile-blue?style=for-the-badge)](dumps/ga104m_24a0_preos_dump_v1.0.0_48sm_volatile_unlock.txt)
[![GSP FWSEC](https://img.shields.io/badge/GSP%20FWSEC-PL3%20HSMODE%20(0x3002)%20via%20PIO%20PASS-orange?style=for-the-badge)](dumps/ga104m_24a0_preos_dump_v2.2.0_gsp_fwsec_hsmode_pass.txt)
[![Safety](https://img.shields.io/badge/Zero%20Solder%20%7C%20Zero%20OTP%20%7C%20Zero%20Code%2043-SAFE__STOCK%20Verified-success?style=for-the-badge)](dumps/ga104m_24a0_preos_dump_v2.2.0_gsp_fwsec_hsmode_pass.txt)

> [!IMPORTANT]
> ### BREAKTHROUGH IN PROGRESS — 4 OF 5 MILESTONES PROVED ON REAL CONSUMER AMPERE SILICON (1 FINAL STEP TO FINISH!)
>
> We have **already broken the "impossible without hardware VFI/modchip" barrier on consumer Ampere (`GA104M`, RTX 3070 Ti Laptop `10de:24a0`)** using **100% volatile UEFI software**:
>
> - [x] **Step 1 — Zero-Solder Power-Glitch (`DSOV=0, PRIV_SEC_EN=0, CRC=0x4555`):** Proved & repeatable (shot-1 hits via PCH GPIO `P1PE`/`P1RE` + `cli`/`rdtsc` ~`3125–3142 us`).
> - [x] **Step 2 — Live Volatile `46 → 48 SM` (`6,144 CUDA`) Silicon Unlock:** Proved (`G0..G5 STAT = 0x30`, survives PCIe FLR, zero OTP burn, zero SPI flash).
> - [x] **Step 3 — Signed NVIDIA `SEC2` Stage-0 & `GSP` `FWSEC` PL3 (`HSMODE`) Execution with `48/48 SM` Intact:** Proved! `NVGI_0` passes `SEC2` BROM (`0x0003ff37`), AND in **`v2.2.0`** both `FWSEC-DEBUG (0x26E00)` & `FWSEC-PROD (0x35BAC)` passed GA104 RSA-3K BootROM via BAR0 PIO (`SCTL = 0x3002 HSMODE_TRUE`, `DMACTL = 0x80 SECURE_STAT`, `DBG = 0xda550000 PASS`, `SCR[05] = 0x00008000`, `BSI[0x80fc] = 0x00100000`) while keeping `48/48 SM` intact!
> - [x] **Step 4 — Safe Zero-Code-43 Windows Fallback (`SAFE_STOCK=true`):** Proved (`GFW=0x03ff, FB=8192 MiB, Gen4 x8, ReBAR 8 GiB`, zero Code 43).
> - [ ] **Step 5 (NEEDS FINISHING — `v2.3.3` HARDENED & 6/6 UNIT-TESTED, READY FOR `FWSEC-DEBUG` `SB19` + ULTRA-SHORT `2/10 ms` SOFT-BROWNOUT SILICON TEST!):** Complete `GFW_BOOT = 0x03ff` + `FB_SIZE_MIB = 0x2000 (8192 MiB)` handoff into Windows without resetting `G0_STAT = 0x30`. **REA + `open-gpu-kernel-modules` / Nouveau verified (`v2.3.0` -> `v2.3.3`):** `nvlddmkm.sys @ 0x140a54cf0` & `kern_vbios_tu102.c` run `FWSEC` with **`init_cmd = 0x19` (`SB`)** + mandatory 24-byte **`FWSECLIC_READ_VBIOS_DESC {1, 24, 0, 0, 0, 2 (NV_PROM)}`** at **`DMEM 0x7c0`** (verified byte-identical `DMAP` in both `FWSEC-DEBUG 0x26E00` and `FWSEC-PROD 0x35BAC`). **`v2.3.3`** folds in our latest code audit + new community RE (`@Unbistrackted` `#169` `FWSEC 0x3aeb..0x3d63` PRI-ring decode, `@DanielVfjjj` `#567` Clevo `AD107M` ultra-short POR curve): enforces `BOARD_GUARD` at keyboard dispatch + inner guards, adds `TELEM_PRI_RING` (`0x124054..0x126854` per-GPC ring TPC counts, `0x1182ac/b0` BSI OVR mirror, `PLM_D0/DC`, `SE_M3`), gates dirty `S1B` on `PLM_D0/DC`, logs exact `FUSE_MISMATCH` addresses for the 2/41 unwritable fuses, fixes Stage 3 from `v1.0.0`'s already-tested `100/200 ms` band to untested ultra-short **`2 ms / 10 ms`** (`SoftBrownoutBracket`, adaptive `500..4000 us`, `~1.5 us` resolution), and passes **6/6 host unit tests** (`src/lib.rs`, 0 warnings)!
>
> **Collaborators / Ampere RE experts welcome!** Join the active technical checklist in **[Issue #1](https://github.com/Tamat21/ga104m-ampere-unlock-research/issues/1)** or **[`nv-uefi-unlocker#169`](https://github.com/physicsdolphin/nv-uefi-unlocker/issues/169#issuecomment-8256021626)**!


Complete real-silicon research log, **first public pure-software zero-solder volatile `46 -> 48 SM` (`6,144 CUDA`) unlock on consumer Ampere (`GA104M`)**, full `2x2` `SEC2` RISC-V BootROM truth table, exact Stage-0 `NVGI_0` telemetry (`0x0011140b`), direct `GSP` Falcon `FWSEC` PL3 `HSMODE` execution (`SCTL=0x3002`), `nvlddmkm.sys` / `open-gpu-kernel-modules` `FWSEC-SB` (`cmd=0x19` + `READ_VBIOS_DESC`) binary RE, verified **Zero-Code-43 stock auto-recovery**, pre-OS `768`-row OTP dump, and freestanding Rust UEFI tool (`ga104m-preos-diag v2.3.3`) — by **`@Tamat21`** (following up on [`Tamat21/tu104-gpc0-software-unlock`](https://github.com/Tamat21/tu104-gpc0-software-unlock) / `nv-uefi-unlocker#415` & `#169`).

> **Current Status (Honest Engineering Summary):**
> - **PROVED ON REAL SILICON (`v0.6.0` -> `v2.1.0`):** Pure-software Intel PCH GPIO (`P1PE`/`P1RE` + `cli`/`rdtsc` ~`3123.5–3125.6 us`) reliably glitches `GA104M` into **`DSOV=0, PRIV_SEC_EN=0, CRC=0x4555`** (shot-1 hits!) and unlocks **`48/48 SM` (`24/24 TPC`, `6,144 CUDA`, `G0..G5 STAT = 0x30`)** in volatile shadow fuses with **zero soldering, zero external FI hardware, zero OTP burns, and zero SPI writes** (survives PCIe FLR!).
> - **PROVED ON REAL SILICON (`v2.2.0`):** Clearing `FALCON_DMACTL (0x11010C) = 0` (`REQUIRE_CTX=0`) unblocked `GSP` Falcon on 12/12 runs! **BOTH `FWSEC-DEBUG (0x26E00)` and `FWSEC-PROD (0x35BAC)` passed GA104 RSA-3K BootROM authentication via PIO (`SCTL = 0x00003002 HSMODE_TRUE`, `DMACTL = 0x00000080 SECURE_STAT`, `DBG = 0xda550000 PASS`, `EXCI = 0x00900000`, `48/48 SM` intact!)** — and **`FWSEC-DEBUG` executed live at PL3**, writing `PBUS_SW_SCRATCH[05] = 0x00008000` (exact match to `COLD_BIOS`!), `BSI_SCRATCH[0x80fc] = 0x00100000`, and exiting with **`PBUS_SW_SCRATCH[21] (0x1454) = 0x000000ba`**.
> - **TESTED IN `v2.3.0` + AUDITED & HARDENED IN `v2.3.3`:** Cross-verified `FWSEC-SB` (`DMAP.init_cmd = 0x19` + 24-byte `FWSECLIC_READ_VBIOS_DESC {1, 24, 0, 0, 0, 2}` at `DMEM 0x7c0`) against `nvlddmkm.sys`, `NVIDIA/open-gpu-kernel-modules` (`kern_vbios_tu102.c`), Linux Nouveau (`fwsec.c`), `nv-uefi-unlocker` (`tx_fwsec.rs`, `cmp_fuse_core.rs`), and both `GA104M.rom` `FWSEC-DEBUG (0x26E00)` & `FWSEC-PROD (0x35BAC)` images (`DMAP @ 0x560` identical). In `v2.3.0`, `S4`/`S5` proved `FWSEC-PROD` still silently halts (`nz=0`, PROD `SEC_MON=0x6`/`DSOV=0` early gate; `wr32(0x820084, 1)` stays `0`), while `S1/S2` (`FWSEC-DEBUG`) missed the `3123.5 us` window due to `hint_t_10=3138.0 us`. **`v2.3.3`** locks `BOARD_GUARD` right at `main()` key dispatch + inner guards, eliminates AMI FAT32 `fs.rename()` corruption, restores `SUBSYS`/PCIe + `PCI BME=1` + `FBIF_TRANSCFG(0)=0x15` + `BCR_CTRL.VALID` + 14 `COLD_BIOS` PLMs before `FWSEC`, adds `#169` **`TELEM_PRI_RING`** (`RING_TPC[0..5] 0x124054..0x126854`, `BSI_OVR 0x1182ac/b0`, `PLM_D0/DC` `0x3aeb` gate skipping dirty `S1B`, `SE_M3`), logs exact **`FUSE_MISMATCH`** addresses for the `2/41` unwritable fuses, fixes Stage 3 to test the genuinely untested ultra-short VRM knee (**`off_ms = 2 ms / 10 ms`**, adaptive `500..4000 us` `SoftBrownoutBracket`, `~1.5 us` resolution — replacing `100/200 ms` already ruled out by `v1.0.0`), and ships **6/6 passing host unit tests** (`src/lib.rs`, 0 warnings) with verified Zero-Code-43 `SAFE_STOCK` auto-recovery.

---

## 1. Major Breakthroughs & Verified Real-Silicon Progression (`v0.2.0` -> `v2.3.3`)

| Version | Hardware Milestone Verified on `GA104M (10de:24a0)` | Raw Dump |
|---|---|---|
| **`v0.2.0`** | First public pre-OS `768/768`-row OTP fuse dump (`0` mismatches), live `SCPM=0x30000711` / `POD` / `BSI` / `PTRIM_GPC`, exact single disabled bit (`ROW 0x11e`, `Chain 1 bit 117`, `DEF=0`, `CP=0`), and dynamic ACPI `GNVS` discovery of unlocked-TX PCH GPIO pads `P1PE (0xFD6D0900)` & `P1RE (0xFD6D0920)`. | [`v0.2.0`](dumps/ga104m_24a0_preos_dump_v0.2.0.txt) |
| **`v0.6.0`** | **First pure-software zero-solder `DSOV=0, PRIV_SEC_EN=0` power-glitch** on consumer Ampere via PCH `P1PE`/`P1RE` (`off_ms=600ms`, `cli+rdtsc`). | [`v0.6.0`](dumps/ga104m_24a0_preos_dump_v0.6.0_first_dsov0_glitch.txt) |
| **`v1.0.0`** | **First live volatile `46 -> 48 SM` (`6,144 CUDA`) silicon unlock** (`G0_OPT=0x0`, `G0..G5 STAT=0x30`, `CRC=0x4555`, survives PCIe FLR `U5_POST_FLR`). | [`v1.0.0`](dumps/ga104m_24a0_preos_dump_v1.0.0_48sm_volatile_unlock.txt) |
| **`v1.4.0`** | **Full 2x2 `SEC2` RISC-V BootROM truth table:** `DBGMODE (0x67ff)` + `NVGI_0 @ SPI 0x0000` -> **`BR_RETCODE = 0x0003ff37` (`RESULT=3 PASS, PHASE=0x0D, SYNDROME=0x3FF OK`)** with `48/48 SM` intact; `PROD (0x67f7)` + `NVGI_1 @ SPI 0x2000` -> `0x0000cc1e` (`MANIFEST_UCODE_ID_ERROR`); cross-pairs -> `0x0000cb16`. | [`v1.4.0`](dumps/ga104m_24a0_preos_dump_v1.4.0_sec2_brom_truth_table.txt) |
| **`v1.5.0`** | **Exact Stage-0 `NVGI_0` FMC telemetry vs. `COLD_BIOS`:** `NVGI_0` advances `AON[0x8388] 0x00044b8f -> 0x00040b8f` then halts at **`PBUS_SW_SCRATCH[25] = 0x0011140b`** (vs `COLD_BIOS = 0x00140000`, stopping 3 steps early with error `0x140b`). Confirmed **`RFRD @ SPI 0x5000 = 0x44524652:0x00280003:0x00009200`** live in glitch state. | [`v1.5.0`](dumps/ga104m_24a0_preos_dump_v1.5.0_nvgi0_telem_0x11140b.txt) |
| **`v2.0.1`** | **Ruled out `SCPM_CTRL`/`POD_CTRL` override:** `0x823B1C` (`SECURITY_MONITOR_PLM`) unlocked `0xffffff8f -> 0xffffffff`, yet `SCPM_CTRL/POD_CTRL` stayed hardware-latched (`SEC_MON=0x6`). Verified `0x820164` (`OPT_SECURE_PMGR_ROM_WR_SECURE`) locks `E208`/`E218`. First direct `GSP` `FWSEC` PIO load (`IMEM[0]=0xdead5ec1` SECURE). | [`v2.0.1`](dumps/ga104m_24a0_preos_dump_v2.0.1_scpm_plm_and_gsp.txt) |
| **`v2.1.0`** | **3/3 shot-1 glitch hits at `3125.6 us`**, `GSP` PIO load verified (`pio_ok=true`) for both `FWSEC-DEBUG (0x26E00)` & `FWSEC-PROD (0x35BAC)` (pointed to directly by `RFRD +0x20/+0x24`), **Zero-Code-43 Auto-Recovery verified (`SAFE_STOCK=true GFW=0x03ff FB=0x00002000 = 8192 MiB`, `Gen4 x8`, `ReBAR 8 GiB`)**, and diagnosed `CPUCTL = 0x00000012` stall to `FALCON_DMACTL.REQUIRE_CTX = 1`! | [`v2.1.0`](dumps/ga104m_24a0_preos_dump_v2.1.0_gsp_pio_and_safe_stock.txt) |
| **`v2.2.0`** | **FIRST LIVE PL3 (`HSMODE`) `GSP` `FWSEC` EXECUTION WITH `48/48 SM` INTACT!** `DMACTL 0x1->0x0` unblocked `CPUCTL` (`0x10->0x00->0x10`, `saw_run=true` on 12/12 runs). Both `FWSEC-DEBUG (0x26E00)` & `FWSEC-PROD (0x35BAC)` passed RSA-3K BROM over PIO (`SCTL=0x3002 HSMODE`, `DMACTL=0x80 SECURE_STAT`, `DBG=0xda550000`, `EXCI=0x00900000`, `G0_STAT=0x30`). `FWSEC-DEBUG` ran live at PL3 -> `SCR[05]=0x00008000` (matches `COLD_BIOS`!), `BSI[0x80fc]=0x00100000`, **`SCR[21] (0x1454) = 0x000000ba`** (and `0x00268000`/`SCR[35]=0x00260000` on `0x0e/0x12`). `FWSEC-PROD` passed HSMODE auth (`0x3002`, `0xda550000`) then exited early with `nz=0` scratch writes. Zero-Code-43 `SAFE_STOCK=true` passed again! | [`v2.2.0`](dumps/ga104m_24a0_preos_dump_v2.2.0_gsp_fwsec_hsmode_pass.txt) |
| **`v2.3.0`** | **REA `nvlddmkm.sys` / `open-gpu-kernel-modules` `FWSEC-SB (cmd=0x19 + READ_VBIOS_DESC)` TESTED ON `FWSEC-PROD`:** Proved `FWSEC-PROD (0x35BAC)` passes `HSMODE` (`0x3002`, `0xda550000`) with exact `0x19 + READ_VBIOS_DESC` yet still halts silently (`nz=0`, PROD `SEC_MON=0x6`/`DSOV=0` early gate), and `wr32(0x820084, 1)` stays `0` (`S5B`). `S1–S3` missed `3123.5 us` due to `hint_t_10=3138.0 us` (`act` vs `req`), leaving `FWSEC-DEBUG + 0x19` untested; `S4` re-locked `3123.5 us` & `S5` hit shot-1! `SAFE_STOCK=true` passed again. | [`v2.3.0`](dumps/ga104m_24a0_preos_dump_v2.3.0_fwsec_prod_sb19.txt) |
| **`v2.3.3`** | **FULL CODE/REA/SIMULATOR AUDIT + `#169` PRI-RING TELEMETRY + ULTRA-SHORT `2/10 ms` SOFT-BROWNOUT (BUILT & 6/6 UNIT-TESTED, AWAITING SILICON RUN):** Enforces strict `BOARD_GUARD` at both keyboard dispatch and inner GPIO routines; eliminates AMI FAT32 `fs.rename()`; fixes non-contiguous `GPC1..5` `DEF/CP`; adds dynamic ReBAR ExtCap (`0x0015`), 14 `COLD_BIOS` PLMs, pre-`FWSEC` `PCI BME=1` + `SUBSYS` + `FBIF_TRANSCFG(0)=0x15` + `BCR_CTRL.VALID`; adds `#169` `TELEM_PRI_RING` (`RING_TPC[0..5] 0x124054..0x126854`, `BSI_OVR 0x1182ac/b0`, `PLM_D0/DC` `0x3aeb` dirty-`S1B` guard, `SE_M3`) and `FUSE_MISMATCH` logging; upgrades `GlitchServo` (verified on `+1.5 us/shot` thermal ramps & `-55 us` cooldowns) and fixes Stage 3 to test untested ultra-short `2 ms / 10 ms` (`SoftBrownoutBracket`, `500..4000 us` adaptive `1.5 us` resolution) with 6/6 passing host unit tests (`src/lib.rs`, 0 warnings). | [`tools/ga104m-preos-diag/`](tools/ga104m-preos-diag/) |

Read the complete technical breakdown & open questions:
- **English:** [`reports/ga104m_pch_glitch_48sm_breakthrough_report.md`](reports/ga104m_pch_glitch_48sm_breakthrough_report.md)
- **Russian:** [`reports/ga104m_pch_glitch_48sm_breakthrough_report_ru.md`](reports/ga104m_pch_glitch_48sm_breakthrough_report_ru.md)

---

## 2. Target Silicon & Platform Passport (Unredacted)

| Field | Value |
|---|---|
| **Laptop / Board** | GIGABYTE AORUS 17 XE4 (`GA-RX7PXE4`), Intel Core i7-12700H (Alder Lake-P) |
| **System BIOS** | `FB0E` (`03/20/2026`, American Megatrends rev `0x00050019`, UEFI 2.8) |
| **GPU / Die** | NVIDIA GeForce RTX 3070 Ti Laptop GPU — **`GA104 Rev A1`** (`PMC_BOOT_0 = 0xb74000a1`) |
| **PCI / Subsys / BDF** | `10de:24a0`, `SUBSYS 1458:79ad` (`0x79ad1458`), `BDF 01:00.0` behind `00:01.0` (`8086:460d`, Gen4 x8) |
| **VBIOS / VRAM / ReBAR** | `94.04.7F.00.45`, 8192 MiB Samsung GDDR6 (256-bit), live ReBAR `8192 MiB` (`size_idx=13`) |
| **Die PDI** | `0x05d2eeeeb78d20b1` (`PDI_LO = 0xb78d20b1`, `PDI_HI = 0x05d2eeee`) |
| **Floorsweep Topology** | `6/6 GPC`, `4/4 FBP`, `8/8 LTC` (`32/32` L2 slices), stock **`23/24 TPC = 46/48 SM`** (`5888 CUDA`) — only **`GPC0.TPC0 [OFF]`** (`DEF=0`, `CP=0`, `RECONF=0`, `OVR=0`), volatile-unlocked to **`24/24 TPC = 48/48 SM`** (`6144 CUDA`, `G0..G5 STAT=0x30`) |

---

## 3. Virgin Pre-OS Baseline Discoveries (`v0.2.0`)

Captured before Windows / `nvlddmkm.sys` boots (`0` GPU writes for Sections A–I, guarded 2-pass `CMD_READ` over all **768 OTP rows `0x000..0x2FF`** with `0` mismatches):
- **Exact single physical bit disabling `GPC0.TPC0` (`+2 SM`):** `OPT_TPC_GPC0_DISABLE` (`Chain 1 bit 117`, `ROW 0x11e = 0x04000281`, Hamming weight = `1`); positive control `Chain 2 bit 522` = `0x24a0`; `DEF/CP` (`Chain 2 bit 358`) = `0x000000000`.
- **On-die Samsung 8N Security Monitors at POR:** `SCPM_CTRL (0x825894) = 0x30000711`, `SCPM_MON (0x825898) = 0x0`, `POD_CTRL (0x82589c) = 0x0`, `POD_MON (0x8258a0) = 0x0402ab21`.
- **Media RTL tie-off proved 100%:** `OPT_NVJPG=0, CTRL_OPT_NVJPG=0, STAT_NVJPG=1`; `OPT_NVDEC=0, CTRL_OPT_NVDEC=0, STAT_NVDEC=2`.
- **AORUS 17 XE4 dynamic `GNVS` (`0x3cd7d000`):** `P1PE (+0x0a43) = 0x09080000` (`0xFD6D0900`), `P1RE (+0x0a48) = 0x09080002` (`0xFD6D0920`) — unlocked TX (`PADCFG_LOCK_TX = 0`).

---

## 3b. Laptop PCH GPIO Board-Specificity Matrix (7 Community-Verified Boards — Ampere & Ada)

| Laptop / Board | Platform / Chipset | GPU (`PCI ID`) | dGPU `PWR_EN` / `PERST#` Path | Polarity & Pad-Lock Status | Pure-SW Glitch Viability | Source |
|---|---|---|---|---|---|---|
| **GIGABYTE AORUS 17 XE4** (`GA-RX7PXE4`, BIOS `FB0E`) | 12th-gen Intel Alder Lake-P | `RTX 3070 Ti Laptop` (`GA104M 10de:24a0`, `46/48 SM`) | Direct PCH GPIO MMIO (`P1PE 0xFD6D0900`, `P1RE 0xFD6D0920`) | Active-low (`P1PP=0`, `P1RP=0`), `PADCFG_LOCK_TX = 0` (unlocked) | **PROVED** (`DSOV=0 -> 48/48 SM`, shot-1 hits) | This repo (`@Tamat21`) |
| **GIGABYTE AERO 15 Studio XC** (BIOS `HFB10`) | 10th-gen Intel Comet Lake (`HM470`) | `RTX 3070 Laptop` (`GA104M 10de:24dd` / OTP `249d`, `40/48 SM`, **4× `[OFF]`, 0 `[DEF]`**) | Direct PCH GPIO MMIO (`PWG0`/`HRG0` via `PGON`/`GPPR`/`SGPO` -> `\_SB.SGOV`, zero EC calls) | Active-low (`PWA0=0`, `HRA0=0`), `PADCFG_LOCK_TX = 0` (unlocked) | **Confirmed Unlocked (#2)** (`v2.3.3` 768-row OTP dump verified, `+8 SM` healthy!) | [`#505`](https://github.com/physicsdolphin/nv-uefi-unlocker/issues/505) & [Issue `#1`](https://github.com/Tamat21/ga104m-ampere-unlock-research/issues/1#issuecomment-8287113349) (`@Algis123-prog`) |
| **Intel NUC X15** (`LAPKC71F`, ACPI `NUCxi7A5`) | 11th-gen Intel Tiger Lake-H | `RTX 3070 Laptop` (`GA104M 10de:249d`, `40/48 SM`, **4× `[OFF]`, 0 `[DEF]`**) | Direct PCH GPIO MMIO (`PWR_EN 0xFD6E09D0`, `PERST# 0xFD6A06D0`; only GC6/RTD3 uses `EC0`) | **Active-HIGH `PWR_EN` (`PWA1=1`)**, Active-low `PERST#` (`HRA1=0`), **BOTH `PADCFG_LOCK_TX = 0` (`GO_UNLOCKED`)** | **Confirmed Unlocked (#3)** (`v2.3.3` 768-row OTP dump verified, `+8 SM` healthy!) | [Issue `#2`](https://github.com/Tamat21/ga104m-ampere-unlock-research/issues/2#issuecomment-8287368304) (`@tangchi-coder`) |
| **MSI GP76 Leopard (`11UG`)** (`MS-17K3`, BIOS `E17K3IMS.322`) | 11th-gen Intel Tiger Lake-H (`HM570`) | `RTX 3070 Laptop` (`GA104M 10de:249d`, `SUBSYS 1462:1305`, `40/48 SM`, **4× `[OFF]`, 0 `[DEF]`**) | Direct PCH GPIO MMIO (`PWR_EN` `GPP_B17` `0xFD6E09E0`, `PERST#` `GPP_H13` `0xFD6A06D0` via `PGON`/`SGPO` -> `\_SB.SGOV`, zero EC gating across all 12 SSDTs) | **Active-HIGH `PWR_EN` (`PWA1=1`)**, Active-low `PERST#` (`HRA1=0`), Host-owned, **BOTH `PADCFG_LOCK_TX = 0` (`GO_UNLOCKED`)** | **Confirmed Unlocked (#4)** (`v2.3.3` 768-row OTP + full `SANV`/P2SB lock audit verified, `+8 SM` healthy!) | [Issue `#1`](https://github.com/Tamat21/ga104m-ampere-unlock-research/issues/1#issuecomment-8288641945) (`@Mei-Sakura`) |
| **Alienware m15 Ryzen Edition R5** (Dell `06W7NY`, BIOS `1.33.0`) | AMD Ryzen 9 5900HX (Cezanne) | `RTX 3070 Laptop` (`GA104M 10de:24dd`, `SUBSYS 1028:0a97`, `40/48 SM`, **4× `[OFF]`, 0 `[DEF]`**) | AMD/Dell power-control path (independent Linux-side power-pulse/dip experiments) | `SCPM_MON=0`, `POD_MON=0x0402ab21` clean during transient dips; `DSOV` remained `1` | **Independent Glitch Testing (AMD #1):** repeated transient `OPT=0, STAT=0x30` (9/10) + `24dd->24bf` with `DSOV=1` & `GFW=0` (clean 40 SM recovery) | [Issue `#1`](https://github.com/Tamat21/ga104m-ampere-unlock-research/issues/1#issuecomment-8292240927) (`@nima3333`) |
| **GIGABYTE G6X 9MG** (`Clevo 1558:0353`) | 13th-gen Intel Raptor Lake (`HM770`) | `RTX 4050 Laptop` (`AD107M 10de:28a1`, `20->22 SM` via OVR) | Direct PCH GPIO MMIO (`PWR_EN 0xE06A0A70`, `PGOOD 0xE06E0910`, `PERST# 0xE06E0990`) | Active-high (`TX=1`), `TXDIS=0` (unlocked) | **Tested (`AD107GL.EFI v0.5.0`)**: caught `GFW=0x0000` at `off=7.5ms / 2403us` with `FA=0x33f / DSOV=1` already latched; `1..2ms` PGOOD knee untested | [`#567`](https://github.com/physicsdolphin/nv-uefi-unlocker/issues/567) (`@DanielVfjjj`) |
| **ASUS ProArt Studiobook H7600ZW** | 12th-gen Intel Alder Lake-H | `RTX 3070 Ti Laptop` (`GA104M 10de:24a0`) | **EC-mediated** (PCH GPIO toggle does not physically reset GPU; `FUSEADDR=0x101` unchanged) | Pads writable, but disconnected from physical dGPU rail/reset | **Not viable via PCH GPIO** | [`#479`](https://github.com/physicsdolphin/nv-uefi-unlocker/pull/479) (`@OrbisElegy`) |

> **6-Board `GA104` / `GA104M` 768-Row OTP Cross-Comparison (`AORUS 24a0` + `AERO 24dd` + `NUC X15 249d` + `MSI GP76 249d` + `Alienware R5 24dd` + Desktop `RTX 3060 2487`):** All six boards (mobile & desktop!) share **100% bit-for-bit identical `IFF Op-Stream (0x21e..0x23f)`**, identical `SCPM_CTRL=0x30000711` / `POD_MON=0x0402ab21` / `BSI_SCRATCH15=0x201001bf` / `FUSE_VER_DECODE=0x3`. Across the 4 Intel pre-OS `v2.3.3` dumps: **`452/768`** identical rows (`461/768` across all 3× RTX 3070M), with **exact 9 SKU/revocation-discriminating fixed rows** (`0x00a/b`, `0x02e`, plus unary FPF revocation pairs `0x075/76`, `0x087/88`, `0x0eb/ec`); all four RTX 3070 Laptop dies carry **4× healthy `[OFF]` TPCs (`GPC0..3.TPC0`, `0` defects -> `+8 SM / +1,024 CUDA`)**! Desktop `2487` (`@Alfredhex`) additionally mapped all remaining `Chain 1` bits (`FBIO/GPC/PES/ROP/FBP/L2_FBP`) and verified `PPRIV +0x054` physical-GPC indexing vs `+0x004` dense-logical indexing.

---

## 4. Repository Contents

### Reports
- [`reports/ga104m_pch_glitch_48sm_breakthrough_report.md`](reports/ga104m_pch_glitch_48sm_breakthrough_report.md) — **Full English technical report (`v0.6.0` -> `v2.3.2`):** PCH power-glitch, live `48/48 SM` unlock, 2x2 SEC2 BROM truth table, `NVGI_0` `0x0011140b`, `SCPM/POD` latch closure, live PL3 `GSP` `FWSEC` `HSMODE` (`0x3002`), REA `nvlddmkm.sys` / Nouveau `FWSEC-SB (0x19)` + `READ_VBIOS_DESC` protocol, `v2.3.0` silicon results, and `v2.3.2` audit fixes + Soft-Brownout probe.
- [`reports/ga104m_pch_glitch_48sm_breakthrough_report_ru.md`](reports/ga104m_pch_glitch_48sm_breakthrough_report_ru.md) — **Full Russian technical report (`v0.6.0` -> `v2.3.2`).**
- [`reports/ga104m_24a0_issue169_report.md`](reports/ga104m_24a0_issue169_report.md) — Original `v0.2.0` virgin silicon report for `nv-uefi-unlocker#169`.
- [`reports/ga104m_deep_beyond_ada_emfi_xtal_report_ru.md`](reports/ga104m_deep_beyond_ada_emfi_xtal_report_ru.md) — Cross-architecture audit (Ada/Blackwell/Orin/Samsung 8N FI).
- [`docs/UNCONVENTIONAL_IDEAS.md`](docs/UNCONVENTIONAL_IDEAS.md) — Early brainstorming & vector triage notes.

### Verbatim Real-Silicon Pre-OS UEFI Dumps (`dumps/`)
- [`ga104m_24a0_preos_dump_v0.2.0.txt`](dumps/ga104m_24a0_preos_dump_v0.2.0.txt) — Virgin cold baseline + all `768/768` OTP fuse rows.
- [`ga104m_24a0_preos_dump_v0.6.0_first_dsov0_glitch.txt`](dumps/ga104m_24a0_preos_dump_v0.6.0_first_dsov0_glitch.txt) — First pure-software PCH GPIO `DSOV=0` hit.
- [`ga104m_24a0_preos_dump_v1.0.0_48sm_volatile_unlock.txt`](dumps/ga104m_24a0_preos_dump_v1.0.0_48sm_volatile_unlock.txt) — **Live volatile `48/48 SM` (`G0_STAT=0x30`) unlock + PCIe FLR survival.**
- [`ga104m_24a0_preos_dump_v1.4.0_sec2_brom_truth_table.txt`](dumps/ga104m_24a0_preos_dump_v1.4.0_sec2_brom_truth_table.txt) — Full 2x2 `SEC2` RISC-V BootROM truth table (`0x0003ff37 PASS` vs `0x0000cc1e` vs `0x0000cb16`).
- [`ga104m_24a0_preos_dump_v1.5.0_nvgi0_telem_0x11140b.txt`](dumps/ga104m_24a0_preos_dump_v1.5.0_nvgi0_telem_0x11140b.txt) — Exact Stage-0 `NVGI_0` telemetry (`PBUS_SW_SCRATCH[25]=0x0011140b`, `AON[0x8388]`, `RFRD @ 0x5000`).
- [`ga104m_24a0_preos_dump_v2.0.1_scpm_plm_and_gsp.txt`](dumps/ga104m_24a0_preos_dump_v2.0.1_scpm_plm_and_gsp.txt) — `0x823B1C` PLM unlock proving `SCPM/POD` hardware latch + first `GSP` PIO `0xdead5ec1`.
- [`ga104m_24a0_preos_dump_v2.1.0_gsp_pio_and_safe_stock.txt`](dumps/ga104m_24a0_preos_dump_v2.1.0_gsp_pio_and_safe_stock.txt) — Verified `GSP` PIO load (`pio_ok=true`), `CPUCTL=0x12` (`REQUIRE_CTX=1`) diagnosis, and verified **Zero-Code-43 `SAFE_STOCK` recovery**.
- [`ga104m_24a0_preos_dump_v2.2.0_gsp_fwsec_hsmode_pass.txt`](dumps/ga104m_24a0_preos_dump_v2.2.0_gsp_fwsec_hsmode_pass.txt) — **BREAKTHROUGH:** First live PL3 (`SCTL=0x3002 HSMODE`, `DBG=0xda550000`) execution of `FWSEC-DEBUG` & `FWSEC-PROD` on `GSP` Falcon via PIO with `48/48 SM` intact, `FWSEC-DEBUG` writing `SCR[05]=0x8000`, `BSI[0x80fc]=0x100000`, **`SCR[21]=0x000000ba`**, plus `SAFE_STOCK=true`.
- [`ga104m_24a0_preos_dump_v2.3.0_fwsec_prod_sb19.txt`](dumps/ga104m_24a0_preos_dump_v2.3.0_fwsec_prod_sb19.txt) — `v2.3.0` silicon run: `FWSEC-PROD` + exact `cmd=0x19 + READ_VBIOS_DESC` passes `HSMODE` (`0x3002`/`0xda550000`) then exits silently (`nz=0`), confirms `wr32(0x820084, 1)` stays `0` (`S5B`), `S5` shot-1 hit at `3123.5 us`, `SAFE_STOCK=true`.

### Tools (`tools/`)
- [`tools/ga104m-preos-diag/`](tools/ga104m-preos-diag/) — Freestanding Rust `#![no_std]` UEFI application + unit-tested core library ([`src/lib.rs`](tools/ga104m-preos-diag/src/lib.rs), **`v2.3.3`**, `x86_64-unknown-uefi`, `uefi 0.41.0`) — **strictly volatile (`CMD_READ` only, zero OTP programming, zero SPI writes, strict AORUS `BOARD_GUARD` at dispatch & inner layers, safe FAT32 flush without `rename`, `cli <= 6 ms`, automatic Zero-Code-43 stock recovery).**
- [`tools/decode_fuserows.py`](tools/decode_fuserows.py) — Standalone Python decoder for the `768`-row OTP dump (dynamically locates FF window & `IFF_RECORD` op-stream).
- **Community Linux companion:** [`mkleinman64/ga104-readonly-diagnostics`](https://github.com/mkleinman64/ga104-readonly-diagnostics) (strictly read-only Linux GA104 register diagnostics from `#505`).

---

## 5. Safety, Credits & Disclaimer

All experiments and code in this repository are **100% volatile** (`CMD_READ` only, zero `CMD_WRITE` / `FUSEWDATA` / `0x82000C`, zero SPI flash writes, never reads `KFUSE_KEYS 0x825C0C`). Starting in `v2.3.2` (and hardened at key dispatch in `v2.3.3`), `ga104m-preos-diag` enforces a strict `BOARD_GUARD` (`SUBSYS 1458:79AD` + verified `SBRG`/`P1PE`/`P1RE` GNVS) and drops to read-only mode on any other laptop board.

**Community Credits:** Thanks to `@physicsdolphin` (`nv-uefi-unlocker` `cmp_fuse_core.rs` non-contiguous GA10x TPC map & `tx_fwsec.rs` `FBIF_TRANSCFG` reference), `@Aubrey3281` (`90hx-vfi` `ga102_fuse_map.json` `*_DEBUG_DIS` offsets), `@Unbistrackted` (`nv-uefi-unlocker#169` & `#479` GA102 `FWSEC 0x3002 / 0x3aeb..0x3d63` PRI-ring decode & SE mutex `0x8e18`), `@DanielVfjjj` (`#567` Clevo `HM770` `AD107GL.EFI v0.5.0` POR telemetry), `@Algis123-prog` (`#505` AERO 15 XC), `@tangchi-coder` (Issue `#2` NUC X15), `@Mei-Sakura` (Issue `#1` MSI GP76 Leopard `GO_UNLOCKED`), `@nima3333` (Issue `#1` Alienware m15 R5 AMD Ryzen power-glitch & `PPRIV`/`GPCCS` data), `@Alfredhex` (Issue `#1` & `nv-uefi-unlocker#638` desktop GA104 `2487` Chain-1 map, `PPRIV` dual-indexing & VRM/PWM-VID audit), `@OrbisElegy` (`#479` ASUS EC-mediated GPIO safety finding), and `@mkleinman64` (`ga104-readonly-diagnostics`).

---

## Related Hardware & Reverse Engineering Projects

| Project | Focus | Verified Result |
| :--- | :--- | :--- |
| **[tu104-gpc0-software-unlock](https://github.com/Tamat21/tu104-gpc0-software-unlock)** | Pure-software volatile whole-GPC0 unlock on NVIDIA Turing `TU104` (Two-Pass PCIe FLR, merged in `nv-uefi-unlocker v2.3.0-rc7`) | RTX 2060: `30 → 44 SM` (`2,816 CUDA`, `+46.7%`), `2× Tensor` |
| **[ga104m-ampere-unlock-research](https://github.com/Tamat21/ga104m-ampere-unlock-research)** | Zero-solder PCH GPIO power-glitch, volatile `46 → 48 SM` unlock & PL3 `GSP FWSEC` PIO execution on Ampere `GA104M` | RTX 3070 Ti Laptop: `DSOV=0`, `48/48 SM` (`6,144 CUDA`), Zero-Code-43 Rust UEFI tool |
| **[nv-ssdiag-analyzer](https://github.com/Tamat21/nv-ssdiag-analyzer)** ([Live App](https://tamat21.github.io/nv-ssdiag-analyzer/)) | 100% client-side `ssdiag.txt` & `loader.log` analyzer, interactive `GPC × TPC` die map, safe `tx.ini` generator & privacy sanitizer | Turing / Ampere / Ada / Blackwell (`684` logs verified) |
| **[nvme-hidden-bottlenecks-unlock](https://github.com/Tamat21/nvme-hidden-bottlenecks-unlock)** ([v1.0.0](https://github.com/Tamat21/nvme-hidden-bottlenecks-unlock/releases)) | Zero-BIOS-flash UEFI PCIe `MPS 128B → 256B` auto-unlocker (Intel/AMD), Win11 native `nvmedisk.sys` & modded Solidigm driver RE audit | `+332 MB/s` Seq Read, `+30–171%` 4K IOPS, `−50%` CPU |
