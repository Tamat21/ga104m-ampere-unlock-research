# За пределами Ada, VFI и стока: глубокий аудит Ada / Blackwell / Orin, физика Samsung 8N (EMFI / XTAL / Thermal) и андерграунд-находки 2024–2026 для GA104M (`10de:24a0`)

**Главный вывод:** Ни один программный механизм из Ada Lovelace (`--ovr-race`), Blackwell (`GB20x`), Tegra Orin (`GA10B` `TPC_PG`), Turing (`Cyridd`) или `HULK`/`FRTS`/`InfoROM` не способен разблокировать `OPT`-срез `GPC0.TPC0` (`46 → 48 SM`) на Ampere `GA104M`, а `STAT_NVJPG=1` / `STAT_NVDEC=2` на кристалле оказались аппаратной RTL-заглушкой отсутствующих блоков, а не залоченным кремнием (дополнительно доказано живым pre-OS чтением `CTRL_OPT_NVJPG = 0`, `CTRL_OPT_NVDEC = 0`). При этом форензика провала `90hx-vfi` (`0 / 5 050` попаданий на Samsung 8N) вскрыла два нестандартных направления: **bare-die flip-chip EMFI (`ChipSHOUTER`) + лёгкий андервольт** как единственный физический вектор, одновременно обходящий неизвестную рельсу sense-усилителей Samsung 8N, банки конденсаторов и ноутбучный EC `PGOOD`, — и свежие программные находки декабря 2026 года (**`CFK-Nem0` `NvAPI 0xAD95F5ED` на `GA104M`**, **`geforce-sriov`**, **`open-iov`**, **`hawtmale-oss` `XBARCLK`**).

---

## 1. Аудит бэкпорта: Ada 40-й серии, Blackwell, Tegra Orin (`GA10B`) и `HULK` → `GA104M`

### 1.1 Почему «революция» Ada (`--ovr-race --sync-wpr`) не переносится на `GA104M`

На Ada Lovelace (`AD102`/`103`/`104`/`107`) восстанавливают `+2…+4 SM` строго на плоскости `RECONF` (`[REC]`):

`STATUS_OPT_TPC_GPC[g] = OPT[g] | (RECONF[g] & ~OVR[g]) | CTRL[g] | RTL_absent`

1. **3-фазный «сэндвич» Ada:** в UEFI открывается AON-персистентный `RECONFIG_PLM (0x8200d8) = 0xffffffff` при `OVR = 0`. В ОС выставляют `OVR = mask`, запускают драйвер, ловят `T_gsp` (`0x1fa814/18 == 0x08000800`), сбрасывают `OVR → 0` перед подписанным SEC2 `AHESASC` (`SEC2_MBOX0 = 0x9F`) и возвращают `OVR = mask` через `+1 ms` после блокировки `WPR1`.
2. **Почему на `GA104M` это даёт ноль:** по флот-статистике 35 карт (`PR #375`) и живому pre-OS дампу `GA104M 10de:24a0`, у 100% потребительских Ampere на активных GPC `RECONF = 0`, а все срезы прожжены в `OPT_TPC_GPCn_DISABLE (0x820760+4g)`.
3. **На самой Ada `OPT`-срезы (`[OFF]`) и целые GPC закрыты точно так же намертво** (`#414` RTX 4070 SUPER `GPC0.TPC0`, `#369` RTX 4090 `GPC0.TPC0`, `AD107 28e0` `0x821058 = 1`).

### 1.2 Сводная матрица архитектур

