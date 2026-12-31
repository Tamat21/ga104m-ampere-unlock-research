# GA104M (`RTX 3070 Ti Laptop`, `10de:24a0`) — Pre-OS UEFI Fuse Dump, Binary RE, Cross-Arch Audit & Samsung 8N Unlock Research

Complete hardware/firmware research log, **first public pre-OS 768-row OTP fuse dump for `RTX 3070 Ti Laptop (10de:24a0)`**, freestanding Rust UEFI diagnostic tool (`ga104m-preos-diag v0.2.0`), VBIOS/ACPI/driver reverse-engineering findings, cross-architecture backport audit (Turing / Ada / Blackwell / Tegra Orin), and Samsung 8N physical fault-injection physics synthesis — by **`@Tamat21`** (following up on [`Tamat21/tu104-gpc0-software-unlock`](https://github.com/Tamat21/tu104-gpc0-software-unlock) / `nv-uefi-unlocker#415`).

---

## 1. Target Silicon & Platform Passport (Unredacted)

| Field | Value |
|---|---|
| **Laptop / Board** | GIGABYTE AORUS 17 XE4 (`GA-RX7PXE4`), Intel Core i7-12700H (Alder Lake-P) |
| **System BIOS** | `FB0E` (`03/20/2026`, American Megatrends rev `0x00050019`, UEFI 2.8) |
| **GPU / Die** | NVIDIA GeForce RTX 3070 Ti Laptop GPU — **`GA104 Rev A1`** (`PMC_BOOT_0 = 0xb74000a1`) |
| **PCI / Subsys / BDF** | `10de:24a0`, `SUBSYS 1458:79ad` (`0x79ad1458`), `BDF 01:00.0` behind `00:01.0` (`8086:460d`, Gen4 x8) |
| **VBIOS / VRAM / ReBAR** | `94.04.7F.00.45`, 8192 MiB Samsung GDDR6 (256-bit), live ReBAR `8192 MiB` (`size_idx=13`) |
| **Die PDI** | `0x05d2eeeeb78d20b1` (`PDI_LO = 0xb78d20b1`, `PDI_HI = 0x05d2eeee`) |
| **Floorsweep Topology** | `6/6 GPC`, `4/4 FBP`, `8/8 LTC` (`32/32` L2 slices), **`23/24 TPC = 46/48 SM`** (`5888 CUDA`) — only **`GPC0.TPC0 [OFF]`** (`DEF=0`, `CP=0`, `RECONF=0`, `OVR=0`) |

---

## 2. Headline Discoveries on Real Silicon (`ga104m-preos-diag v0.2.0`)

Captured **before Windows / `nvlddmkm.sys` boots** using our custom freestanding Rust UEFI tool ([`tools/ga104m-preos-diag`](tools/ga104m-preos-diag/src/main.rs)) — 0 GPU writes for Sections A–I, temporary `PCI CMD 0x0000 -> 0x0002 -> 0x0000` restored with readback, and guarded 2-pass `CMD_READ` over all **768 OTP rows (`0x000..0x2FF`)** with **0 mismatches** and `FUSEADDR = 0x23f` restored.

### A. Exact Single Physical Bit Disabling `GPC0.TPC0` (`+2 SM`)
Reproducible via `python tools/decode_fuserows.py dumps/ga104m_24a0_preos_dump_v0.2.0.txt`:
- **Positive control (`Chain 2 bit 522`, 16-bit):** **`0x24a0`** (exact PCI Device ID match to `@iverlord` / `@nvlight` GA104 bit map).
- **`OPT_GPC_DISABLE` (`Chain 1 bit 66`, 6-bit):** `0x00` (`6/6 GPC` alive).
- **`OPT_TPC_GPC0_DISABLE` (`Chain 1 bit 117`, `idx=10`, bit 7):** **`ROW 0x11e = 0x04000281`** (`chunk11 = 0x080`, Hamming weight = **1 bit**). Literally one single blown bit disables `GPC0.TPC0`; `GPC1..5` are all `0`.
- **`OPT_TPC_DEFECTIVE` / `DISABLE_CP` (`Chain 2 bit 358`, 36-bit):** **`0x000000000`** — zero factory silicon defects (pure commercial SKU binning cut).
- **Free appendable-FF space (`ROW 0x136..0x21d`):** **232 zeroed rows** before `IFF_RECORD (0x21e..0x23f)`.
- **Complete 15-op stock IFF stream (`0x21e..0x23f`, 34 words, 0 parse errors):** factory PLM locks (`0x118388/8c`, `0x21068 <- 0xef8f`), `PTRIM 0x137098/bc`, `XP3G CYA_0_DISG2 0x8c2c0`, `PMC 0x20c`, ending at `0x12e0 <- 1` (matching resting `FUSERDATA = 0x1`).

### B. First Live `GA104M` Pre-OS `SCPM`/`POD`, `CTRL_OPT_NVDEC/NVJPG`, `PLMSCAN`, `BSI`, `PTRIM_GPC`, and `GNVS` Readbacks
- **Zero hidden pre-OS PLM openings:** `ROW 0x000/0x001 = 0x09aabd17 / 0x09aabd17` (identical bit-for-bit to GA102 CMP 90HX); `DSOV (0x820084) = 1`, `SECURE_FUSE_RESENSE_DISABLE (0x821058) = 1`, `PLMSCAN_FUSE (0x820000..fc)` = 12 stock PLMs, `PLMSCAN_RESENSE (0x821000..11c)` = **0 PLM candidates**.
- **On-die Samsung 8N Security Monitors active at POR:**
  - `NV_FUSE_SECURITY_MONITOR_SCPM_CTRL (0x825894) = 0x30000711` (`SCPM_EN=1`, `CONFIG_VALID=1`)
  - `SCPM_MON (0x825898) = 0x00000000` across a 10 ms interval (`mon_changed=false`)
  - `POD_CTRL (0x82589c) = 0x00000000`, `POD_MON (0x8258a0) = 0x0402ab21`
- **Media `STAT_NVJPG=1` / `STAT_NVDEC=2` RTL tie-off proved 100%:**
  - `OPT_NVJPG_DISABLE=0`, **`CTRL_OPT_NVJPG (0x82080c) = 0`**, `STAT_NVJPG=1`
  - `OPT_NVDEC_DISABLE=0`, **`CTRL_OPT_NVDEC (0x820824) = 0`**, `STAT_NVDEC=2`
  - Confirms GA104 physically instantiates 0 NVJPG and 1 NVDEC (`NVDEC0`); upper status bits are RTL-tied `1`.
- **BSI / PGC6 / PMGR / `PTRIM_GPC`:** `BSI_PGOOD_CTRL=0x1` (490 mV NVVDD trip), `BSI_PGOOD_RAW=0x1111`, `BSI_PGOOD_ENABLE=0x1` (NVVDD-only), `BSI_FUSEPS18_CTRL=0x10`, `PGC6_FUSEPS18_PLM=0x0004cb8f`, `PMGR_I2C2_PLM=0x8014ffcf`, `PTRIM_GPC_PLM=0x0004ebcf`, `PTRIM_GPC_ADC_CAL0=0x80000400`.
- **Pre-OS vs Windows (`566.36`) diffs:** `SEC2_EXCI/CPUCTL = 0xbadf5620` (in reset) vs `0x20`, `FEAT_SS0 = 0x21612013` vs `0x25612003`, `XVE_PRIV_MISC_1 = 0x20360500` vs `0x20b60500`, `MMU_LOCK = 0x00100000..0x01effff0` vs `0x1ffffff0..0x0`, `BSI_SCRATCH15 = 0x201001bf` vs `0x621001bf`.
- **AORUS 17 XE4 dynamic ACPI `GNVS` (`0x3cd7d000`):** `P1PE (dGPU_PWR_EN, +0x0a43) = 0x09080000` (`P1PP=0`, `SBRG+0x6d0900`) and `P1RE (dGPU_PERST#, +0x0a48) = 0x09080002` (`P1RP=0`, `SBRG+0x6d0920`) — direct adjacent Intel Alder Lake-P PCH GPIO pads with zero EC proxy.

---

## 3. Summary of Everything We Audited & Tried (Dec 2026)

| Investigation Track | Primary Evidence Inspected | Conclusion for `GA104M (10de:24a0)` |
|---|---|---|
| **Driver & GSP-RM Binary RE** | `nvlddmkm.sys` (`621.47`, 102 MB x86-64) + all 12 RISC-V64+C ELFs inside `gsp_ga10x.bin` | Only 4 `WR32` sites in `0x82xxxx` (`0x820040`, `0x82013c`, `0x8283e4/e8`); twin 10-fuse production check requiring `DSOV=1`; `0x820084`/`0x820088` are read-only error-dump probes; `0x118020..2c` has a live `WR32` accessor (`0x14099d620`). Zero hidden software SM bypass in driver/GSP. |
| **VBIOS (`GA104_(2).rom`) & All 20 ACPI Tables** | `94.04.7F.00.45` (`999,424 B`) + `aorus_all_acpi.zip` | `I2C_DEV` 32/32 empty (`GPUADC10` + `BA`), dual `PWM_VID` `0.300–1.300 V` `400 kHz` on `GPIO[9]` & `GPIO[22]`, `Pol[2]=115/130 W`, `Pol[13]=112.5 W`, `Pol[16]=46.875`, `ThermPol[2]=75 °C`, `BIT['C']` `XBAR/SYS/VID [-1000..+1000 MHz]` already open. `acpi_autoscan.py` passes **2/2** (`SSDT_AdlP_Rvp PXP_._OFF` + `SSDT_Opt2Tabl GC6I`) for ACPI L2 `guard`. |
| **Ada 40-Series (`--ovr-race`) / Blackwell / Tegra Orin / Turing / `HULK`** | `nv-uefi-unlocker` `#169/#237/#369/#375/#404/#414/#432/#463`, `OE4T/linux-nvgpu`, `NVIDIA/open-gpu-kernel-modules` | **0% software backport for Ampere `OPT` cuts:** Ada `--ovr-race` only recovers `[REC]` (`OPT` cuts like `#414` 4070S & `#369` 4090 are equally locked); GA10x has `RECONF=0`; Turing `DEBUGCTRL bit 5` is unwired (`0x0001f89d`); Orin `TPC_PG` & InfoROM `RPR` are monotonic OR-only; `SW-IFF` is `SRAM_BLOCKED_AT_DSOV1`; Blackwell removes SEC2 BooterLoad. |
| **Samsung 8N Physical FI Forensics (`90hx-vfi`, `XTAL`, `EMFI`, Thermal)** | `Aubrey3281/90hx-vfi` (5,050 NVVDD + 276 PERST# + 150 1V8 + 29 PEX_DVDD = **0 hits, 0 CRC errors even at 210–293 mV**), `pico-ga100vfi`, academic FinFET FI literature (`Kühnapfel 2022`, `Raelize 2023`, `O'Flynn 2023`, `Ravelet TCHES 2026`, `Korak FDTC 2014`) | Unlike TSMC N7 `GA100` (14% hit), Samsung 8N's true fuse-sense rail (`S1`) is unverified + `SCPM=0x30000711` is live. **#1 untested physical vector for laptop `GA104M`:** **bare-die flip-chip `EMFI` (`ChipSHOUTER`) + mild static undervolt (+ cold ITD)** — exploits `GA104M`'s factory IHS-less bare die to bypass rail-identity uncertainty, bulk MLCCs, and laptop EC `PGOOD`. `27 MHz XTAL` (`TWIDTH_RD=1 = 37 ns`) faces Pierce BW, self-timed macro, sync jitter, and `SCPM`. *(Still hardware-unproven on Samsung 8N.)* |
| **Working Software Unlocks for `GA104M (10de:24a0)` (Dec 2026)** | `nv-uefi-unlocker v2.3.0-rc7`, `PR #444`, `Panchovix VIX`, `CFK-Nem0`, `hawtmale-oss`, `geforce-sriov`, `open-iov` | **Real verified software gains (+15–25% + 2× AI + 25–30× CAD, zero solder / zero SPI flash):** 2× Tensor + 25–30× Quadro OpenGL + ACPI L2 `guard` (fixes Optimus RTD3 relock) + P8-safe SRAM ECC (`0x00fffeff`) / MSI-X / SR-IOV + flashless VIX (`ampere-relocated-v1`) + `CFK-Nem0` `NvAPI 0xAD95F5ED` (bypasses laptop `nvidia-smi -pl` lockout) + `XBARCLK`/`ClkPropTopRels`/`thermPol[2] 75→85 °C`. |

> **Security Warning:** Active ClickFix malware was observed on `nv-uefi-unlocker#368` (Dec 28, 2026) impersonating software Ampere TPC unlocks via `iex (irm ...)` → `logsys[.]sbs`. **No software-only SM/TPC unlock exists for consumer Ampere GPUs**; never run scripts claiming otherwise.

---

## 4. Repository Contents

- [`dumps/ga104m_24a0_preos_dump_v0.2.0.txt`](dumps/ga104m_24a0_preos_dump_v0.2.0.txt) — Verbatim pre-OS UEFI dump (`Sections A–J`, all `768/768` fuse rows × 2 passes, `0` mismatches).
- [`reports/ga104m_24a0_issue169_report.md`](reports/ga104m_24a0_issue169_report.md) — Clean English silicon report prepared for `physicsdolphin/nv-uefi-unlocker#169`.
- [`reports/ga104m_deep_beyond_ada_emfi_xtal_report_ru.md`](reports/ga104m_deep_beyond_ada_emfi_xtal_report_ru.md) — Detailed Russian synthesis covering Ada/Blackwell/Orin backport audit, Samsung 8N `90hx-vfi` forensics, EMFI/XTAL/thermal physics, and global/Chinese/Russian community findings (2024–2026).
- [`tools/decode_fuserows.py`](tools/decode_fuserows.py) — Standalone Python decoder verifying `Chain 1 bit 117` (`ROW 0x11e`), `Chain 2 bit 522` (`0x24a0`), `DEF/CP`, free FF rows, and all 15 IFF ops.
- [`tools/ga104m-preos-diag/`](tools/ga104m-preos-diag/) — Freestanding Rust `#![no_std]` UEFI application (`x86_64-unknown-uefi`, `uefi 0.41.0`) for safe pre-OS register dumping & guarded 2-pass `CMD_READ` (zero `CMD_WRITE` / `FUSEWDATA` code).

## 5. Disclaimer

All tools and dumps in this repository are strictly **read-only / diagnostic** (`CMD_READ` only, zero OTP programming, zero SPI flashing). Do not attempt destructive OTP fuse burns (`CMD_WRITE`) on consumer GPUs.
