# GA104M (`RTX 3070 Ti Laptop`, `10de:24a0`) — Программный PCH GPIO глитч без пайки, живой волатильный анлок `46 -> 48 SM`, таблица SEC2 BROM, PL3 `HSMODE` на GSP и REA-разбор `FWSEC-SB (0x19)` (`v0.6.0` -> `v2.3.3`)

**Автор:** `@Tamat21`  
**Железо:** GIGABYTE AORUS 17 XE4 (`GA-RX7PXE4`, Intel Core i7-12700H, BIOS `FB0E 03/20/2026`), NVIDIA GeForce RTX 3070 Ti Laptop GPU (`GA104 Rev A1`, `PMC_BOOT_0 = 0xb74000a1`, `10de:24a0`, `SUBSYS 1458:79ad`, `BDF 01:00.0` за `00:01.0 8086:460d`, `VBIOS 94.04.7F.00.45`, сток `46/48 SM / 5888 CUDA`, отключён только `GPC0.TPC0 [OFF]`, `DEF=0`, `CP=0`, `RECONF=0`).  
**Безопасность:** **100% волатильно — без пайки, без внешних VFI/EMFI-плат, без прожига OTP (`CMD_WRITE` / `FUSEWDATA` / `0x82000C` отсутствуют), без записи в SPI Flash.**

---

## Краткий статус: что уже пробито на живом кремнии, а что ещё держит Windows

1. **Прорыв №1 — чисто программный power-glitch без пайки (стабильно бьёт с 1-го выстрела):**
   - На AORUS 17 XE4 оба сигнала управления dGPU (`P1PE = 0xFD6D0900` питание и `P1RE = 0xFD6D0920` `PERST#`) выведены напрямую на GPIO PCH Alder Lake-P с разблокированной записью TX (`PADCFG_LOCK_TX = 0`).
   - Отключение питания на `600 ms` + микросекундная выдержка `cli`+`rdtsc` (`~3125.6 us`) между подачей `P1PE` и снятием `P1RE` стабильно переводит GPU в глитч-состояние **`DSOV=0, PRIV_SEC_EN=0, RDIS=0, CRC=0x4555, PLM_DC=0xffffffff`** (в `v2.1.0` — 3 из 3 попадания с первого выстрела!).
2. **Прорыв №2 — живой волатильный анлок `46 -> 48 SM` (`6 144 CUDA`) на потребительском Ampere:**
   - Запись `EN_SW_OVERRIDE (0x820040) = 1` и `OPT_TPC_GPC0_DISABLE (0x820760) = 0` мгновенно включает отключённый `GPC0.TPC0` прямо в аппаратных статус-регистрах: **`G0..G5 OPT = [0,0,0,0,0,0]`**, **`G0..G5 STAT = [0x30,0x30,0x30,0x30,0x30,0x30]`** (`24/24 TPC = 48/48 SM`), причём состояние **переживает PCIe FLR** (`v1.0.0` `U5_POST_FLR`).
3. **Прорыв №3 — полная 2x2 таблица `SEC2` RISC-V BootROM и успешный запуск подписанного Stage-0 `NVGI_0`:**
   - При восстановлении фьюзов из `COLD_BIOS` с сохранением 6 `*_DEBUG_DIS` фьюзов (`SEC2_HWCFG2 = 0x67ff`, `48/48 SM` сохраняются!) запуск `NVGI_0 @ SPI 0x0000` проходит проверку подписи BootROM: **`BR_RETCODE = 0x0003ff37` (`RESULT=3 PASS, PHASE=0x0D CONFIGURE_FMC_ENV, SYNDROME=0x3FF OK`)**.
   - `NVGI_1 @ SPI 0x2000` в `PROD` (`0x67f7`) падает на `0x0000cc1e` (`PHASE 0x07 SANITIZE_MANIFEST, SYNDROME 0xCC = MANIFEST_UCODE_ID_ERROR`), перекрёстные пары — `0x0000cb16` (`SIGNATURE_ERROR`).
