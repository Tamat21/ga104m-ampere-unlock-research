# GA104M (`RTX 3070 Ti Laptop`, `10de:24a0`) — Pure-Software PCH GPIO Power-Glitch, Live Volatile `46 -> 48 SM` Unlock, SEC2 BROM Truth Table, Direct GSP FWSEC PL3 `HSMODE` & REA `FWSEC-SB (0x19)` Discovery (`v0.6.0` -> `v2.3.3`)

**Author:** `@Tamat21`  
**Target Hardware:** GIGABYTE AORUS 17 XE4 (`GA-RX7PXE4`, Intel Core i7-12700H, BIOS `FB0E 03/20/2026`), NVIDIA GeForce RTX 3070 Ti Laptop GPU (`GA104 Rev A1`, `PMC_BOOT_0 = 0xb74000a1`, `10de:24a0`, `SUBSYS 1458:79ad`, `BDF 01:00.0` behind `00:01.0 8086:460d`, `VBIOS 94.04.7F.00.45`, stock `46/48 SM / 5,888 CUDA` with only `GPC0.TPC0 [OFF]`, `DEF=0`, `CP=0`, `RECONF=0`).  
**Safety Guarantee:** **100% volatile — zero soldering, zero external VFI/EMFI probes, zero OTP burns (`CMD_WRITE` / `FUSEWDATA` / `0x82000C` absent), zero SPI flash writes.**

---

## Executive Summary — What Is Proved vs. What Still Blocks Windows Boot

| Milestone | Status on Real Silicon (`GA104M 10de:24a0`) | Raw Evidence Dump |
|---|---|---|
| **1. Pure-Software Zero-Solder Power-Glitch (`DSOV=0, PRIV_SEC_EN=0`)** | **PROVED & REPRODUCIBLE (shot-1 hits at `3125.6 us`)** via Intel Alder Lake-P PCH GPIO `P1PE` (`0xFD6D0900`) + `P1RE` (`0xFD6D0920`) with `off_ms = 600 ms` + `cli`/`rdtsc` microsecond pulse (`~3120–3147 us`) | [`v0.6.0`](../dumps/ga104m_24a0_preos_dump_v0.6.0_first_dsov0_glitch.txt), [`v1.0.0`](../dumps/ga104m_24a0_preos_dump_v1.0.0_48sm_volatile_unlock.txt) |
| **2. Live Volatile `46 -> 48 SM` (`6,144 CUDA`) Silicon Unlock** | **PROVED & REPRODUCIBLE:** `G0..G5 OPT = [0,0,0,0,0,0]`, **`G0..G5 STAT = [0x30,0x30,0x30,0x30,0x30,0x30]`** (`24/24 TPC = 48/48 SM` active in live hardware status registers, `CRC = 0x4555`, survives PCIe FLR!) | [`v1.0.0`](../dumps/ga104m_24a0_preos_dump_v1.0.0_48sm_volatile_unlock.txt), [`v2.1.0`](../dumps/ga104m_24a0_preos_dump_v2.1.0_gsp_pio_and_safe_stock.txt) |
| **3. Signed NVIDIA Stage-0 `NVGI_0` Execution on `SEC2` RISC-V** | **PROVED (2x2 BROM truth table):** `DBGMODE (0x67ff)` + `NVGI_0 @ SPI 0x0000` -> **`BR_RETCODE = 0x0003ff37` (`RESULT=3 PASS, PHASE=0x0D CONFIGURE_FMC_ENV, SYNDROME=0x3FF OK`)** while keeping `48/48 SM` intact! | [`v1.4.0`](../dumps/ga104m_24a0_preos_dump_v1.4.0_sec2_brom_truth_table.txt), [`v1.5.0`](../dumps/ga104m_24a0_preos_dump_v1.5.0_nvgi0_telem_0x11140b.txt) |
| **4. Exact Stage-0 `NVGI_0` Halt Code Identified** | **PROVED:** `NVGI_0` updates `AON[0x8388] 0x00044b8f -> 0x00040b8f`, then halts with **`PBUS_SW_SCRATCH[25] (0x1464) = 0x0011140b`** (vs `COLD_BIOS = 0x00140000`, stopping 3 steps before `0x14` with error `0x140b`) before initializing `GSP` or `E218`. | [`v1.5.0`](../dumps/ga104m_24a0_preos_dump_v1.5.0_nvgi0_telem_0x11140b.txt) |
| **5. `SCPM_CTRL` / `POD_CTRL` Override Hypothesis Closed** | **RULED OUT:** Opening `0x823B1C` (`NV_FUSE_SECURITY_MONITOR_PRIV_LEVEL_MASK`) `0xffffff8f -> 0xffffffff` worked, yet `SCPM_CTRL (0x825894)` & `POD_CTRL (0x82589C)` stayed hardware-latched (`0x30000711`, `0x0`) and `SEC_MON (0x825800)` stayed `0x6` (`SCPM_MON = 1`, `POD_MON = 0x0400aa00`). | [`v2.0.1`](../dumps/ga104m_24a0_preos_dump_v2.0.1_scpm_plm_and_gsp.txt) |
| **6. Direct `GSP` Falcon `FWSEC` Bypass (`SPI 0x26E00` / `0x35BAC`)** | **PROVED LIVE PL3 `HSMODE` (`v2.2.0`), `FWSEC-PROD SB19` TESTED (`v2.3.0`), `v2.3.3` HARDENED FOR `FWSEC-DEBUG SB19` + PRI-RING TELEMETRY + ULTRA-SHORT `2/10 ms` SOFT-BROWNOUT:** `DMACTL=0` unblocked `GSP` across 12/12 runs (`SCTL=0x3002 HSMODE`, `DBG=0xda550000`, `G0_STAT=0x30`), with `FWSEC-DEBUG` writing `SCR[05]=0x8000` & `SCR[21]=0x00ba`. REA + OpenRM/Nouveau revealed `DMAP.init_cmd = 0x19 (SB)` + 24-byte `FWSECLIC_READ_VBIOS_DESC {1, 24, 0, 0, 0, 2}` at `DMEM 0x7c0`. `v2.3.0` tested `FWSEC-PROD` (`nz=0`); **`v2.3.3`** enforces dispatch-level `BOARD_GUARD`, adds `#169` `TELEM_PRI_RING` (`0x124054..0x126854` + `0x8200d0/dc` `0x3aeb` dirty-`S1B` guard), logs exact `FUSE_MISMATCH` addresses for the 2/41 unwritable fuses, and fixes Stage 3 to test untested ultra-short `2 ms / 10 ms` (`SoftBrownoutBracket`, `500..4000 us` adaptive `1.5 us` resolution; **6/6 unit tests pass, awaiting silicon run**). | [`v2.2.0`](../dumps/ga104m_24a0_preos_dump_v2.2.0_gsp_fwsec_hsmode_pass.txt), [`v2.3.0`](../dumps/ga104m_24a0_preos_dump_v2.3.0_fwsec_prod_sb19.txt) |
| **7. Zero-Code-43 Windows Auto-Recovery (`ANTI_CODE43_RECOVERY`)** | **PROVED ON HARDWARE:** If unlock stages do not reach `GFW_BOOT = 0x03ff`, `v2.1.0+` performs a clean `300 ms` power-cycle + `100 ms` PERST# settle + full PCI BAR/ReBAR restore -> **`SAFE_STOCK=true BOOT0=0xb74000a1 GFW=0x03ff FB=0x00002000 (8192 MiB)`**, `Gen4 x8`, `ReBAR 8 GiB`, **ZERO Code 43 in Windows 11**. | [`v2.1.0`](../dumps/ga104m_24a0_preos_dump_v2.1.0_gsp_pio_and_safe_stock.txt) |

