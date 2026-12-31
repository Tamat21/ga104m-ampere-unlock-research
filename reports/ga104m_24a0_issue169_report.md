# GA104M (`RTX 3070 Ti Laptop`, `10de:24a0`) — Full Pre-OS UEFI Register & 768-Row Fuse Dump Report

**Reporter:** `@Tamat21`  
**Date:** 2026-12-31  
**Target Thread:** `physicsdolphin/nv-uefi-unlocker#169`

See [`../dumps/ga104m_24a0_preos_dump_v0.2.0.txt`](../dumps/ga104m_24a0_preos_dump_v0.2.0.txt) for the complete unaltered raw dump and run `python tools/decode_fuserows.py dumps/ga104m_24a0_preos_dump_v0.2.0.txt` to reproduce every decoded offset below.

---

## 1. Platform & Silicon Identity

| Field | Value |
|---|---|
| **Laptop / Board** | GIGABYTE AORUS 17 XE4 (`GA-RX7PXE4`), Intel Core i7-12700H (Alder Lake-P) |
| **System BIOS** | `FB0E` (`03/20/2026`, American Megatrends rev `0x00050019`, UEFI 2.8) |
| **GPU** | NVIDIA GeForce RTX 3070 Ti Laptop GPU — `GA104 Rev A1` (`PMC_BOOT_0 = 0xb74000a1`) |
| **PCI / Subsys / BDF** | `10de:24a0`, `SUBSYS 1458:79ad` (`0x79ad1458`), `BDF 01:00.0` behind `00:01.0` (`8086:460d` Gen4 x8) |
| **VBIOS / VRAM** | `94.04.7F.00.45`, 8192 MiB Samsung GDDR6 (256-bit), live ReBAR `8192 MiB` (`size_idx=13`) |
| **Die PDI** | `0x05d2eeeeb78d20b1` (`PDI_LO = 0xb78d20b1`, `PDI_HI = 0x05d2eeee`) |
| **Topology** | `6/6 GPC`, `4/4 FBP`, `8/8 LTC` (`32/32` L2 slices), **`23/24 TPC = 46/48 SM`** — only `GPC0.TPC0 [OFF]` (`DEF=0`, `CP=0`, `RECONF=0`) |

---

## 2. Bit-Exact Appendable-FF Decode (`ROW 0x0ed..0x135`, 73 records)

| Check / Field | Chain & Bit Offset | Physical Row | Decoded Value | Verification |
|---|---|---|---|---|
| **PCI Device ID (positive control)** | **Chain 2, bit `522` (16-bit)** | `0x120..0x121` (`idx 47..48`) | **`0x24a0`** | Exact match to `@iverlord` / `@nvlight` GA104 map |
| **`OPT_GPC_DISABLE` (6-bit)** | **Chain 1, bit `66`** | unblown (`0`) | **`0x00`** | All 6 GPCs active |
| **`OPT_TPC_GPC0_DISABLE` (`GPC0.TPC0`)** | **Chain 1, bit `117`** (`idx 10`, bit 7) | **`ROW 0x11e = 0x04000281`** | **`0x01`** (`chunk11 = 0x080`, Hamming weight = **1 bit**) | **Single blown SKU-binning bit disabling `GPC0.TPC0`** |
| **`OPT_TPC_GPC1..5_DISABLE`** | Chain 1, bits `123..152` | unblown (`0`) | **`0x00`** on all `GPC1..5` | Matches `46/48 SM` |
| **`OPT_TPC_DEFECTIVE` / `DISABLE_CP`** | **Chain 2, bit `358` (36-bit)** | unblown (`0`) | **`0x000000000`** | Zero silicon defects (`DEF=0`, `CP=0`) |
| **Free zeroed FF rows** | `0x136..0x21d` | 232× `0x00000000` | **232 free rows** before `IFF_RECORD (0x21e)` | — |
| **Non-standard entry `ROW 0x0f5`** | `chain=31, idx=0xf` | `0xe92803df` (`data16=0xe928`) | Reserved bits `15:14 = 11` | Single chain-31 entry inside `0x0ed..0x135` |
| **Row 0 / Row 1 control pair** | `ROW 0x000..0x001` | `0x09aabd17` / `0x09aabd17` | Identical bit-for-bit to GA102 CMP 90HX | `DSOV=1`, `0x821058=1` latched at POR |