4. **Прорыв №4 — снят точный код останова Stage-0 `NVGI_0` и проверен `RFRD @ SPI 0x5000` (`v1.5.0`):**
   - `NVGI_0` реально выполняется на `SEC2` RISC-V, переводит `AON[0x8388] 0x00044b8f -> 0x00040b8f` (как на холодном старте), но останавливается с кодом **`PBUS_SW_SCRATCH[25] (0x1464) = 0x0011140b`** (на холодном `COLD_BIOS` там `0x00140000`) — за 3 шага до конца Stage-0, до настройки `E218` и запуска `GSP`.
   - `RFRD @ SPI 0x5000` в глитче читается чисто (`0x44524652:0x00280003:0x00009200`) и напрямую указывает на **`FWSEC-DEBUG @ SPI 0x26E00` (`app=0x45`)** и **`FWSEC-PROD @ SPI 0x35BAC` (`app=0x85`)**.
5. **Закрытая гипотеза (`v2.0.1`) — `SCPM_CTRL` / `POD_CTRL` аппаратно защёлкнуты:**
   - Разблокировка `0x823B1C` (`SECURITY_MONITOR_PLM`) прошла (`0xffffff8f -> 0xffffffff`), но `SCPM_CTRL (0x825894)` и `POD_CTRL (0x82589C)` не меняются (`0x30000711`, `0x0`), а `SEC_MON (0x825800)` остаётся `0x6` (`SCPM_MON = 1`, `POD_MON = 0x0400aa00`). Именно эта защёлка — главный подозреваемый для ошибки `0x0011140b` внутри Stage-0 `NVGI_0`.
6. **Прорыв №5 — прямой обход Stage-0 через запуск `FWSEC` на `GSP` Falcon + проверенная защита от Кода 43 (`v2.0.1` -> `v2.2.0`):**
   - В `v2.1.0` подтверждена чистая PIO-загрузка `FWSEC-DEBUG` и `FWSEC-PROD` прямо в `GSP` (`IMEM[0]=0xdead5ec1` SECURE + `DMEM[0]=0x00100001`, `pio_ok=true`), а также **100% рабочая авто-страховка от Кода 43** (`ANTI_CODE43_RECOVERY: SAFE_STOCK=true GFW=0x03ff FB=0x00002000 (8192 MiB)`, `Gen4 x8`, `ReBAR 8 GiB`).
   - В `v2.1.0` `GSP` залип на `CPUCTL = 0x00000012` (`HALTED=1 | STARTCPU=1`, `SCTL = 0x00003000`) — нашли 100% точную причину: сброс **`FALCON_DMACTL (0x11010C) = 0` (`REQUIRE_CTX=0`)** + `FBIF_CTL |= 0x80` случайно остался только в неиспользованной ветке DMA-fallback (а `REQUIRE_CTX=1` после ресета аппаратно замораживает `STARTCPU`), плюс `E218=0x08770092` сдвигал окно `NV_PROM` на ретраях команд `0x0E`/`0x12`.
   - **Оба бага исправлены и подтверждены на живом кремнии в `v2.2.0`** (см. Прорыв №6 ниже).

---

## Главный оставшийся блокер (над чем работаем сейчас)

После глитча `48/48 SM` уже активны, но холодный `GFW` прерван (`GFW_BOOT = 0x0000`, `FB_SIZE_MIB = 0x00000000`, нет DevInit / тренировки GDDR6 / WPR2). Чтобы `nvlddmkm.sys` в Windows 11 принял `48 SM` без **Code 43 (`CM_PROB_FAILED_POST_START`)**, нужно довести инициализацию до `GFW_BOOT = 0x03ff` и `FB_SIZE_MIB = 0x2000` (`8192 MiB`) без сброса `G0_STAT = 0x30`:
- **Вектор A (текущий тест `v2.2.0`):** прямой запуск `FWSEC-DEBUG (0x26E00)` / `FWSEC-PROD (0x35BAC)` на `GSP` Falcon с `DMACTL=0` и командами `0x00 / 0x0E / 0x12` в обход Stage-0 `NVGI`.
- **Вектор B (если `FWSEC` внутри тоже рубит `SEC_MON = 0x6`):** поиск мягкого окна глитча, открывающего `DSOV=0` без срабатывания `SCPM_MON=1` (`SEC_MON=0`), либо разбор шага `0x11` / ошибки `0x140b` в Stage-0 `NVGI_0`.
---