---

## 1. Breakthrough #1 — Pure-Software Zero-Solder Power-Glitch on Consumer Ampere (`GA104M`)

In `v0.2.0`, dynamic ACPI `GNVS` (`0x3cd7d000`) inspection on the GIGABYTE AORUS 17 XE4 revealed that **both dGPU power-enable (`P1PE`) and reset (`P1RE`) are directly mapped to unlocked-TX Intel Alder Lake-P PCH GPIO pads** (no EC proxy):
- `P1PE` (`dGPU_PWR_EN`, active-low `TX=0` = ON): `0xFD6D0900` (`PADCFG_LOCK_TX` bit = `0`, writable from UEFI!).
- `P1RE` (`dGPU_PERST#`, `TX=1` = deasserted): `0xFD6D0920` (`PADCFG_LOCK_TX` bit = `0`, writable from UEFI!).

### Mechanism (Zero-Hardware Timing Glitch)
1. Put root port `00:01.0` cleanly into `L2/L3`, assert `P1RE` low (`PERST#`), cut dGPU rail via `P1PE` (`off_ms = 600 ms` discharge).
2. Re-enable `P1PE` (`TX=0`, rail ramping up), enter a bounded `cli` window (`<= 6 ms`, `RFLAGS.IF` always restored) using `rdtsc` calibrated against UEFI stall (`~2688.2 MHz`).
3. Release `P1RE` (`TX=1`) right inside the narrow **`~3120–3147 us`** power-rail ramp window — interrupting the fuse-sense/security-latch completion while leaving PCIe + core logic alive!

### Verified Real-Silicon Result (`v1.0.0` -> `v2.1.0`)
- Hit rate after narrowing around `3125.6 us`: **3/3 shot-1 acquisitions (`S2/S3/S4` in `v2.1.0`)!**
- Post-glitch state:
  ```text
  BOOT0=0xb74000a1  GFW=0x0000  FUSECTRL=0xe0040000  FUSEADDR=0x23f(resensed=true)
  CRC=0x4555  DSOV=0  RDIS=0  PRIV_SEC_EN=0  PLM_DC=0xffffffff
  SCPM_C=0x30000711  SCPM_M=0x00000001  POD_M=0x0400aa00  SEC_MON=0x00000006
  ```
- Writing `EN_SW_OVERRIDE (0x820040) = 1` and clearing `OPT_TPC_GPC0_DISABLE (0x820760) = 0` immediately flips hardware status registers to **full 48/48 SM (`24/24 TPC`, `6,144 CUDA`)**:
  ```text
  *** JACKPOT [R600_S06_3146.8us]: LIVE 48/48 SM (6144 CUDA) UNLOCKED IN VOLATILE SHADOWS (G0_OPT=0x0 G0_STAT=0x30) ***
  G0..G5_OPT  = [0, 0, 0, 0, 0, 0]
  G0..G5_STAT = [0x30, 0x30, 0x30, 0x30, 0x30, 0x30]
  ```
