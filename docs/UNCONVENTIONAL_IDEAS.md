# Unconventional Software & Semi-Software Research Ideas (Turing & Ampere, Dec 2026)

*Strictly diagnostic / volatile research hypotheses by `@Tamat21` — zero OTP burn (`CMD_WRITE`), zero blind VRM writes.*

---

## 1. Turing (`TU102`/`TU104`/`TU106`/`TU116`): Partial-GPC `[DEF]` Salvage via TPC Bisection
*(Actionable today on `nv-uefi-unlocker v2.3.0-rc7`, extending `#415`)*

- **Observation:** On Turing, NVIDIA frequently marks an entire GPC row `[DEF]` when only **1 of 6 TPCs** inside that GPC had a yield defect.
- **Method:** If `gpc_unlock = GPCx` + `tpc_unlock = all-off-def` hangs or produces Code 43, do **not** abandon the entire GPC:
  1. Keep `gpc_unlock = GPCx` and enable **half** the row via explicit `tpc_unlock` (`GPCx.TPC0,GPCx.TPC1,GPCx.TPC2` vs `GPCx.TPC3,GPCx.TPC4,GPCx.TPC5`).
  2. Bisect the crashing half (`2` → `1` TPC) to isolate the single physically defective TPC.
  3. Keep `gpc_unlock = GPCx` + only the **healthy 4–5 TPCs** enabled, salvaging **+8 to +10 healthy SMs** out of a `[DEF]` GPC.

---

## 2. Ampere (`GA102`/`GA104`): Zero-Solder `PMGR I2C2 (0x00d7a8)` + `L3 GPU-SBR (PR #479)` Sense-Rail Probe
*(Hypothesis for desktop cards with I2C/PMBus VRMs)*

- **Problem (`90hx-vfi` `S1`):** 5,050 NVVDD VFI shots on Samsung 8N GA102 produced 0 CRC perturbations — leaving the true fuse-sense supply rail unproven.
- **Idea:** `PMGR_I2C2_PLM (0x0000d7a8 = 0x8014ffcf)` includes SEC2 in `SOURCE_ENABLE`, and `PR #479`'s **`L3 GPU-SBR` (`0x88700 = 0x20002`)** resets GPU AON and re-runs POR `FUSE_SENSE` without resetting an external VRM's I2C/PMBus `VOUT` register.
- Stepping `VOUT` downward conservatively (strictly per VRM datasheet) across a single `L3 GPU-SBR`, then restoring `VOUT` and inspecting `CRC_STATUS (0x820070)` and `SCPM_MON (0x825898)`, directly tests whether `NVVDD` powers Samsung 8N sense amps with **zero soldering**.

---

## 3. Laptop-Only Zero-Solder PCH GPIO `Early PERST# Release` (`dGPU_PWR_EN` vs `dGPU_PERST#`)
*(Hypothesis for Optimus laptops with direct PCH GPIO pads)*

- On our GIGABYTE AORUS 17 XE4 (`10de:24a0`), dynamic UEFI `GNVS (0x3cd7d000)` proved `P1PE (PWRG = 0x09080000)` and `P1RE (RSTG = 0x09080002)` are direct adjacent Intel Alder Lake-P PCH GPIO pads (`SBRG+0x6d0900`/`0x6d0920`) with zero EC proxy.
- Normal ACPI `_ON` waits `10–50 ms` between `PWRG` and releasing `RSTG`. If the board does not hard-AND `PERST#` with `ALL_GPU_PGOOD`, releasing `RSTG` early on the ramp in a UEFI DXE harness causes POR `FUSE_SENSE` to run while **all rails (`1V8_AON`, `PEX_DVDD`, `NVVDD`)** rise simultaneously — bypassing `S1` rail uncertainty with zero soldering and automatic self-recovery.

---

## 4. `SCPM`/`POD` (`0x825894..a0`), `BSI PGOOD` (`0x118020..2c`) & `PTRIM_GPC` (`0x136ff0`) Multi-Pass Axis
- Our pre-OS `GA104M` dump captured live `SCPM_CTRL = 0x30000711` / `POD_MON = 0x0402ab21` / `BSI_PGOOD_CTRL = 0x1` / `ENABLE = 0x1` / `PTRIM_GPC_PLM = 0x0004ebcf` / `ADC_CAL0 = 0x80000400`.
- Our `nvlddmkm.sys 621.47` RE located an active indexed `WR32` accessor (`0x14099d620`) for `0x118020..0x11802c`.
- Characterizing whether `BSI_PGOOD_ENABLE (0x118028)` and `SCPM` state survive or react across `PR #479`'s `L0`/`L1`/`L3` passes, and whether AON-persistent `PTRIM_GPC` AVFS ADC calibration (`0x136ea4/ea8`) shifts NAFLL operating voltage, are clean, non-destructive research axes for `GA10x`.