## Прорыв №6 (`v2.2.0` на живом железе!) — Первый реальный PL3 (`HSMODE`) запуск `FWSEC` на `GSP` Falcon через PIO с сохранением `48/48 SM`!

Сырой дамп: [`dumps/ga104m_24a0_preos_dump_v2.2.0_gsp_fwsec_hsmode_pass.txt`](../dumps/ga104m_24a0_preos_dump_v2.2.0_gsp_fwsec_hsmode_pass.txt)

Сброс `FALCON_DMACTL (0x11010C) = 0` (`REQUIRE_CTX = 0`) + `FBIF_CTL |= 0x80` в **`v2.2.0`** с первого раза разблокировал запуск `GSP` Falcon на всех **12 прогонах (`S1A..S4C`)**:
- **`CPUCTL`:** `0x00000010 -> 0x00000000 (RUNNING) -> 500us: 0x00000000 -> 0x00000010 (чистый HALT)`, `saw_run=true` во всех 12 попытках!
- **Оба образа (`FWSEC-DEBUG @ 0x26E00` и `FWSEC-PROD @ 0x35BAC`) прошли аппаратную проверку RSA-3K BootROM через BAR0 PIO (`IMEMC.SECURE=1`) без sysmem DMA:**
  - **`SCTL = 0x00003002`** (`HSMODE_TRUE` — полноценный Heavy-Secure PL3!),
  - **`DMACTL = 0x00000080`** (`SECURE_STAT = 1`),
  - **`DBG = 0xda550000`** (`PASS`, 1-в-1 как на `COLD_BIOS`!), **`EXCI = 0x00900000`** (1-в-1 как на `COLD_BIOS`!),
  - **`48/48 SM` (`G0_STAT = 0x30`) полностью сохранились после PL3-выполнения `FWSEC`!**
- **`FWSEC-DEBUG` реально отработал в PL3 и записал живые регистры:**
  - `cmd=0x00` (`S1A`/`S2A`): **`PBUS_SW_SCRATCH[05] = 0x00008000`** (1-в-1 с `COLD_BIOS`!), **`BSI_SCRATCH[0x80fc] = 0x00100000`** (бит 20 из `COLD_BIOS = 0x201001bf`), и вышел с точным кодом **`PBUS_SW_SCRATCH[21] (0x1454) = 0x000000ba`** (`NV_VBIOS_FWSECLIC_SCRATCH_INDEX_15`).
  - `cmd=0x0e` / `0x12` (`S1B/C`, `S2B/C`): записал `SCR[05] = 0x00268000` и `SCR[35] = 0x00260000` (ошибка `0x26` из-за пустого буфера `cmd_in @ DMEM 0x7c0`).
- **`FWSEC-PROD` (`S3`/`S4`):** также прошёл RSA-3K (`SCTL = 0x3002`, `DBG = 0xda550000`), но вышел сразу без записей в `SCRATCH` (`nz=0`) — вероятно, проверяет `DSOV == 1` (у нас стояло `DSOV = 0`) или `SEC_MON == 0` прямо на входе.
- **Авто-страховка `ANTI_CODE43_RECOVERY` снова отработала идеально:** `SAFE_STOCK=true GFW=0x03ff FB=0x00002000 (8192 MiB)`, `Gen4 x8`, `ReBAR 8 GiB`, **0 Код 43**.

**Следующий фокус (`v2.3.0`):** расшифровать код **`0x000000ba`** (`SCRATCH[21]`) + проверить подачу `FWSECLIC_READ_VBIOS_DESC` в `DMEM 0x7c0`, восстановление `DSOV=1` перед стартом `FWSEC-PROD`, и предзаполнение `Stage-0` handoff-регистров (`AON[0x8388]`, `SCRATCH[25]`).