- **Survives PCIe FLR (`v1.0.0` `U5_POST_FLR`)**: `BOOT0=0xb74000a1 DSOV=0 EN_SW=1 G0_OPT=0x0 G0_STAT=0x30`!
- **Why this did not yet give `6,144 CUDA` in Windows (`Code 43 / CM_PROB_FAILED_POST_START`):** Because the glitch aborts `GFW` cold boot at `GFW_BOOT (0x118234) = 0x0000` (`FB_SIZE_MIB 0x1183A4 = 0x00000000`, no DevInit / GDDR6 training / WPR2). `nvlddmkm.sys` requires `GFW_BOOT = 0x03ff` and initialized VRAM (`FB_SIZE_MIB = 0x2000 = 8192 MiB`) at OS handoff.

---

## 2. Breakthrough #2 — Full 2x2 `SEC2` RISC-V BootROM Truth Table & Exact `NVGI_0` Stage-0 Telemetry (`v1.3.0` -> `v1.5.0`)

Because our glitch leaves `DSOV=0` and `PRIV_SEC_EN=0`, we can snapshot all `1,237` readable `NV_FUSE` registers from `COLD_BIOS` before glitching, unlock `48/48 SM`, restore the security/PKC/version fuses (selectively keeping or restoring the 6 `*_DEBUG_DIS` fuses `0x82063C/640/644/6FC/74C/B98` mapped via `Aubrey3281/90hx-vfi`'s `ga102_fuse_map.json`), restore `PMC_ENABLE` / `PMC_DEVICE_ENABLE0`, and replay the GPU's own signed SPI Stage-0 IFR (`NVGI #0 @ SPI 0x0000` or `NVGI #1 @ SPI 0x2000`) onto `SEC2` RISC-V without power-cycling!

### Verified 2x2 `SEC2` RISC-V BootROM Truth Table (`v1.4.0` + `v1.5.0`)

| `SEC2_HWCFG2` Mode (`*_DEBUG_DIS`) | SPI Stage-0 Image | `SEC2` `BR_RETCODE (0x84165C)` | Decoded Meaning (`dev_riscv_pri.h`) | `48/48 SM` (`G0_STAT`) |
|---|---|---|---|---|
| **DBG (`0x67ff`, 6 dbg fuses kept `0`)** | **`NVGI_0 @ SPI 0x0000`** (`total=0x19c0`, 31 cmds) | **`0x0003ff37`** | **`RESULT=3 (PASS), PHASE=0x0D (CONFIGURE_FMC_ENV), SYNDROME=0x3FF (OK), INFO=0x0003`** — signed NVIDIA FMC **EXECUTED!** | **`0x30` (48 SM intact!)** |
| **PROD (`0x67f7`, all fuses restored)** | **`NVGI_1 @ SPI 0x2000`** (`total=0x19b4`, 30 cmds) | `0x0000cc1e` | `RESULT=2 (FAIL), PHASE=0x07 (SANITIZE_MANIFEST), SYNDROME=0xCC (MANIFEST_UCODE_ID_ERROR)` | `0x30` |
| **PROD (`0x67f7`)** | **`NVGI_0 @ SPI 0x0000`** | `0x0000cb16` (or `0x0000cc1e` @ PRIV0) | `PHASE=0x05, SYNDROME=0xCB (SIGNATURE_ERROR)` | `0x30` |
| **DBG (`0x67ff`)** | **`NVGI_1 @ SPI 0x2000`** | `0x0000cb16` | `PHASE=0x05, SYNDROME=0xCB (SIGNATURE_ERROR)` | `0x30` |

### Exact Stage-0 `NVGI_0` Exit Code & Telemetry vs. `COLD_BIOS` (`v1.5.0`)
Once `NVGI_0` passed `SEC2` BootROM (`0x0003ff37`) and actually executed on `SEC2` RISC-V (identical in both `PRIV_SEC_EN=1` and `PRIV_SEC_EN=0`):
- **`AON_SCRATCH[0x8388]`** transitioned **`0x00044b8f -> 0x00040b8f`** (exact match to `COLD_BIOS`!).
- **`PBUS_SW_SCRATCH[25]` (`0x0000_1464`)** recorded **`0x0011140b`** — compared to **`COLD_BIOS = 0x00140000`** (`0x14` = Stage-0 complete, error `0x0000`).
- `NVGI_0` halted **3 steps before `0x14`** with error **`0x140b`** — BEFORE configuring `E218` (`0x08770092`) or booting `GSP` Falcon!
- `RFRD @ SPI 0x5000` was confirmed 100% readable in glitch state:
  ```text
  [S4] RFRD_SPI_PROBE(0x5000): E208=0x00005001 PROM=0x44524652:0x00280003:0x00009200
  ```
- Also discovered and fixed a subtle fuse trap: **`0x820164` (`OPT_SECURE_PMGR_ROM_WR_SECURE`)** locks `E208`/`E218` once restored to `1`, so it must be deferred until after reading `NV_PROM` and setting `E208=1, E218=0x08770092`.

---

## 3. Closed / Ruled-Out Blocker — `SCPM_CTRL` / `POD_CTRL` Are Hardware-Latched (`v2.0.1`)

Because our glitch sets `SCPM_MON (0x825898) = 0x1`, `POD_MON (0x8258A0) = 0x0400aa00`, and `SEC_MON (0x825800) = 0x6`, we tested whether unlocking `NV_FUSE_SECURITY_MONITOR_PRIV_LEVEL_MASK (0x823B1C)` during `PRIV_SEC_EN=0` allows clearing `SCPM_CTRL`/`POD_CTRL`:
- `0x823B1C` **did** unlock (`0xffffff8f -> 0xffffffff`).
- However, writing `SCPM_CTRL (0x825894)` and `POD_CTRL (0x82589C)` had **zero effect** (`0x30000711 -> 0x30000711`, `0x0 -> 0x0`, `SEC_MON` stayed `0x6`).
- **Conclusion:** Samsung 8N `SCPM`/`POD` trip state (`SEC_MON = 0x6`) is hardware-latched until full POR — which is the strongest candidate explanation for Stage-0 `NVGI_0` stopping at `PBUS_SW_SCRATCH[25] = 0x0011140b` (and/or `NVGI_1` rejecting manifest/ucode version `0x0000cc1e`).

---

## 4. Current Frontier — Bypassing Stage-0 `NVGI` via Direct `GSP` Falcon `FWSEC` Launch (`v2.0.1` -> `v2.2.0`)

Parsing `RFRD @ SPI 0x5000` and the VBIOS `BIT 'p'` (`FALCON_DATA` / `PMU_LOOKUP_TABLE @ SPI 0x8774F`) in `GA104_(2).rom` proves that **`RFRD` points directly to the two `GSP` Falcon V3 `FWSEC` binaries**:
```text
SPI 0x005000 (RFRD): 44524652 00280003 00009200 0007e600 000c1000 00031000 ffffffff 00005200 0001dc00 0002c9ac
  -> PCI ROM base  = 0x009200 (len 0x7e600 -> ends 0x87800)
  -> RFRD +0x20    = 0x01dc00 -> SPI 0x26E00 = FWSEC-DEBUG (app=0x45, tgt=0x07 GSP, V3 hdr=0x4AC, imem=0xE100, dmem=0x800, eng=0x400, uid=9, pkc=0x5A4, 3/3 RSA-3K sigs)
  -> RFRD +0x24    = 0x02c9ac -> SPI 0x35BAC = FWSEC-PROD  (app=0x85, tgt=0x07 GSP, identical layout, sig[1..2] non-zero)
  -> DMAP @ 0x560: ver=3, init_cmd=0x00 (default GFW boot), cmd_mask0=0x00044000 (bits 0x0E, 0x12)
  -> Live fuse NV_FUSE_OPT_FPF_GSP_UCODE9_VERSION (0x8241E0) = 0x3 -> sig_idx = 2/3 (both DBG & PROD sig[2] non-zero!)
```

### What Happened in `v2.0.1` & `v2.1.0` — and the Exact `DMACTL` Bug Fixed in `v2.2.0`
1. **`v2.0.1`:** PIO loaded `FWSEC` into `GSP` IMEM (`IMEMC.SECURE=1`) & DMEM, read back **`IMEM[0] = 0xdead5ec1`** (Falcon's hardware read-mask confirming `SECURE=1` IMEM blocks were written!) and exact `DMEM[0] = 0x00100001`, but our check falsely treated `0xdead5ec1` as a failure and fell back to physical DMA (which timed out pre-DevInit).
2. **`v2.1.0`:** Fixed `0xdead5ec1` verification -> **`pio_ok = true` on all 4 stages (`S1..S4`)**, `GSP_RESET_FALCON` matched `COLD_BIOS` (`HWCFG2=0x47ff/47f7, BCR=0x1, CPUCTL=0x10, E208=1, E218=0x08770092`), and fired `CPUCTL = 0x02 (STARTCPU)`.
   - **Result:** `CPUCTL` went `0x00000010 -> 0x00000012` and stayed frozen at **`0x00000012` (`HALTED=1 | STARTCPU=1`)**, `SCTL = 0x00003000` (reset default: `RESET_LVLM_EN | STALLREQ_CLR_EN`, `HSMODE=0`). **GSP never executed instruction 0!**
   - **Root Cause #1 (verified in `open-gpu-kernel-modules` `kflcnDisableCtxReq_TU102`, `nouveau` `gm200_flcn_fw_load`, and Linux `nova-core` `Falcon::dma_reset()`):** `NV_PFALCON_FALCON_DMACTL_REQUIRE_CTX` (`0x11010C` bit 0) resets to **`1`**! When `REQUIRE_CTX == 1` and no context is bound, hardware **permanently stalls `STARTCPU` (`CPUCTL = 0x12`)** even for PIO-loaded ucodes. In `v2.1.0`, `wr32(0x11010C, 0)` and `FBIF_CTL |= 0x80` had been accidentally left inside `if !pio_ok`!
   - **Root Cause #2 (`S1B/S1C/S4B/S4C` `bad V3 hdr`):** `S1A/S4A` wrote `E218 = 0x08770092` (shifting `NV_PROM` by `+0x9200`), and retry stages only reset `E208 = 0` without resetting `E218 = 0x0FFF0000`.
3. **`v2.2.0` (verified on silicon — see Section 6 below):**
   - Unconditionally executes `FBIF_CTL (0x110624) |= 0x80` and `FALCON_DMACTL (0x11010C) = 0` (`REQUIRE_CTX=0`) + `ITFEN/IRQMCLR` before PIO load & `STARTCPU`.
   - Resets `E208=0` & `E218=0x0FFF0000` (plus transparent `spi_base - base_shift` mapping if `E208` is already locked to `1`), enabling clean `0x00 / 0x0E / 0x12` testing across all 4 stages (`S1..S4`).
   - Logs `DMACTL pre->post`, full `BROM` register readback (`PARA/ENG/UID/MOD/BVEC`), `CPUCTL` at `0 us` & `500 us`, `IRQSTAT`, `SCTL`, `MB0/MB1`, `EXCI`, and all non-zero `PBUS_SW_SCRATCH[0..31]`.
   - Keeps the verified **Zero-Code-43 `SAFE_STOCK` auto-recovery** (`GFW=0x03ff, FB=0x2000 / 8192 MiB, Gen4 x8, ReBAR 8 GiB`).

---

## 5. Open Technical Questions for the Community

1. **Decoding Stage-0 `PBUS_SW_SCRATCH[25] = 0x0011140b`:** In `COLD_BIOS`, `SCRATCH[25]` finishes at `0x00140000`. In our glitch state with `DBGMODE` + `NVGI_0`, `SEC2` BROM passes (`0x0003ff37`), `NVGI_0` runs and writes `AON[0x8388] = 0x00040b8f`, then stops at `0x0011140b`. Has anyone reversed the GA102/GA104 Stage-0 `NVGI` FMC step table (`0x11` + error `0x140b`) — specifically whether `0x140b` is a `SEC_MON (0x825800) != 0` / `SCPM` check, a `KFUSE` check, or a missing pre-boot register?
2. **Why `NVGI_1 @ SPI 0x2000` returns `0x0000cc1e` (`MANIFEST_UCODE_ID_ERROR`) in `PROD` mode:** Even with all diffing `NV_FUSE` registers restored (`40/42` matched, `HWCFG2=0x67f7`, `SEC2_UCODE` FPF versions identical to `COLD_BIOS`), `NVGI_1` fails `PHASE 0x07 SANITIZE_MANIFEST` with `0xCC` while `NVGI_0` in `DBG` mode passes `0x0003ff37`. Is `NVGI_1` loaded with a different manifest offset or hardware-gated on `SEC_MON == 0` / `KFUSE_KEYSET`?
3. **Does `GSP` Falcon HS BootROM (`MOD_SEL = RSA3K`) accept PIO-loaded `IMEMC.SECURE=1` blocks on GA102/GA104 once `DMACTL.REQUIRE_CTX=0`?** `v2.2.0` will answer this directly on real silicon on the very next boot!
4. **If `FWSEC` (`app=0x45/0x85`) on `GSP` also checks `SEC_MON` (`0x825800 = 0x6`),** can a gentler timing window on `P1PE`/`P1RE` (or PCIe `PERST#` without full `P1PE` rail drop) hit `DSOV=0` *without* tripping `SCPM_MON=1` (`SEC_MON=0`)?
---

## 6. `v2.2.0` Real-Silicon Breakthrough — First Live PL3 (`HSMODE`) `GSP` `FWSEC` Execution via PIO with `48/48 SM` Intact!

Raw verbatim dump: [`dumps/ga104m_24a0_preos_dump_v2.2.0_gsp_fwsec_hsmode_pass.txt`](../dumps/ga104m_24a0_preos_dump_v2.2.0_gsp_fwsec_hsmode_pass.txt)

Applying the `FALCON_DMACTL (0x11010C) = 0` (`REQUIRE_CTX = 0`) + `FBIF_CTL (0x110624) |= 0x80` + `E218` reset fixes in **`v2.2.0`** immediately unblocked `GSP` Falcon across **all 12 runs (`S1A..S4C`)**:

```text
[S1A_GSP_DBG_C00] GSP_RESET_FALCON: scrub=true HWCFG2=0x000047ff BCR=0x00000001 CPUCTL=0x00000010 DMACTL=0x1->0x0 FBIF=0x110->0x190 E208=0x00000001 E218=0x08770092
[S1A_GSP_DBG_C00] GSP_PIO_LOAD: IMEM[0]=0xdead5ec1(sec_ok=true) DMEM[0]=0x00100001(want=0x00100001) pio_ok=true
[S1A_GSP_DBG_C00] GSP_FWSEC_LAUNCHED: CPUCTL 0x00000010->0x00000000->500us:0x00000000 BROM_RB(PARA=0x5a4 ENG=0x400 UID=0x9 MOD=0x1 BVEC=0x0) HWCFG2=0x000047ff PRIV_SEC_EN=0 G0_STAT=0x30
[S1A_GSP_DBG_C00] GSP_FWSEC_POST (gfw_ok=false saw_run=true ms=400): GFW=0x0000 FB=0x00000000 CPUCTL=0x00000010 DMACTL=0x00000080 IRQ=0x00000010 SCTL=0x00003002 DBG=0xda550000 MB0=0x00000000 MB1=0x00000000 EXCI=0x00900000 SCR[14/21/25]=0x00000000/0x000000ba/0x00000000 G0_STAT=0x30
[S1A_GSP_DBG_C00] GSP_PBUS_SCRATCH_NZ: [05]=0x00008000 [21]=0x000000ba
```

### Exact `v2.2.0` Real-Silicon Matrix (`S1..S4`, 12/12 PL3 `HSMODE` Authenticated!)

| Stage | Image (`SPI`) | Mode & `PRIV` | `cmd` | `CPUCTL` / `SCTL` / `DMACTL` / `DBG` | Live Scratch Writes | `48/48 SM` (`G0_STAT`) |
|---|---|---|---|---|---|---|
| **`S1A` / `S2A`** | `FWSEC-DEBUG` (`0x26E00`) | DBG (`0x47ff`), `PRIV=0` & `PRIV=1` | `0x00` | `0x10->0x00->0x10` · **`SCTL=0x3002 (HSMODE)`** · **`DMACTL=0x80 (SECURE_STAT)`** · **`DBG=0xda550000`** · `EXCI=0x00900000` | **`SCR[05]=0x00008000`** (exact match to `COLD_BIOS`!), **`SCR[21] (0x1454) = 0x000000ba`**, **`BSI[0x80fc] = 0x00100000`** (`PRIV=0`) | **`0x30` intact** |
| **`S1B/C` / `S2B/C`** | `FWSEC-DEBUG` (`0x26E00`) | DBG (`0x47ff`), `PRIV=0` & `PRIV=1` | `0x0e` / `0x12` | Same `SCTL=0x3002 (HSMODE)` · `DBG=0xda550000` | **`SCR[05]=0x00268000`**, **`SCR[35]=0x00260000`**, **`SCR[21]=0x000000ba`** (`0x26` in bits `23:16` = unpopulated `cmd_in` struct error) | **`0x30` intact** |
| **`S3A..C` / `S4A..C`** | `FWSEC-PROD` (`0x35BAC`) | PROD (`0x47f7`), `PRIV=1` & `PRIV=0` | `0x00` / `0x0e` / `0x12` | Same **`SCTL=0x3002 (HSMODE)`** · **`DMACTL=0x80`** · **`DBG=0xda550000`** · `EXCI=0x00900000` | **`nz=0`** (`PBUS_SCRATCH` & `BSI_SCRATCH` untouched — early bail right after HSMODE entry!) | **`0x30` intact** |
| **`ANTI_C43`** | Stock recovery | Clean POR | — | `SAFE_STOCK=true` | `GFW=0x03ff`, `FB=0x00002000 (8192 MiB)`, `Gen4 x8`, `ReBAR 8 GiB` | Clean Windows boot (0 Code 43) |

### Key Conclusions from `v2.2.0`
1. **GA104 Falcon HS BootROM (`MOD_SEL = RSA3K`) 100% accepts BAR0 PIO-loaded `IMEMC.SECURE=1` images** once `DMACTL.REQUIRE_CTX = 0` — zero sysmem DMA required! Both `FWSEC-DEBUG` and `FWSEC-PROD` passed full RSA-3K authentication (`SCTL = 0x00003002 HSMODE_TRUE`, `DMACTL = 0x00000080 SECURE_STAT`, `DBG = 0xda550000`, `EXCI = 0x00900000`).
2. **`FWSEC-DEBUG` actually ran deep into its own PL3 code with `48/48 SM` (`G0_STAT = 0x30`) preserved**, setting `PBUS_SW_SCRATCH[05] = 0x00008000` (identical to `COLD_BIOS`!) and `BSI_SCRATCH15 (0x80fc) = 0x00100000` (bit 20 of `COLD_BIOS = 0x201001bf`), before exiting cleanly with **`PBUS_SW_SCRATCH[21] (0x1454, NV_VBIOS_FWSECLIC_SCRATCH_INDEX_15) = 0x000000ba`**.
3. **New Sharpest Question for the Community:** What specific check triggers **`FWSECLIC` error `0x00BA`** in `PBUS_SW_SCRATCH[21] (0x1454)` inside `FWSEC-DEBUG` (`cmd = 0x00`), AND why did `FWSEC-PROD` bail even earlier (`nz=0` scratch writes despite `SCTL=0x3002, DBG=0xda550000`)? Likely candidates:
   - Missing `DSOV = 1` (both `S3`/`S4` still had `DSOV = 0` — `FWSEC-PROD` may bail immediately if `DSOV == 0` or `SEC_MON == 6`!),
   - Missing `FWSECLIC_READ_VBIOS_DESC` (`ver=1, size=24, flags=2`) in `cmd_in_buffer @ DMEM 0x7c0` (explaining `0x26` on `cmd=0x0e/0x12`),
   - Or missing pre-GSP handoff scratch registers normally set by Stage-0 `NVGI` (`PBUS_SW_SCRATCH[25] = 0x00140000`, `AON[0x8388] = 0x00040b8f`, `GFW_BOOT` progress bits) / `SEC_MON = 0x6` check!

---

## 7. REA Binary Analysis (`nvlddmkm.sys`, `gsp_ga10x.bin`, `GA104_(2).rom`) & `v2.3.0` Exact `FWSEC-SB` Protocol

Following `v2.2.0`, we analyzed the local Windows driver **`nvlddmkm.sys`**, **`gsp_ga10x.bin`**, and the exact **`GA104_(2).rom`** VBIOS binary via REA + x86-64 disassembly (`objdump`) and uncovered the **exact missing `FWSEC-SB` launch contract**:

1. **Exact `FWSEC-SB` command (`nvlddmkm.sys @ 0x140a54cf0`, `kgspExecuteFwsecSb`):**
   - `nvlddmkm.sys` boots `GFW_BOOT` via **`DMAP.init_cmd = 0x19` (`FWSEC-SB`)** — NOT `0x00`, `0x0e`, or `0x12`.
2. **Exact 24-byte `FWSECLIC_READ_VBIOS_DESC` at `DMEM 0x7c0` (`0x140a55432..0x140a5545b` & `0x140a57310`):**
   - `0x140a57310` locates `IF[0]` (`id == 4`, `DMAP @ 0x560`), writes `init_cmd` (`0x19`) at `[DMAP + 0x2c]` (`0x58c`), checks `[DMAP + 0x0c]` (`cmd_in_sz = 0x40 >= 0x18`), and copies the 24-byte descriptor into `dmem + [DMAP + 0x08]` (`0x7c0`):
     ```text
     FWSECLIC_READ_VBIOS_DESC @ DMEM 0x7c0:
       +0x00 version        = 1
       +0x04 size           = 24 (0x18)
       +0x08 gfwImageOffset = 0 (u64)
       +0x10 gfwImageSize   = 0 (u32)
       +0x14 flags          = 2 (NV_PROM @ BAR0 + 0x300000)
     ```
   - Byte inspection of `GA104_(2).rom` confirmed `DMEM 0x7c0..0x7df` is **all zeros** in both `FWSEC-DEBUG (0x26E00)` and `FWSEC-PROD (0x35BAC)` (while `IF[1]` `id == 5 @ 0x7ac` is already pre-populated with `{0x00100001, 0x9}` for GSP).
   - Entropy scan of `GA104_(2).rom` confirmed plaintext Falcon modules `app01_pmu` (`0x1e654`, DevInit), `app07_tgt6` (`0x44958`, FBFLCN), and `app08_pmu` (`0x5ec34`, PreOS) fetched via `NV_PROM` (`flags = 2`).
3. **Exact `FWSEC-SB` Post-Execution Verifier & Code 43 Trigger (`0x140a54b0e..0x140a54ba2`, `0x140285770..0x1402857ed`):**
   - Immediately after `cmd = 0x19`, `nvlddmkm.sys` checks:
     1. `GFW_PLM (0x118128)` bit 0 == `1`,
     2. **`GFW_BOOT (0x118234) & 0xFF == 0xFF` (`0x03FF`)**,
     3. **`PBUS_SW_SCRATCH[21] (0x1454) & 0xFFFF == 0x0000`**!
   - If `(GFW_BOOT & 0xFF) != 0xFF`, `kgspWaitForGfwBootOk` (`0x140285770`) returns `0x55` (`NV_ERR_SECURE_BOOT_FAILED` -> Windows Code 43).
   - `nvlddmkm.sys @ 0x140286226` (`test al, 0x2`) and `gsp_ga10x.bin @ 0x0e7b9d0` also map bit 1 of our observed `SEC_MON (0x825800) = 0x6` directly to `SEC_FAULT: _FUSE_SCPM`.
4. **`v2.3.0` Implementation (tested on silicon — see Section 8 below):**
   - Patches `DMAP.init_cmd = 0x19` + exact 24-byte `FWSECLIC_READ_VBIOS_DESC {1, 24, 0, 0, 0, 2}` into `DMEM 0x7c0`.
   - Clears `SCR[05/14/21/35]` before every `STARTCPU` so every sub-run yields unambiguous error telemetry.
   - Locks `DSOV (0x820084) = 1` strictly **before** `RDIS`, `FUSE_PLM (0xFFFFFF8F)`, and `PRIV_SEC_EN = 1` on dedicated fresh glitch shots (`S2`, `S3`), preventing PLM lock from silently dropping `DSOV = 1`.
   - 5-stage matrix (`S1`: `FWSEC-DEBUG PRIV=0 DSOV=0/1`; `S2`: `FWSEC-DEBUG PRIV=1 DSOV=1`; `S3`: `FWSEC-PROD 100% stock prod fuses + 48 SM PRIV=1 DSOV=1`; `S4`: `FWSEC-PROD PRIV=1 DSOV=0`; `S5`: `FWSEC-PROD PRIV=0 + Stage-0 handoff seed AON[0x8388]/SCR[25] DSOV=0/1`) + Zero-Code-43 `SAFE_STOCK` auto-recovery.

---

## 8. `v2.3.0` Silicon Results, `open-gpu-kernel-modules` / Nouveau Cross-Verification & `v2.3.1` Fixes

Raw verbatim dump: [`dumps/ga104m_24a0_preos_dump_v2.3.0_fwsec_prod_sb19.txt`](../dumps/ga104m_24a0_preos_dump_v2.3.0_fwsec_prod_sb19.txt)

1. **Cross-Verified Against Official NVIDIA & Linux Sources:** Comparing our `launch_gsp_fwsec_direct` against `NVIDIA/open-gpu-kernel-modules` (`src/nvidia/src/kernel/gpu/vbios/arch/turing/kern_vbios_tu102.c`) and Linux Nouveau (`drivers/gpu/drm/nouveau/nvkm/subdev/gsp/fwsec.c`, `ga102.c`, `falcon/ga102.c`, `falcon/gm200.c`) confirmed **100% bit-for-bit parity**:
   - `FALCON_APPLICATION_INTERFACE_DMEM_MAPPER_V3_CMD_SB = 0x19`, `CMD_FRTS = 0x15`
   - `FWSECLIC_READ_VBIOS_DESC = { 1, 24, 0, 0, 2 }` written into `DMEM 0x7c0`
   - `NV_VBIOS_FWSECLIC_SCRATCH_INDEX_15 = 0x15` (decimal 21 -> `0x1454`, bits `15:0` = `SB_ERR_CODE`), confirming our `v2.2.0` `0x000000ba` is literally `SB_ERR_CODE = 0x00ba`.
   - Exact `BROM` registers (`0x210 = pkc_off`, `0x19c = eng_mask`, `0x198 = ucode_id`, `0x180 = 1`) and `sig_idx = 2/3` (`BIT(fls(0x3))`).
2. **Real-Silicon Findings from `v2.3.0` (`S4` & `S5`):**
   - `hint_t_10 = 3138.0 us` was `~14.5 us` too high (confusing `act = 3135 us` with `req = 3123.5 us`, `11.4 us` GPIO overhead), so `S1`–`S3` missed `DSOV=0` and **`FWSEC-DEBUG` (`S1`/`S2`) with `cmd=0x19 + READ_VBIOS_DESC` never ran in `v2.3.0`**. Once `S4` re-acquired `req = 3123.5 us` (`act = 3134.9 us`), `S5` hit `DSOV=0` on **shot #1**!
   - `FWSEC-PROD (0x35BAC)` (`S4A`, `S5A`, `S5B`) passed RSA-3K `HSMODE` (`SCTL=0x3002`, `DMACTL=0x80`, `DBG=0xda550000`, `EXCI=0x00900000`, `G0_STAT=0x30`) with exact `cmd=0x19 + READ_VBIOS_DESC`, yet still exited silently with **zero** `PBUS`/`BSI`/`AON` scratch writes (`nz=0`), proving `FWSEC-PROD` has a PROD-mode (`HWCFG2=0x47f7`) early bail on `SEC_MON=0x6 (SCPM)` / `DSOV=0` — whereas **`FWSEC-DEBUG (0x26E00)` bypasses that early bail** and executes deep PL3 code.
   - `S5B` also proved **`wr32(0x820084, 1)` does not flip `DSOV` from `0` to `1`** in glitch state (`DSOV` read back `0` even with `PRIV_SEC_EN=0`).
   - `ANTI_CODE43_RECOVERY` passed cleanly again (`SAFE_STOCK=true GFW=0x03ff FB=0x00002000 (8192 MiB)`, `Gen4 x8`, `ReBAR 8 GiB`).
3. **`v2.3.2` -> `v2.3.3` Full Audit Hardening, `#169` PRI-Ring Telemetry & Ultra-Short `2/10 ms` Soft-Brownout (`tools/ga104m-preos-diag/`, 0 warnings, 6/6 host unit tests passing, awaiting silicon run):**
   - **Hardware & USB Safety:** Enforced strict `BOARD_GUARD` (`SUBSYS 1458:79AD` + `SBRG 0xFD000000` + `P1PE`/`P1RE` GNVS and polarity `0/0`) at **both** `main()` keyboard dispatch and inner GPIO routines so non-AORUS laptops never even touch BAR/PCIe retrain paths; replaced AMI Aptio V `Fat.efi` `fs.rename()` backup with clean `read + write + flush`.
   - **Complete Pre-`FWSEC` Setup & `#169` PRI-Ring Execution-Depth Telemetry:** Fixed non-contiguous `GPC1..5` `TPC_DEF_OFFS`/`TPC_CP_OFFS`; added dynamic PCIe ReBAR ExtCap (`0x0015`) discovery, full 14 `COLD_BIOS` PLMs, pre-`FWSEC` `SUBSYS`/BARs/PCIe + `PCI MSE | BME (0x0006)` + `FBIF_TRANSCFG(0)=0x15` + `BCR_CTRL.VALID`; added **`FUSE_MISMATCH`** logging to expose the exact `2/41` fuses that refused writes in `v2.3.0`; added **`TELEM_PRI_RING`** (`RING_TPC[0..5]` `0x124054..0x126854`, `BSI_OVR 0x1182ac/b0`, `PLM_D0/DC`, `SE_M3`) directly from `@Unbistrackted`'s `#169` `FWSEC 0x3aeb..0x3d63` static RE, and gated Stage 1 `S1B` so dirty post-`0x3aeb` runs immediately move to a fresh shot for Stage 2.
   - **Fixed Stage 3 Ultra-Short Soft-Brownout (`2 ms / 10 ms`) + Thermal-Ramp `GlitchServo`:** Re-checking `v1.0.0` proved `off_ms = 30/80/300 ms` already trip `SCPM_M=1` at `3191..3215 us` without `DSOV=0` (meaning `v2.3.2`'s `100/200 ms` with `hi=3200 us` was both redundant and below the edge!). Replaced Stage 3 with the genuinely untested ultra-short VRM/capacitor knee (**`off_ms = 2 ms` & `10 ms`**, cross-referenced with `@DanielVfjjj`'s `#567` `AD107GL.EFI v0.5.0`) driven by `SoftBrownoutBracket` (`500..4000 us` auto-expanding `0..5000 us`, `~1.5 us` resolution over 12 shots, early-abort if `GFW=0x03ff` survives without POR).
   - **Testable Core (`src/lib.rs`):** 6/6 passing host unit tests (`cargo test --lib`), including moving `+1.5 us/shot` thermal-ramp + `-55 us` cooldown simulations for `GlitchServo` and 4-edge resolution verification for `SoftBrownoutBracket`.