| Вектор / Механизм | Источник | Проверка на Ampere / GA104 | Вердикт для `GA104M` (`10de:24a0`) |
|---|---|---|---|
| **Ada 3-stage `--ovr-race` (`0x820a40`)** | AD10x (`#237`, `#369`, `#414`) | GA104 `2484`, GA102 `2208` (`#169`) | **NO-GO:** `RECONF = 0` → `NO-STATUS-EFFECT`. |
| **Blackwell `GB20x` / `APP08_WRITE_GATE`** | `GB202..206` (`aajax.top` Dec 28) | Аудит `app08` на Ampere/Ada/Blackwell | **NO-GO:** SEC2 BooterLoad удалён (`FSP → GSP BootROM → FMC → GSP-RM`); `APP08_WRITE_GATE` на Ampere закрыт (`Q1=0, Q5=1`) и содержит die-константы, а не floorsweep. |
| **Tegra Orin `GA10B` `TPC_PG` / `PPRIV` / `PGRAPH`** | `OE4T/linux-nvgpu` | Позитивный контроль `0x820838` (`#169`) | **NO-GO:** `CTRL_OPT_TPC_GPC` и BPMP `MRQ_STRAP` строго монотонны (`OR`-only); `PPRIV_MASTER` перечисляет кольца напрямую по аппаратным шинам `NV_FUSE` (`0xbadf13xx`). |
| **Turing Row-0/1 re-sense (`DEBUGCTRL bit5`) & `RESENSE_*`** | TU106 (`Cyridd/cmpunlocker`) | GA104 `2484` / GA102 (`#169`, `#404`, `doors59`) | **NO-GO:** `DEBUGCTRL` имеет маску `0x0001f89d` (`bit5/1/22` не разведены); `0x821058 = 1` блокирует `RESENSE_NORMAL`/`RECORD`; `SW-IFF` = `SRAM_BLOCKED_AT_DSOV1`. |
| **`HULK` / `FRTS` / `InfoROM RPR` / `OpenRM`** | `open-gpu-kernel-modules` + RE `nvlddmkm.sys 621.47` / `gsp_ga10x.bin` | Статический аудит x86-64 + RISC-V64+C | **NO-GO:** `FWSEC`/`FRTS`/драйвер не содержат обхода `OPT_TPC_DISABLE`; `InfoROM RPR` строго disable-only (`CTRL_OPT`). |
| **Разблокировка `STAT_NVJPG=1` / `STAT_NVDEC=2`** | Живой pre-OS дамп `GA104M 10de:24a0` | `OPT=0`, `CTRL_OPT=0`, `STAT=1/2` | **NO-GO (нет кремния):** аппаратная RTL-заглушка отсутствующих блоков (`0 NVJPG`, `1 NVDEC` в GA104). |
| **`0x823xxx` FEAT (Tensor 2× + Quadro OpenGL)** | `nv-uefi-unlocker v2.3.0-rc6+` | `GA104M 249d` / `24a0` (`D#248`) | **РАБОТАЕТ:** `1.8–1.98×` FP16/BF16/TF32 Tensor + `×18–53` Quadro OpenGL (`0x823808 → 0x03900888`). |

---

## 2. Форензика провала `90hx-vfi` (`0 / 5 050` на Samsung 8N vs `14%` на TSMC 7nm)

На `GA100` (TSMC N7, `dalzyu/pico-ga100vfi`) 3-импульсная просадка `NVVDD` до `~320 mV` даёт **14% попаданий в Goldilocks**. На `GA102` (Samsung 8N, `Aubrey3281/90hx-vfi`) провели **5 050 выстрелов по `NVVDD`** (включая статический `base_boot` при `293 mV` и динамические провалы до `210–224 mV`), **276 по `PERST#`**, **150 по `1V8`** (`1.835 → 1.582 V`) и **29 по `PEX_DVDD`** — и получили **`0` попаданий и `0 / 5 000` ошибок CRC** (`CRC_STATUS = 0x4555` не сдвинулся ни разу):