---

## Прорыв №7 (REA-анализ `nvlddmkm.sys` + `GA104_(2).rom` → сборка `v2.3.0`)

Дизассемблирование `nvlddmkm.sys`, `gsp_ga10x.bin` и побайтовая проверка `GA104_(2).rom` через REA выявили **точный протокол запуска `FWSEC-SB`**, которого не хватало в `v2.2.0`:
1. **`nvlddmkm.sys @ 0x140a54cf0` (`kgspExecuteFwsecSb`):** драйвер запускает `FWSEC` с **`DMAP.init_cmd = 0x19` (`SB`)**, а не `0x00 / 0x0e / 0x12`.
2. **`nvlddmkm.sys @ 0x140a55432..0x140a5545b` & `0x140a57310`:** патчер `DMAP` (`0x560`) пишет `init_cmd = 0x19` по смещению `+0x2c` (`0x58c`) и копирует 24-байтную структуру **`FWSECLIC_READ_VBIOS_DESC { version=1, size=24, gfwImageOffset=0, gfwImageSize=0, flags=2 (NV_PROM BAR0+0x300000) }`** в `DMEM 0x7c0` (в ROM по адресу `0x7c0` лежат нули!).
3. **`nvlddmkm.sys @ 0x140a54b0e..0x140a54ba2` & `0x140285770`:** после `cmd = 0x19` проверяются `GFW_PLM (0x118128)` bit 0 == `1`, `GFW_BOOT (0x118234) & 0xFF == 0xFF` (`0x03FF`) и `PBUS_SW_SCRATCH[21] (0x1454) & 0xFFFF == 0x0000` (иначе `0x55 NV_ERR_SECURE_BOOT_FAILED` → Windows Code 43). Бит 1 `SEC_MON (0x825800) = 0x6` подтверждён как `SEC_FAULT: _FUSE_SCPM` (`0x140286226`).
4. **Реализация в `v2.3.0` (проверено на железе — см. итоги ниже):**
   - `init_cmd = 0x19` + побайтно точный `FWSECLIC_READ_VBIOS_DESC {1, 24, 0, 0, 0, 2}` в `DMEM 0x7c0`.
   - Закрытие `DSOV (0x820084) = 1` строго **до** `RDIS`, `FUSE_PLM` и `PRIV_SEC_EN = 1` на выделенных свежих глитч-шотах (`S2`, `S3`), плюс сброс `SCR[05/14/21/35]` перед каждым `STARTCPU`.
   - 5-стадийная матрица (`FWSEC-DEBUG PRIV=0/1 DSOV=0/1` + `FWSEC-PROD 100% стоковые PROD-фьюзы + 48 SM DSOV=1/0` + Stage-0 seed) с проверенной авто-страховкой Zero-Code-43.

---

## Итоги прогона `v2.3.0`, полный аудит кода/REA и сборка `v2.3.3`

Сырой дамп `v2.3.0`: [`dumps/ga104m_24a0_preos_dump_v2.3.0_fwsec_prod_sb19.txt`](../dumps/ga104m_24a0_preos_dump_v2.3.0_fwsec_prod_sb19.txt)