---

## 3. Complete Stock IFF Op-Stream Decode (`ROW 0x21e..0x23f`, 34 words, 15 ops, 0 errors)

```text
0x21e: WRITE_IMM  0x00122670 <- 0x00000000
0x220: WRITE_IMM  0x00118388 <- 0x00044b8f   (BSI/PGC6 PLM)
0x222: WRITE_IMM  0x0011839c <- 0x00000000
0x224: WRITE_IMM  0x0011838c <- 0x00048b8f   (BSI/PGC6 PLM)
0x226: WRITE_IMM  0x001183a0 <- 0x00000000
0x228: WRITE_IMM  0x0000e208 <- 0x00002001   (PMGR)
0x22a: WRITE_IMM  0x00021068 <- 0x0000ef8f   (factory PLM lock)
0x22c: RMW_MODIFY 0x00137098 = (x & 0x077fffff) | 0x70000000   (PTRIM)
0x22f: WRITE_IMM  0x001370bc <- 0x00000006   (PTRIM)
0x231: RMW_MODIFY 0x00137098 = (x & 0xfeffffff) | 0x01000000   (PTRIM)
0x234: RMW_MODIFY 0x0008c2c0 = (x & 0xff7fdffb) | 0x00802004   (XP3G CYA_0_DISG2)
0x237: RMW_MODIFY 0x0000020c = (x & 0xdffffff3) | 0x2000000c   (PMC)
0x23a: WRITE_IMM  0x00137098 <- 0x71000000   (PTRIM)
0x23c: WRITE_IMM  0x0012267c <- 0x00000040
0x23e: WRITE_IMM  0x000012e0 <- 0x00000001   (matches resting FUSERDATA = 0x00000001)
```

---

## 4. Key Pre-OS Readbacks & Pre-OS vs Windows Diffs

- **`PLMSCAN_FUSE (0x820000..fc)`:** 12 stock PLMs (`0x8200d0..fc`); **`PLMSCAN_RESENSE (0x821000..11c)`:** **0 PLM candidates** (`readable=41`, `badf5040=28`, `badf510c=3` at `0x821088/8c/90`).
- **Samsung 8N Security Monitors:** `SCPM_CTRL (0x825894) = 0x30000711`, `SCPM_MON (0x825898) = 0x0` (`t=0ms` and `t=10ms`), `POD_CTRL = 0x0`, `POD_MON (0x8258a0) = 0x0402ab21`.
- **Media RTL tie-off:** `OPT_NVJPG_DISABLE=0`, `CTRL_OPT_NVJPG (0x82080c)=0`, `STAT_NVJPG=1`; `OPT_NVDEC_DISABLE=0`, `CTRL_OPT_NVDEC (0x820824)=0`, `STAT_NVDEC=2`.
- **BSI / PMGR / `PTRIM_GPC`:** `BSI_PGOOD_CTRL=0x1`, `RAW=0x1111`, `ENABLE=0x1`, `FUSEPS18_CTRL=0x10`, `PGC6_FUSEPS18_PLM=0x0004cb8f`, `PMGR_I2C2_PLM=0x8014ffcf`, `PTRIM_GPC_PLM=0x0004ebcf`, `PTRIM_GPC_ADC_CAL0=0x80000400`.
- **Virgin UEFI vs Windows (`566.36`):** `SEC2_EXCI/CPUCTL = 0xbadf5620` vs `0x20`, `FEAT_SS0 = 0x21612013` vs `0x25612003`, `XVE_PRIV_MISC_1 = 0x20360500` vs `0x20b60500`, `MMU_LOCK = 0x00100000..0x01effff0` vs `0x1ffffff0..0x0`, `BSI_SCRATCH15 = 0x201001bf` vs `0x621001bf`.
- **AORUS 17 XE4 dynamic ACPI `GNVS (0x3cd7d000)`:** `P1PE (PWRG) = 0x09080000` (`P1PP=0`), `P1RE (RSTG) = 0x09080002` (`P1RP=0`).