1. **Другой макрос OTP и неподтверждённая рельса sense-усилителей (`S1`):** `GA100` (`512 × 32`, TSMC `TEF07F32X32HD18`, 2 CRC, 8 RIR) vs `GA102/GA104` (`768 × 32`, Samsung 8N, 3 CRC `0x4555`, 0 RIR, `FUSEPS18_CTRL`). Ноль битовых ошибок при `210–293 mV NVVDD` указывает либо на питание sense-усилителей не от `NVVDD` (`1V8_AON` / `PEX_DVDD` / `MSVDD` / BSI LDO), либо на гейтирование BSI `PGOOD`.
2. **VRM `uP9512P` + BSI `PGOOD_CTRL (0x118020) = 0x1` (490 mV NVVDD):** на нашем живом pre-OS дампе `GA104M` подтверждено идентичное `BSI_PGOOD_CTRL=0x1`, `RAW=0x1111`, `ENABLE=0x1`.
3. **Конфликт `PERST#` (`S2`), слабая просадка `1V8` (-14%, буфер сброса `U811`), неподтверждённый `PEX_DVDD` (`R93`).**
4. **Живой аппаратный монитор внутри `NV_FUSE`:** на нашем `GA104M` в pre-OS подтверждены **`SCPM_CTRL (0x825894) = 0x30000711`** (`SCPM_EN=1`, `CONFIG_VALID=1`, `RO_GRAY_COUNT`) и **`POD_MON (0x8258a0) = 0x0402ab21`**.

---

## 3. Нестандартные физические векторы для ноутбучного `GA104M`

1. **#1 по нетестированному потенциалу — Bare-Die Flip-Chip `EMFI` (`ChipSHOUTER`) + лёгкий статический андервольт (+ холод `-20…-40 °C` ITD):** ноутбучный `GA104M` с завода имеет открытый голый кристалл без крышки IHS (`Kühnapfel et al. arXiv:2209.09835`; `Raelize 2023`; `O'Flynn FDTC 2023`; `Ravelet TCHES 2026`). Вихревые токи над `NV_FUSE` одновременно обходят неизвестную рельсу `S1`, банки MLCC и защиту EC `PGOOD`, но требуют `ChipSHOUTER` (500 V / 10–50 ns) и XY-поиска зоны `<0.5 mm²` на `392 mm²` кристалле, плюс реакция `SCPM` не изучена.
2. **#2 — `27 MHz XTAL_IN` Clock-Burst Glitching:** `FUSETIME_PGM2 = 0x10e` (`270` тактов = `10.000 мкс` при `27 MHz`), `FUSETIME_RD1 = 0x00010101`, `FUSETIME_RD2 = 0x1` (**`TWIDTH_RD = 1` = `37.0 ns`**, окно Row 0/1 `~300–400 ns`). Серьёзные барьеры: полоса входа Pierce-осциллятора, self-timed eFuse-макрос, джиттер `PERST#` и `SCPM RO_GRAY_COUNT`.
3. **#3 — Термо-ассист (строго как усилитель):** холод `-20…-40 °C` (FinFET ITD `+30…60 mV Vt`) или нагрев `+90…110 °C` ниже `OVERT`.

---

## 4. Рабочие софтовые разработки декабря 2026 для `GA104M (10de:24a0)`

- **`CFK-Nem0/Legion-RTX3070M-150W-Unlocker`** (30 дек 2026, Китай, на `GA104M`): без прошивки SPI — `Panchovix VIX` + авто-инверсия `romOverride00` + прямой вызов `nvapi64.dll` **`NvAPI_GPU_ClientPowerPoliciesSetStatus (0xAD95F5ED)`** в обход блокировки `nvidia-smi -pl` (`139.64 → 149.99 W`).
- **`hawtmale-oss/nv-tdp-unlocker`** + Linux-порт (29–30 дек 2026): разгон скрытых доменов **`XBARCLK` / L2 / `SYS` / `VID`** (`0xD14B69CF`), соотношения **`GPC→XBAR`** (`0xEF3D20EA`, строго `<= 1.05×`, `MSVDD` не трогать!) и **`thermPol[2]`** (`0x34C0B13D`).
- **`noon-at-cgn/geforce-sriov`** (`10de:24a0` в списке устройств) и **`arthurrasmusson/open-iov` / `luke/open-iov-rs`**: программный vGPU без лицензии + 2× Tensor + Quadro OpenGL.
- **Красные флаги:** ClickFix-малварь в `nv-uefi-unlocker#368` (`iex (irm ...)` → `logsys[.]sbs`) и платные скамы «30→48 SM на Ampere».