1. **100% сверка с исходниками NVIDIA (`kern_vbios_tu102.c`) и Linux Nouveau (`fwsec.c`, `ga102.c`):** подтверждено побайтовое совпадение `CMD_SB = 0x19`, `FWSECLIC_READ_VBIOS_DESC {1, 24, 0, 0, 2}` @ `DMEM 0x7c0`, `NV_VBIOS_FWSECLIC_SCRATCH_INDEX_15` (`0x1454` = `SB_ERR_CODE`), регистров BROM и индекса подписи `sig_idx = 2/3`.
2. **Что показал живой прогон `v2.3.0`:**
   - Из-за `hint_t_10 = 3138.0 us` (`act` вместо `req`, сдвиг `+11.4 us`) стадии `S1–S3` промахнулись мимо окна `DSOV=0`, поэтому **`FWSEC-DEBUG` с `cmd=0x19 + READ_VBIOS_DESC` ещё не запускался**. Как только `S4` поймала `req = 3123.5 us`, `S5` попала с **1-го выстрела**.
   - `FWSEC-PROD (0x35BAC)` (`S4`/`S5`) прошёл RSA-3K (`SCTL=0x3002`, `DBG=0xda550000`) с точным `0x19 + READ_VBIOS_DESC`, но снова тихо вышел с `nz=0` (ранняя PROD-проверка `SEC_MON=0x6 (SCPM)` / `DSOV=0`, а `wr32(0x820084, 1)` в `S5B` оставляет `DSOV=0`), тогда как `FWSEC-DEBUG (0x26E00)` эту проверку обходит.
   - Авто-страховка `SAFE_STOCK=true` (`GFW=0x03ff, FB=8192 MiB`) снова сработала без Кода 43.
3. **Усиление и фиксы в `v2.3.2` -> `v2.3.3` (`tools/ga104m-preos-diag/`, `0` предупреждений, `6/6` юнит-тестов `cargo test --lib`, ждёт прогона на железе):**
   - **Безопасность железа и USB:** жёсткий `BOARD_GUARD` (`SUBSYS 1458:79AD` + `SBRG 0xFD000000` + `P1PE/P1RE` GNVS и полярности `0/0`) теперь блокирует чужие платы и прямо на диспетчере клавиш в `main()`, и внутри GPIO-функций; убран `fs.rename()` на AMI Aptio V `Fat.efi` (бэкап `_prev.txt` через чистый `read + write + flush`).
   - **Полная подготовка `GSP`/`PCI` и новая телеметрия `#169` (`FWSEC 0x3aeb..0x3d63`):** исправлена несмежная карта `GPC1..5` `DEF/CP`; добавлены динамический ReBAR ExtCap (`0x0015`), все **14** `COLD_BIOS` PLM, `SUBSYS` + `PCI MSE | BME (0x0006)` + `FBIF_TRANSCFG(0) = 0x15` + `BCR_CTRL.VALID` ДО запуска `FWSEC`; добавлен лог **`FUSE_MISMATCH`** (покажет точные адреса тех `2/41` фьюзов, которые не записались в `v2.3.0`) и блок **`TELEM_PRI_RING`** (`RING_TPC[0..5] 0x124054..0x126854`, `BSI_OVR 0x1182ac/b0`, `PLM_D0/DC`, `SE_M3`) по разбору `@Unbistrackted` (`#169`), плюс защита Stage 1 от грязного запуска `S1B`, если `S1A` уже дошёл до перелока `PLM_D0/DC` (`0x3aeb`).
   - **Исправленная Stage 3 (ультракороткое колено `2 ms / 10 ms`) + `GlitchServo`:** сверка с нашим же дампом `v1.0.0` показала, что `off_ms = 30/80/300 ms` уже бьют `SCPM_M=1` на `3191..3215 us` без `DSOV=0` (поэтому `100/200 ms` с `hi=3200 us` в `v2.3.2` были бы холостыми). Stage 3 переведена на непроверенное ультракороткое колено VRM (**`off_ms = 2 ms / 10 ms`**, по опыту `#567` `AD107GL.EFI`) через адаптивный `SoftBrownoutBracket` (`500..4000 us`, расширение `0..5000 us`, точность `~1.5 us` за 12 выстрелов, ранний выход при выжившем `GFW=0x03ff`).
   - **Вынесенное тестируемое ядро ([`src/lib.rs`](../tools/ga104m-preos-diag/src/lib.rs)):** **6/6** хост-тестов проверяют `BOARD_GUARD`, несмежную карту `GPC1..5`, патчер `V3/DMAP SB19`, подвижный тепловой дрейф `+1.5 us/shot` + охлаждение `-55 us` в `GlitchServo` и разрешение `SoftBrownoutBracket`.
