# 01 — Hardware reference and unknowns register

One page to find any hardware fact, how far it can be trusted, and what is
still unknown. Register-level detail lives in the documents this page points
to; do not copy tables from them into code comments, cite them.

## 1. Sources and how far to trust them

| Tag | Meaning | Where |
|---|---|---|
| **[DS]** | Stated in the vendor datasheet (ATJ2157 Datasheet V1.2, 2022-04-30, 336 pages). Local text copy: `docs/vendor/atj2157-datasheet-v1.2.txt` (not for redistribution; public source: datasheet4u.com, part ATJ2157). Chapters: PMU, oscillators, CMU, RMU, RTC/watchdog/timers, DMA, SPI, UART, TWI, DAC, ADC, I2S, LCD, PWM, LRADC, GPIO/MFP, pin list, interrupt table, memory map. **No register chapters for SD, USB, NAND, the cache controllers, the memory controller or the hardware engines** | `docs/vendor/` |
| **[HW]** | Exercised on this player by the Rockbox port or a test payload | `/home/tim/Documents/GitHub/yoton/` — `FINDINGS.md`; `ext/rockbox/firmware/export/atj2157.h`; `ext/rockbox/firmware/target/arm/atj2157/**`; `payloads/*.c` |
| **[code]** | Read from vendor or ROM code, never run by us | `docs/hw/system.md`, `audio.md`, `bluetooth.md`, `fm-i2c-imu.md`; `yoton/re/usb_controller.md` |
| **[inferred]** | Deduced; treat as a hypothesis with a test | same documents, marked in place |
| **[unknown]** | Listed in §9 with the test that settles it | |

For every block the datasheet covers, **the datasheet is the primary source**
for register names, fields and reset values; the reverse-engineering reports
then tell which fields the stock firmware actually uses and in what order.
Where the two disagree, test, and record the outcome here. The reports in
`docs/hw/` were written before the datasheet was found: their "[unknown]" and
"[inferred]" marks on documented blocks are superseded by it (first PAC task:
reconcile them, block by block).

Rule: a driver may rely on **[HW]** facts; it may start from **[DS]** and
**[code]** facts but its bring-up image must demonstrate them; it must not depend on an
**[inferred]** fact without running the test first and recording the result
here and in the source document.

Raw material for further reverse engineering (vendor files in
`yoton/re/fw/`, ROM and NOR dumps in `yoton/dumps/`, module/bank layout in
each `docs/hw/*.md` appendix A). Ghidra headless does not run on this host
(needs a full JDK 25); the reports were made with `objdump`/capstone scripts.

## 2. The device

| Item | Value | Trust |
|---|---|---|
| Product | Yoton YM03 clip-on player, 370 mAh Li-ion, microSD slot (no internal storage), 3.5 mm jack, USB | vendor |
| SoC | Actions ATJ2157: Cortex-M4 r0p1 with FPU (single precision), MPU, no cache; boot-ROM id `0x3051` | [HW] |
| Core clock | 48 MHz as left by the ROM; datasheet "up to 288 MHz"; vendor table goes to 300 MHz with core-voltage codes | 48: [HW]; rest [DS]/[code] |
| Interrupts | 64 lines, **4 priority levels** (2 bits) | [DS] |
| RAM | 320 KiB in four blocks (02 §1.1). The datasheet lists 224 KiB RAM + a 32 KiB "HW RAM" + a **32 KiB I-cache and 32 KiB D-cache (4 ways × 8 KiB)**; the measured SRAM2/SRAM3 blocks, which alias in 8 KiB slots, are almost certainly those cache RAMs used as plain memory | [HW] / [DS] |
| ROM | 64 KiB mask ROM at 0; USB recovery ("ADFU") always available | [HW] |
| Flash | 8 MiB SPI NOR, JEDEC `5E 40 17` (Zbit), on SPI0; not memory-mapped; vendor data scrambled, hardware descrambler in the SPI block | [HW] |
| Display | 128 × 128 RGB565, ST7735S-class, 8080 bus on the LCM controller, panel offset x+2 / y+3 with MADCTL `0xC8`, backlight on PWM4 | [HW] |
| Keys | Power (PMU level) + 9 keys on two ADC ladders | [HW] |
| Card | SD0 host, 4-bit, 24 MHz verified; card detect on GPIO18 (config) | [HW] / [code] |
| USB | High-speed device, FOTG210-style core + Actions DMA, IRQ 12 | [HW] |
| Audio out | Internal DAC + headphone amplifier at `0xC0180000`; 8–48 kHz native; 8-bit digital volume per channel, 3-bit amplifier gain | play: [HW]; volume: [code] |
| Audio in | ADC and microphone/FM/line front end at `0xC0181000` | [code] |
| FM | RDA5807-family tuner at I2C `0x10`, 24 MHz reference, analogue output into the headphone mixer | [code] |
| Motion | MiraMEMS DA2xx-family 3-axis accelerometer at I2C `0x27`, polled; **no gyroscope** | [code] |
| I2C | SCL = GPIO24, SDA = GPIO25. The stock firmware bit-bangs them, but the pin list gives these pads the functions **TWI1_CLK / TWI1_DAT**: the hardware controller TWI1 (`0xC0120000`, IRQ 20) can drive the bus | [code] / [DS] |
| Bluetooth | Autonomous transmitter module ("ATS2851") on UART1, analogue audio feed | [code] + RAM dump |
| RTC | SoC block at `0xC0030000`, binary calendar, alarm IRQ 6 | [code] |
| Hardware engines | Datasheet feature list: "FFT/FIR/IIR hardware engine", AES, TRNG, chip unique id, Motion-JPEG decoder, scaler, thermal sensor — **none has a register chapter**. The vendor audio driver holds unused code for the FFT/IIR engine at `0xC0200000` | [DS] feature list; [code] |
| Debug | UART0 TX disabled in the shipped configuration; SWD mappable to GPIO62/63, 55/56 or 16/17 by `0xC01C0000`; pads not located | [code] |

## 3. Memory and SRAM2/3 bring-up

Map: 02-architecture §1.1. After a cold boot through our boot stages SRAM2 and
SRAM3 are **off**. Before any use (first instructions of crt0, as
`crt0-atj2157.S` does) **[HW]**:

```
CMU_CLKEN0 (0xC0001008) |= 0x600            clocks for SRAM2, SRAM3
RMU_RST0   (0xC0000000) : clear 0x600, set 0x600
0xC0040010 = 0x00200000   0xC0040014 = 0x00207FFF      SRAM2 window
0xC0040018 = 0x00300000   0xC004001C = 0x00307FFF      SRAM3 window
0xC0040300 = 0x00200000   0xC0040304 = 0
0xC0040308 = 0x00300000   0xC004030C = 0
```

Also needed after a cold boot before USB or DMA into RAM works **[HW]**
(`atj_rom_usb_clock_setup` in the port): `PMU+0x00` bits 29 then 28,
`0xC0000114 = 0x88` (COREPLL 48 MHz), `CMU_SYSCLK = 0x03000002`,
`CMU_CLKEN0 |= 0x8001`, `0xC0040004 |= 0xFF` (bus-master memory enables).

The memory controller also has **bank-tag registers** (`0xC0040080 + 4n`) with
which the vendor OS maps virtual windows onto SRAM0 and pages on UsageFault
(system.md §10). Orpheus does not use them in the baseline; they are a
possible way to add SRAM0-backed code cache later (U-MEM-1).

## 4. Peripheral blocks

| Block | Base | Clock gate / reset | Reference | Status |
|---|---|---|---|---|
| RMU (resets) | `0xC0000000` | — | system.md §2 | partly [HW] |
| Oscillator / PLLs | `0xC0000100–0x124` | — | system.md §1 | 48 MHz [HW], rest [code] |
| CMU | `0xC0001000` | — | system.md §1–2 | partly [HW] |
| PMU | `0xC0010000` | — | system.md §3 | partly [HW] |
| eFuse controller | `0xC0020000` | CLKEN1 b31 | system.md §5.5 | **read-only for us** |
| RTC, watchdog, timers T0–T3 | `0xC0030000` | CLKEN0/RST0 b24 (timers) | system.md §5 | T0, watchdog [HW] |
| Memory controller | `0xC0040000` | — | system.md §10 | windows [HW] |
| SPI cache controllers (hardware XIP) | `0xC0050000`, `0xC0060000` | datasheet CMU/RMU bits | **no register documentation**; §9 U-XIP-1 | unexplored |
| DMA (10 channels + LCD special channel) | `0xC0070000`, `0xC0071000` | CLKEN0/RST0 b0 | datasheet ch. 5; audio.md §6 | ch 0, 4, 5 [HW] |
| TWI0 / TWI1 | `0xC0110000` / `0xC0120000` | datasheet | datasheet §7.5 | unused by stock |
| Image/video block | `0xC0090000` | CLKEN0/RST0 b12 | system.md §2 | not analysed (U-IMG-1) |
| SPI0 (NOR) | `0xC00A0000` | b6 | system.md §9; `spinor.h`; pager | [HW] |
| UART0 / UART1 | `0xC00D0000` / `0xC00E0000` | b20 / b21 | system.md §7; bluetooth.md §2 | [code] |
| USB | `0xC0140000` | b15 (+RST0 b16), PHY clock `0xC0001100` | usb_controller.md; port driver | [HW] |
| SD0 | `0xC0160000` | b2 | port `sdmmc-yotonym03.c` | [HW] |
| DAC + amplifier + mixer | `0xC0180000` | CLKEN1 b0/2/11, RST1 b0/2 | audio.md §1–2, §4 | playback [HW] |
| ADC + inputs | `0xC0181000` | CLKEN1 (audio.md) | audio.md §3 | [code] |
| I2S TX / RX | `0xC0182000` / `0xC0183000` | — | audio.md §5 | pins taken on this board; unused |
| PWM | `0xC0190000 + 0x100·n` | b25 | port backlight | PWM4 [HW] |
| LCM (8080) | `0xC01A0000` | b13 | port `lcd-yotonym03.c`; system.md §1.5 | PIO [HW], DMA [code] |
| GPIO / MFP | `0xC01C0000` | — | system.md §8; fm-i2c-imu.md §1.1 | partly [HW] |
| DSP accelerator | `0xC0200000` | CLKEN1/RST1 b13, `CMU+0xAC` | audio.md §7.1 | untested |

`atj2157-pac` gets one module per block; every field carries its trust tag in
a doc comment and a pointer to the source section.

## 5. Pins

| GPIO | Use | MFP word / function | Trust |
|---|---|---|---|
| 0–7 | LCD D0–D7 | function 2 | [HW] |
| 8, 10, 11 | LCD RS, RD, WR | function 2 | [HW] |
| 43 | LCD CS | function 2, drive 2 | [HW] |
| 21 | LCD reset | GPIO out | [HW] |
| 22 | Backlight | PWM4 (function `0x10`) or GPIO out low = off | [HW] |
| 12–15 | SPI0 to the NOR | `0x3027` | [HW] |
| 17 | Key ladder 2 → ADC `PMU+0x64` | `0x303B`, with `0xC01C0304 = 0x3001` | [HW] |
| (dedicated) | Key ladder 1 + earphone sense → LRADC1 `PMU+0x50` | — | [HW] / [code] |
| 18 | SD card detect (config); stock UART0 TX option | — | [code] |
| 20 | Bluetooth module enable (high = on) | GPIO out | [code] |
| 24, 25 | I2C SCL, SDA (bit-bang; MFP bit 6 out-enable, bit 7 in-enable) | GPIO | [code] |
| 27, 28, 29, 33 | SD D3, D2, D1, D0 | `0x804` + drive 3 | [HW] |
| 30, 32 | SD CLK (drive 5), CMD | `0x804` | [HW] |
| 31 | Bluetooth GPIO output, held low by the player | GPIO out | [code]; TX gating unverified |
| 38, 39 | UART1 to the Bluetooth module (which is TX: U-BT-1) | `0x302A`; +`0x100` on RX | [code] |
| 48 | UART0 RX (stock config) | — | [code] |
| 62/63, 55/56, 16/17 | SWD options via `0xC01C0000` bits [1:0], enable bit 4 | — | [code] |

GPIO registers: MFP word per pin at `0xC01C0004 + 4·pin` (function [4:0],
out-enable bit 6, in-enable bit 7, drive [14:12]); data out `+0x200`
(set `+0x210`, clear `+0x220`), data in `+0x230`, per 32-pin bank. Note the
port's header names `+0x200` "OUTEN"; vendor use says it is the output latch
(U-GPIO-1).

Keys **[HW]** (idle values LRADC1 ≈ 742, ADC2 ≈ 838): ladder 1: Back ≈ 0,
Next ≈ 125, Vol+ ≈ 245, Vol− ≈ 370; ladder 2: Menu ≈ 0, Prev ≈ 140,
Down ≈ 280, OK ≈ 421, Up ≈ 561. Power: `PMU+0x2C` bit 1 (write 1 to clear the
latch). Earphone present: LRADC1 in 385–591 with no key **[code]** (U-AUD-5).

## 6. Interrupts and DMA

| IRQ | Source | Trust |
|---|---|---|
| 1 | Watchdog (2 Hz / IRQ mode) | [DS] |
| 2, 3, 4, 5 | Timers T0–T3 | [DS]; T0 [HW] |
| 6 | RTC (alarm) | [DS] |
| 7, 8 / 10, 11 | I2S RX0, RX1 / TX0, TX1 | [DS] |
| 12 | USB | [DS], [HW] |
| 13, 14, 15 | SPI0, SPI1, SPI2 | [DS] |
| 16, 17, 18 | NAND, SD card, SDIO | [DS] |
| 19, 20 | TWI0, TWI1 | [DS] |
| 21–24 | UART0–UART3 | [DS] |
| 26–35 | DMA channels 0–9 (5 → 31 [HW]) | [DS] |
| 36 | External interrupt (GPIO) | [DS] |
| 39, 40, 41 | DAC, ADC01, ADC23 | [DS] |
| 42 | LCD | [DS] |
| 48, 50 | "MPU", "SDMA" (as printed; meaning unclear) | [DS] |
| 0, 9, 25, 37, 38, 43–47, 49, 51–63 | none / not connected: candidates for the software-pended RT executor line | [DS] |

Design consequence: the table is from the datasheet; the stock firmware uses
only a few of these lines (it polls keys, SD, UART and the charger), so each
line Orpheus relies on beyond T0, USB and DMA 5 is confirmed in its driver's
bring-up image before the driver depends on it.

DMA channel plan (any channel can serve any device; the mode word selects it):

| Ch | Use | Mode word | Trust |
|---|---|---|---|
| 0 | SPI0 RX → memory: **the pager and NOR driver only** | `0x00200088` | [HW] |
| 1 | Frame buffer → LCM | `0x9600` | [code] |
| 2 | Spare (SPI0 TX for programming if useful) | — | |
| 3 | DSP accelerator (vendor uses 9; device codes `0x1D00` / `0x1D`) | [code] | |
| 4 | SD0 | `0x85` read, `0x8500` write | [HW] |
| 5 | DAC FIFO `0xC018000C` | `0x00148B00` (16-bit stereo) | [HW] |
| 6 | ADC FIFO `0xC0181018` | `0x0014008B` | [code] |
| 7 | Spare | — | |
| 8 | UART1 RX, circular | `0x00200082` | [code] |
| 9 | UART1 TX | `0x00228200` | [code] |

Mode-word fields **[DS]** (datasheet §5.3 `DMAxCTL`): [4:0] source select and
[12:8] destination select (0 memory, 1–4 UART0–3, 5 SDIO, 6 SD/MMC, 8–10
SPI0–2, 0x0B DAC FIFO0 / ADC01, 0x0C DAC FIFO1 / ADC23, 0x0D–0x0E I2S, 0x13–
0x14 TWI0–1, 0x15 PWM, 0x16 LCD, 0x18 NAND), bit 7 / bit 15 source /
destination address constant, bit 16 planar audio layout, bit 17 single
instead of burst-8 transfers, **bit 18 reload** (re-arm and restart when the
count runs out), [21:20] width (0 = 32-bit, 1 = 16-bit, 2 = 8-bit). The
start register's bit 0 clears itself on completion or error; writing 0 aborts.
Channel registers: mode `+0x00`, control `+0x04` (bit 0 start/busy), source
`+0x08`/`+0x0C`, destination `+0x10`/`+0x14`, length `+0x18`, remaining
`+0x1C`. Pending/enable: bit n and bit n + 16.

DMA addresses: SRAM0 and SRAM1 as CPU addresses; SRAM2 at `0x10000000`,
SRAM3 at `0x18000000`.

## 7. Clocks and power in brief

HOSC 24 MHz; a 32.768 kHz oscillator and an internal 32 kHz RC; COREPLL and
DEVPLL = 6 MHz × N. `CMU_SYSCLK` bits [1:0] select 32 kHz / HOSC / COREPLL /
DEVPLL, [5:4] divide by 1–8. Peripheral clocks (SPI0, SD, LCD from DEVPLL or
HOSC; UART and timers from HOSC; audio from the audio PLLs) do **not** follow
the core clock. Detail: system.md §1; datasheet §4.2–4.3.

Core supply: an on-chip buck converter (switchable to LDO mode), 0.7–1.35 V.
`VOUT_CTL` (`PMU+0x00`) bits [4:0] set VDD in run state in 25 mV steps from
0.7 V **[DS]**:

| Code | VDD | Vendor uses it for |
|---|---|---|
| `0x0C` | 1.000 V | everything up to 144 MHz |
| `0x10` | 1.100 V | 156–192 MHz |
| `0x14` | 1.200 V (**reset default**) | 204–228 MHz |
| `0x16` | 1.250 V | 240–276 MHz |
| `0x18` | 1.300 V | 288–300 MHz |

**Ceiling `0x18`** (PWR-5, 2026-11-26): VDD's absolute maximum is 1.35 V
[DS §2.1] and its recommended range 0.9–1.35 V (typ. 1.2 V) [DS §2.2];
codes `0x19`/`0x1A` (1.325/1.35 V) would sit at that limit, and 288 MHz,
the chip's rated maximum ("Up to 288MHz M4F processor Core", [DS §1.2]),
needs no more than `0x18`. Orpheus never writes a code above `0x18` and no
level above 288 MHz (`orpheus_power::clock::VDD_MAX`, a const assertion and
a clamp in the HAL's one writer of `VOUT_CTL[4:0]`; host test
`no_supply_above_1_3_v`).

So the Rockbox port's 48 MHz at the reset default runs the core at 1.2 V where
the stock firmware uses 1.0 V: lowering the code to `0x0C` is the first and
largest power saving, and it is a vendor-used value. Bits [9:5] set VDD for
the S3 standby state (default 0.9 V); [12:10] VCC (3.1 V default), [19:17]
AVCC, bits 28/29 USB supplies.

Power states **[DS]**: `POWER_CTL` (`PMU+0x20`) has `EN_S1` (bit 0, run) and
`EN_S3` (bit 1, standby). The stock firmware only ever powers off (clears
both). **S3 is a documented standby state the stock firmware does not use**;
whether RAM survives it and how the SoC resumes is U-PMU-2. Wake sources
(`WKEN_CTL`, `PMU+0x24`): bit 0 power key long press, bit 1 short press, bit 2
DC5V inserted, bit 3 DC5V removed, **bit 4 RTC alarm**, bit 9 CPU interrupt,
bit 11 WIO1 pin, bit 23 "remote key" on LRADC1; pending flags in the same
positions in `WAKE_PD` (`PMU+0x28`), whose bit 30 is the live DC5V state. The
vendor writes 5 (long press + DC5V in) before power-off.

Power key **[DS]** (`ONOFF_CTL`, `PMU+0x2C`): bit 1 pressed; [8:6] long-press
time (0.125–4 s); [5:4] long-press function (reset / restart) after [3:2]
8/12/16/24 s — a hardware escape from a hung firmware.

Charger **[DS]** (`CHG_CTL`, `PMU+0x10`): current codes 0–7 = 25, 50, 75, 100,
200, 300, 400, 450 mA; the stock firmware uses code 4 = **200 mA** (0.54 C for
the 370 mAh cell) and code 1 = 50 mA below 3.0 V-equivalent; end voltage and
termination fields are documented; `CHG_DET` (`+0x14`) gives phase, current
band and end-of-charge.

Watchdog **[DS]** (`RTC+0x1C`): period codes 0–6 = 0.176, 0.352, 0.703, 1.4,
2.8, 5.6, 11.2 s, code 7 = 10 ms; bit 4 enable; bit 5 selects interrupt
instead of reset; bit 6 interrupt pending.

## 8. Corrections to earlier notes

* `0xC0020000` is the eFuse controller, not battery-backed registers. There
  are no backup registers. Do not write to it. (`payloads/bkflag.c` and the
  "persistent ADFU flag" in FINDINGS §10 act on a latch of eFuse word 3 whose
  persistence is unverified: U-EFUSE-1.)
* "GPIO24/25" in FINDINGS §9 are the I2C pins, not keys.
* The port's comment "no FM tuner on this model" is wrong: the stock firmware
  has a complete RDA5807 driver and the radio in its main menu.
* `GPIO_OUTEN` in the port's header is probably the output data latch.
* audio.md §3.1/§3.3 (ADC_ANA): "b1:0 = 3 for the left converter, b3:2 for
  the right" is the wrong way round. The front-end function at
  B1:0x0D82058C ORs `0xC` (`MIC_MIX_CTL[3:2]`, the datasheet's MICL_EN) for
  its first argument, which the mono-microphone caller sets, and `0x3`
  (MICR_EN) for its second; it also sets the matching FD buffer in
  `ADC_CTL` (left `0x70080`, right `0x7040`). The datasheet's names are
  right (U-AUD-13).
* The strings `WAKE_PD`, `DC5V_ON`, `welcome s4` belong to the vendor's second
  boot stage (NOR `0x200–0x71FF`), which our stage 1 bypasses: its work
  (battery check, DEVPLL, SRAM2/3, pin table) is ours to do.

## 9. Unknowns register

Each entry: what is unknown, why it matters, the test, and the work package
that runs it. Results are written back here (replace the test with the answer
and date) and into the source document. Tests are bring-up images or `xtask
dev poke/peek` sessions; anything needing instruments or the case open is a
**user check** (docs/USER-CHECKS.md).

### CPU, memory, interrupts

| Id | Question | Why | Test | WP |
|---|---|---|---|---|
| U-CPU-1 | ~~NVIC priority bits~~ **Answered [DS]: 4 levels.** Confirm by read-back | Exactly the four levels of 02 §4.1 | Write `0xFF` to an IPR byte, read back (expect `0xC0`) | HAL-1 |
| U-CPU-2 | Does WFI stop the core clock; which sources wake it | Idle power | `payloads/wfitest.c` result; repeat with timer-only wake; idle counter vs wall time | HAL-1 |
| U-IRQ-1 | Interrupt table of §6 is from the datasheet; each line is unproven until used | Interrupt-driven SD, TWI, UART, key wake | Per driver: enable the block's interrupt with the NVIC line masked, cause the event, read `NVIC_ISPR` | each driver |
| U-TMR-1 | Timer **T2** as a periodic interrupt: normal timer mode, `CMU_TIMER2CLK = 1` (CK24M/24), `T2_VAL = period − 1`, `EN \| RELO \| ZIEN`, pending bit write-1-to-clear, NVIC line 4 — [DS] §4.3.3.11, §4.5.5.7–9 only; T0/T1 are [HW] | The profiler's PC sampler (T-8, 07 §5.6) | `cargo xtask dev cmd 'prof pc on 1000'`, 10 s, `prof status`: `seen` ≈ 10,000 and `t` ≈ 10,000 ms; `prof off` | T-8 |
| U-DWT-1 | Does the ATJ2157's Cortex-M4 implement the DWT cycle counter (`DWT_CYCCNT` `0xE0001004`, enabled by `DEMCR.TRCENA` b24 and `DWT_CTRL.CYCCNTENA` b0; `DWT_CTRL.NOCYCCNT` b25 says it is absent) — architecture [ARMv7-M C1.8], not in [DS] | `synth bench` cycles per voice and effect (SYN-3); without it the bench reports µs × the clock (`cyc_ok=0`) | `cargo xtask dev cmd 'synth bench 0'`: `cyc_ok=1` and `cyc` ≈ `us` × `mhz` (`atj2157_hal::cycles`) | SYN-3 — **answered 2026-11-26 [HW]: no counter** — every `synth bench` reply on build `1fda608d` had `cyc_ok=0`; cycles are µs × 144 at the High clock. The load governor (`orpheus_synth::load`) measures render pieces the same way (µs × the current MHz) |
| U-IRQ-2 | Which unconnected NVIC line (0, 9, 25, 37, 38, 43–47 …) can be pended in software for the RT executor | 02 §4.1 | Set its `ISPR` bit, confirm the handler runs and nothing else raises it | HAL-1 |
| U-XIP-1 | **Hardware execute-in-place**: the datasheet says code can run directly from SPI NOR through a 32 KiB 4-way I-cache with an "SPI Cache" controller at `0xC0050000`, but documents no registers; the stock firmware does not use it (it pages in software) | If it can be made to work it replaces the software pager with hardware and removes page-fault latency | **Time-boxed investigation (two sessions), not on the critical path**: dump `0xC0050000–0xC00500FF` and `0xC0060000…` in ROM state and under the stock firmware; look in the datasheet's CMU/RMU chapters for the cache clock/reset bits; search the ROM and the leaked ATJ2127 SDK header (`gl5110.h`, docs/research/rust-ecosystem.md §10) for the block; try enabling it with SRAM2 windows disabled and a known pattern at NOR offset 0x762000. Stop at the first dead end and record what was learned | XIP-1 |
| U-MEM-1 | Bank-tag windows: size, count, usable beside the MPU pager | Extra code cache | system.md T8 | later |
| U-MEM-2 | ~~Can the core **fetch instructions from SRAM3** (`0x300000–0x3FFFFF`, the rodata window) — is SRAM3 on the code bus's instruction side? Not in [DS] (SRAM2/3 are absent from §3.4's map; its §3.3 calls them the "32KB Icache of SPI Nor" and "32KB Dcache of SPI SRAM"). Known: code runs from SRAM2 [HW]; SRAM3 is read as data at the same addresses [HW]; `0x200000–0x3FFFFF` is the Cortex-M4 *Code* region (I-code/D-code buses, not the system bus, so no system-bus fetch penalty applies); an unmapped code-region data read returns `0xE800E800` (FINDINGS §7), the value the bank-tag hardware gives a missing bank's instruction fetch (system.md §10), so one decoder probably serves both [inferred]~~ **Answered [HW] 2026-11-27 (lead, PG-2 build `bdebff77`): yes.** The Authenticator, the update screens and the developer channel's replies ran from the rodata window (journeys `authenticator`, `screen_reader`, the suite 24/26 with two unrelated failures), no fault record, `bounces=0`. Cold code shares SRAM3's 16 lines with the constants: a loop there must not straddle the line of a constant it reads (PG-2b: SHA-256 ran an update at 2.5 KB/s; 02 §3.6) | PG-2 runs cold code there (02 §3.6) | The PG-2 image itself: opening the Authenticator runs cold code (its screen and the OTP code are in the rodata window in the default image); `cargo xtask dev cmd status` `bounces=` counts trampolined loads. If the fetch fails: a fault record with the PC in `0x30xxxx–0x3Fxxxx` (UsageFault or HardFault) and, after three starts, stage 2's fallback to the other slot | PG-2 |
| U-MEM-3 | Wait states of a fetch from SRAM3 against SRAM2 | Speed of cold code | Time a cold and a code-window copy of one loop (`synth bench`-style µs) | later |
| U-MEM-4 | ~~Do SRAM2/3 alias beyond their 1 MiB windows (a larger code window)?~~ **Answered [HW] (FINDINGS §7, `payloads/ramhi.c`)**: `0x400000`, `0x800000`, `0x1000000` and the other probed code-region addresses are unmapped (reads `0xE800E800`, writes vanish, no fault). Whether the window registers `0xC0040010–0x1C` (start/end, written `0x200000`/`0x207FFF`, `0x300000`/`0x307FFF` by the vendor) can move or widen a window is not known: `payloads/memwin.c` rewrote them but its results were not recorded | A second code window | — (not needed after PG-2) | — |
| U-MEM-5 | Does anything use `0x400000–0x7FFFFF`, where PG-4 links the code banks and the MPU now denies every access (02 §3.7)? **Searched 2026-12-25, nothing found.** Datasheet Table 3-2 lists only ROM (`0–0xFFFF`), RAM (`0x100000–0x157FFF`) and I/O (`0xC0000000–0xC020FFFF`) [DS]; the range is unmapped [HW] (U-MEM-4). ROM dump (`yoton/dumps/rom.bin`, 64 KiB): of the constants its PC-relative loads name, 41 lie in the range and no `MOVW`/`MOVT` does. Read in context: `0x626C60` is a value written to the NAND controller (`0xC0150000 + 0x24`), `0x4B4559` the eFuse key, `0x5B8D80` a count of 6,000,000; `0x4000C0`, `0x580050`, `0x6C0060` come from tables decoded as code; the rest lie at `0x87D0–0xA7FF` and `0xFB32` and do not look like addresses (not read one by one) [code]. Orpheus's own sources name the range only for the banks. The MPU does not apply to DMA, and the ROM runs only after a reset (MPU off) or from stage 2, before the pager starts | The bank link addresses | Done: `bankjump` (U-MEM-6) | PG-4 |
| U-MEM-6 | What does the core do at an address the MPU denies when code branches there, and can the handler send it elsewhere? **Answered [HW] 2026-12-25** (`fw/bringup/bankjump`, `1edfe683`, 3 of 3 runs passed with the same counters). An instruction fetch at a denied address (`0x400000–0x7FFFFF`, no memory) raises MemManage with `IACCVIOL` alone in the MemManage status; the stacked PC is the target, the stacked LR the return address the call left, the xPSR has no IT state. The handler may rewrite the stacked PC and LR: the function runs at the new address and its return goes to the new LR. This holds for `BLX`, `BL`, tail calls, `BX LR`, `POP {pc}`, `POP.W {.., pc}`, a call or return that ends an IT block, floating-point arguments (extended frame), and nested through thread mode and interrupt levels 3, 2 and 1 (130,000 changes of bank, 0 wrong results). Time at 48 MHz, loop included, with the handler of that commit: near call 0.23 µs, one such fault and return 6.6 µs. `MMFAR` reads its own address (`0xE000ED34`) once `MMARVALID` is cleared: read it before clearing `CFSR` . **Second image, `896932bd`, 2 of 2 runs passed:** at every clock level a call by link address into the current bank takes about 340 cycles (14.0 µs at 24 MHz, 7.0 at 48, 3.5 at 96, 2.3 at 144, 1.2 at 288) and a change of bank and back about 2,300 (96.1, 48.1, 24.0, 16.0, 8.0 µs), line loads left out. Three images that end in such a fault on purpose left the record expected: a data access to a bank `cfsr=0x82` with the address in `MMFAR`, a gate out of turn and a bank that does not exist `cfsr=0x1` with the target as PC | Code banks (02 §3.7); the fault record | `cargo xtask dev ram bringup-bankjump --test …`; `--expect-fault` for the three faults | PG-4 |
| U-DWT-2 | ~~Does the DWT have **comparators** (`DWT_CTRL.NUMCOMP` `0xE0001000[31:28]`) and does a write watchpoint (`FUNCTION0` = 6, `MASK0` = 8) raise DebugMonitor with `DEMCR.MON_EN`? U-DWT-1 found no cycle counter~~ **Answered [HW] 2026-11-27 (lead, PG-2 build `bdebff77`): it has at least one comparator** — the start-up log says `fw: stack guard: DWT watchpoint and canary` (`NUMCOMP` ≥ 1). Not yet seen: the watchpoint firing (a stack overflow into the guard; the canary check before each watchdog feed covers it either way) | The paged image's stack guard (MPU region 7 is SRAM3's RAM half since PG-2): a watchpoint on the guard's 256 bytes, else the canary alone | Start-up log line `fw: stack guard: DWT watchpoint and canary` or `… canary` (`cargo xtask dev results`, the log ring) | PG-2 |
| U-EFUSE-1 | Is the word-3 latch volatile | Safety of existing tools | system.md T7 (read only) | T-2 |
| U-GPIO-1 | Is `0xC01C0200` the output data latch (vendor use, datasheet GPIO chapter) rather than an output enable (name in the port's header) | Correct GPIO driver | Read datasheet §10; toggle a spare pin and read it back | HAL-1 |

### Clocks and power

| Id | Question | Why | Test | WP |
|---|---|---|---|---|
| U-PWR-1 | ~~Core voltage per code~~ **Answered [DS]** (§7 table; reset default `0x14` = 1.2 V). Remaining: read `PMU+0x00` after a cold boot through our stages; confirm the player is stable at `0x0C` (1.0 V) for every level ≤ 144 MHz | Power saving; safe levels | Level self-test (03 §2.2) at each level and code; optional **user check** of the VDD rail with a meter | PWR-1 |
| U-PWR-2 | `CMU_SYSCLK` bit 8 and [25:24] | Bus clock at high levels | system.md T2 | PWR-1 |
| U-PWR-3 | SPI0 clock source/divisor encoding | Pager read speed at each configuration | system.md T3 | PG-1 |
| U-PWR-4 | Can DEVPLL / COREPLL be off, HOSC divided, 32 kHz selected, with what wake-up | Deep idle | Stepwise in a bring-up image with timer wake; current needs a meter (**user check**), software proxy = battery ADC slope | PWR-3b |
| U-PWR-5 | ~~Do USB (controller, developer channel, file transfer), the card's DMA and the DAC's DMA work with the core at `Low` (24 MHz, PLL off)? USB has its own UTMI+ PHY clock (`0xC0001100`) but [DS] states no minimum core/AHB clock for the controller; Orpheus's USB has only run at ≥ 48 MHz [HW]; the vendor's UDISK requests 108 MHz at entry and 24 MHz in one path [code]. Card (CK24M), display (CK24M DMA blit), keys (HOSC) and the pager (SPI0 on CK24M at `Low`, NOR DMA CRC passed in the 2026-11-24 clock self-test [HW]) take their clocks from outside the core ([DS] §4.3)~~ **Answered [HW] 2026-11-26 for USB: no.** With the core at `Low` (24 MHz, governor off) the controller looped in `usb: recovery (recover-setup)` (setups stuck at 39, 12 resets), then `usb: wedged (wedged-setup)` and the watchdog restarted the player in ~30 s. USB needs at least `Base` (48 MHz); the card/DAC DMA at `Low` remain untested (do not run with a cable) | Battery saver's level and Automatic's idle level with a cable (`governor::PERIPHERAL_MIN`: USB assumed `Base` until answered, because a dead controller trips the USB liveness watchdog and the player would restart on the cable) | `xtask dev cmd 'gov off'`, `cmd 'clock 24'`, then `stats`, a screenshot and a 1 MiB file-transfer read; `clock 48`, `gov on` after. If all pass, USB's entry becomes `Low` | PWR-5 |
| U-PWR-6 | Battery current per level (core busy and in WFI) and per supply code: [DS] has no current figures for any level or for WFI/sleep, so whether racing to `Max` and sleeping beats running steady at a lower level cannot be derived | The power model `governor::COST` (estimates: dynamic ∝ V², standing ∝ V² plus PLL) decides Automatic's level | M13 drain runs per level (`gov off`, `clock N`, the battery logger); replace `COST` with the measured figures | M13 |
| U-PMU-1 | ~~Charge current per code~~ **Answered [DS]** (code 4 = 200 mA, code 1 = 50 mA). Remaining: end-voltage field (`CHG_VLOT`, `STOPV`) values the stock firmware leaves; behaviour of `CHG_DET` during a full charge | Safety, UI | Dump `CHG_CTL`/`CHG_DET` under the stock firmware while charging (boot stock, then ADFU read is not possible — read them from Orpheus right after a stock session with charger running, or decode the vendor writes); log a full charge cycle | PWR-2 |
| U-PMU-2 | **S3 standby** (`POWER_CTL` bit 1, `VOUT_CTL[9:5]`): does RAM survive; does the SoC resume in place or restart through the ROM; which wake sources work; current drawn | Standby with alarms, background step counting, instant resume | Bring-up image: write a RAM pattern and a mailbox marker, arm the RTC alarm 10 s ahead with `WKEN_CTL` bit 4, enter S3 (clear `EN_S1` with `EN_S3` set — derive the exact sequence from the datasheet text first), observe over USB what comes back and whether the pattern survived. Needs a person only if nothing wakes it (reset pinhole) | PWR-3c |
| U-PMU-3 | Wake from **off**: bits are documented (§7); confirm DC5V-insert, alarm and key wake on this board | Alarms, charging screen, unattended tests | Alarm case is fully automatic (arm alarm, power off, watch USB re-enumerate); DC5V case needs a re-plug (**user check**) | PWR-3a |
| U-PMU-4 | ~~Long-press timing~~ **Answered [DS]** (§7). Choose values: long press 1.5 s, hardware reset after 8 s | Recovery UX | **User check**: hold Power 8 s on a deliberately hung test image | PWR-3a |
| U-RTC-1 | RTC keeps time when off; oscillator-stopped flag; LOSC accuracy | Clock, TOTP | system.md T6, T13 | RTC-1 |
| U-WDT-1 | ~~Watchdog periods~~ **Answered [DS]** (§7). Remaining: interrupt mode (IRQ 1) behaviour | Early-warning dump before a watchdog reset | Set bit 5, let it expire, observe IRQ 1 | HAL-1 |

### Storage, display, DMA

| Id | Question | Why | Test | WP |
|---|---|---|---|---|
| U-NOR-1 | What the 4 KiB erase (`0x20`) and 64 KiB erase do on this chip; status-register protection bits | Settings store geometry | 4 KiB erase is used by `norprog.c` **[HW]**; read SFDP and status registers | PG-1 |
| U-NOR-2 | Program/erase suspend and resume (`0x75`/`0x7A`) and their latencies | Paging during NOR writes (02 §3.2 rule 5) | In the scratch sector: start an erase, suspend, read another sector, resume, verify | PG-2 |
| U-NOR-3 | Descrambler: is the key stream position-dependent only (random-offset reads of vendor data equal the dump) | In-place use of the vendor font | Read 100 random 33-byte spans with CTL bit 12, compare with `nor_descrambled_8m.bin` | UI-1 |
| U-NOR-4 | What a thread-mode NOR READ cut by the pager's line read (a page fault in an RT task: CS toggled, `BC` rewritten, `CTL` mode bits cleared) returns. From the code (2026-11-26, not measured): cut in the data phase the RX FIFO stays empty (`wait(4, 0)` times out: `nor=…/1/…`, data); cut between command and data the bytes are clocked with no command (garbage, no error). The boot-time settings read error (`settings: store mounted after 1 read errors`) is this race: thread-mode reads ran unmasked while the RT executor mounts the card. Thread-mode reads now run masked (BASEPRI) in ≤ 256 B transactions (`orpheus_pager::bus`) | Silent settings corruption (a value read without its CRC, a scan cut short) | `settings test-session` → `nor=C/D/I` must stay `0/0/0`; boot 20× (`dev reboot`), half of them while a track plays (resume at start-up), and grep the log for `settings: store` | HW |
| U-SD-1 | ~~High-speed (50 MHz class) operation with DEVPLL clock; CMD6 switch; controller timing bits~~ **Answered 2026-11-27 [HW]** (PERF-SD round 2, test card 58.2 GB SDXC): CMD6 group 1 function 1 at the default clock, then `CMU_SD0CLK` = `0x202` (DEVPLL 144 MHz ÷ 3 = 48 MHz) works **with WDELAY ≤ 8**: `card timing` (read only, 4 × 32 KiB compared with the 24 MHz read per setting) passed WDELAY 0, 4 and 8 with RDELAY 0–13 (RDELAY 14 failed, 15 passed); with the port's WDELAY 15 every RDELAY but 15 got no response (`STATE` `0xCB8`: round 1's "create failed"). Orpheus uses `0x74` (`orpheus_sdcard::HS_DELAYS`) at 48 MHz and the port's `0x8F` at 24 MHz; the switch is checked by reading three blocks again (fallback to 24 MHz). File bench (`card bench 16 hs`, data checked): w 4,944 / r 5,678 KB/s vs 3,338 / 3,443 at 24 MHz; card reader 14.0 MB/s read, 7.6 MB/s write. **Constraint found:** with the card at 48 MHz, SD writes fail when the USB OUT DMA runs beside the SD write DMA **and the core is at Max** (288 MHz, `SYSCLK` bit 8): ≈ every write's SD DMA still busy 500 ms after the controller's end; at Turbo, High, Mid and Base the same overlapped writes work (16 MiB each, integrity checked). Cause not known (bus or clock-domain timing at Max); Orpheus caps the governor at Mid while the card reader has the card at 48 MHz (`governor::CARD_HS_CAP`). Untested: other cards; `SD_EN.CLKS` (`card timing … clks`) | Card-reader speed | — | PERF-SD |
| U-SD-2 | Card-detect polarity on GPIO18; hot-plug behaviour | Hot-plug | Read the pin with and without a card (**user check** for the removal) | SD-1 |
| U-LCM-1 | LCM timing fields (`0xC01A0008/0C`, CTL bits) versus core clock; can a blit run without dropping the core to HOSC as the vendor does | Display at high clock levels | Blit at 48, 96, 144 MHz with timing swept; verify by panel read-back of a test pattern (the panel supports RAM read; `payloads/lcdread.c`) | LCD-1 |
| U-LCM-2 | DMA blit: channel 1 mode `0x9600` vs the special channel; RGB565 byte order in DMA mode | Zero-CPU flush | Bring-up with read-back | LCD-1 |
| U-DMA-1 | DAC DMA from SRAM3 (`0x18000000`) | PCM ring placement | Tone test with the ring in SRAM3; cadence counters | AU-1 |
| U-DMA-2 | Reload mode is documented (bit 18); remaining: what the second pending bit (n + 16) signals, whether the remaining-count register is readable while running, whether source/length can be changed for the *next* lap while a lap runs | Circular audio/UART buffers without refill deadlines | Loop a buffer on the DAC channel, sample the count, observe both pending bits; read datasheet §5.3 `DMAIP` first | AU-1 |
| U-DMA-3 | The ADC's DMA (channel 6) **writes** to SRAM3 (`0x304000`, for the DMA `0x1800_4000`). Known: channel 0 writes there (the pager), the DAC's channel reads there | The recorder's and the tape's capture ring (REC-FIX, 2026-12-26) | `rec start mic wav 10`, meanwhile `rec raw`: `ring=` is 0x304000 and the words change; the file is not silent. **Answered [HW] 2026-12-30: yes** (`4aa149d8`, `rec start fm wav 10`: `ring=304000`, words that change like a signal) | REC-FIX |

### USB

U-USB-1 … U-USB-10 are questions 1–10 of `usb_controller.md` §10 (short packet
ending a multi-packet OUT DMA; control transfers > 64 bytes and zero-length
packets; DMA interrupts; unexplained registers; reset bits; DMA reach beyond
SRAM0; meaning of "IN done"; clearing of `CX_SETUP`; exact VBUS bit; endpoint
halt mapping). The port's working driver answers 8 and 10 in practice; record
that. Added:

| Id | Question | Test | WP |
|---|---|---|---|
| U-USB-11 | Interrupt-type endpoint/FIFO configuration (FIFO type field) and timing | HID keyboard enumerates and types on the host. USB-5 (2026-11-24) built the test: `kbd on`, `kbd type …`, `kbd status` (FIFO type 3, max packet 8, bInterval 4, one 8-byte DMA per report, 12 ms apart); **not yet run on the player** | USB-5 |
| U-USB-12 | ~~Isochronous FIFOs with the Actions DMA; feedback endpoint~~ **Answered 2026-12-25 [HW]** (`bringup uac`, high speed, one packet per 1 ms): OUT `0x01`, explicit feedback `0x81` and IN `0x82` work, alone and together. 60 s duplex: 60,008 OUT / 60,009 IN / 59,541 feedback packets, 0 failed, 0 sequence errors, 0 ramp breaks in either direction while streaming; a packet's DMA takes ≤ 14 µs (OUT) and ≤ 28 µs (IN, once 35), the longest interrupt 56 µs. Feedback is read by ALSA and holds the buffer (fill 424–512 of a 512 target after the start); without it the fill drifts ≈ 1.6 frames/s (33 ppm at 48,001.8 Hz). `hbw` 0 is right. **One DMA over several OUT packets does not work** (5.7 × too many completions, data wrong): one DMA per packet. Full speed enumerates (12M, audio class bound); streaming there not tried | The sound card plays a tone and records the microphone | UAC-1 (M16) |
| U-USB-15 | ~~Start-of-frame interrupt or frame counter usable for the feedback value~~ **Answered 2026-12-25 [HW]**: the frame register counts microframes in b13:11 and frames in b10:0: 2,000 changes in 250,000 µs, 119–126 µs apart, 250 frames, twice. The start-of-frame interrupt was not tried | Feedback computed from SOF counts keeps the buffer centred | UAC-2 (M16) |
| U-USB-16 | ~~Two interrupt IN endpoints on one FIFO, the FIFO map pointed at each in turn~~ **Answered 2026-12-25 [HW]: no.** The FIFO's packet goes to whichever of the two endpoints the host polls: of 455 reports 227 arrived on the wrong endpoint (`0x84` got nearly all), the same beside playback and capture. The sound card (06 §2.7) wants five endpoints and the core has four data FIFOs: volume notifications or media keys on their own endpoint, not both | `bringup uac`, `share on` ([results](../STATUS.md)) | UAC-0 (M16) |
| U-AUD-14 | ~~DAC and ADC running at once at the same rate family (full duplex)~~ **Answered 2026-12-25 [HW]: yes, and at different rates and families too** (20 s each, by the player's crystal, DAC / ADC Hz): 48,001.7 / 48,001.5; 44,099.5 / 44,099.3; 48,001.8 / 16,000.6; 44,099.4 / 48,001.7; 0 FIFO errors. The microphone's sound was not recorded (counters only) | Playback and microphone capture together without glitches | UAC-3 (M16) |
| U-AUD-15 | Low-frequency and DC behaviour of the direct-drive output: how long a constant level holds (any DC servo or blocking), the swing at maximum PA gain into a light load and into an IR LED pair (~tens of Ω), the output impedance | Measured through the line input with USB disconnected (M13 rig), then with the owner's IR adapter | JACK-0 (M18) |
| U-AUD-16 | DAC at 96 kHz (U-AUD-2) for IR carriers above 24 kHz (36–40 kHz directly); otherwise the anti-phase stereo method (each LED driven at half the carrier) at 48 kHz | Tone at 19 kHz anti-phase on L/R seen at 38 kHz across the adapter; 96 kHz rate test | JACK-0 (M18) |
| U-AUD-17 | Does the vendor's `DAC_BIAS` (`+0x30`) `[14:12]` = 4, `[26:24]` = 6 (written at every stream start, B0:0x0D800856) and `PA_CTL` bit 27 (set at the amplifier's enable) change hiss or ticking? Read on the player 2026-11-28 without them: `DAC_BIAS` = `0x9B022544` (fields 2 and 3), `PA_CTL` = `0x000573FF` (bit 27 clear), `DIGCTL` = `0x0008031B` (OSR 64× as the vendor, dither and SDM on), `FIFOCTL` = `0x13` (DMA width bit 7 = 32-bit while the DMA writes 16-bit, as the Rockbox port: it plays, but the FIFO overflows — the ticks; `0x93` since AQ-0b, U-AUD-7) [HW] | `dev cmd 'dac vendor'` / `'dac default'` live during silence and a tone: **user check 40** (listen); then a capture with the M13 rig. Second source, 2026-12-31: the Rockbox port's patches 0007 and 0008 (JoustaGuy, in `timschmidt/yoton-rockbox`) set both as standard and report a constant buzz gone, together with four other changes, so which one did it is not shown (table "Clean hardware audio of the Rockbox port" below) | AQ-0 / AQ-2 |

### Audio, radio, sensor, Bluetooth

| Id | Question | Test | WP |
|---|---|---|---|
| U-AUD-1 | Digital volume scale (is `0xBF` 0 dB, 0.375 dB/step), ramp behaviour, PA gain steps | Digital loopback or ADC capture of a tone at several settings; else **user check** by ear with a reference table | AU-1 |
| U-AUD-2 | IC-type gate for > 48 kHz and 24/32-bit FIFO format (audio.md §1.4) | Read the IC type; try 96 kHz and the wide format with cadence counters | AU-1 |
| U-AUD-3 | Power-down anti-pop sequence | **User check** by ear | AU-1 |
| U-AUD-4 | ADC path: input select, gains, microphone bias, capture DMA. **Built 2026-11-24 (`atj2157_hal::adc`, vendor sequences VERBATIM; DMA ch 6, reload over a two-half ring in the card task's arena), not yet run** | Record silence, speech, FM (`rec start …`, `rec status`); inspect files on the host | AU-13 |
| U-AUD-5 | Earphone-sense window on this unit; behaviour with 4-pole headsets | Log LRADC1 with/without earphones (**user check** to plug) | INPUT-1 |
| U-AUD-6 | Any analogue or digital loop from DAC to ADC for self-test | audio.md §4; try the routes | AU-13 |
| U-DSP-1 | Does the accelerator at `0xC0200000` work; number formats, scaling, speed | Bring-up: FFT of known vectors, biquad impulse responses, compare with software | DSP-1 |
| U-FM-1 | Tuner present; chip id; pull-ups on GPIO24/25; **does hardware TWI1 work on these pads** (pin functions TWI1_CLK/TWI1_DAT per datasheet) | Hardware I2C instead of bit-banging | Bit-bang scan first (known-good method), then the same scan through TWI1 | FM-1 |
| U-FM-2 | Tuner reference clock present without further set-up | Tune a strong local station, read RSSI/stereo flags: `xtask dev cmd "fm tune KHZ"` then `"fm status"` (RSSI, `st=`, 0Ah/0Bh) | FM-1 |
| U-FM-3 | Meaning of mixer bits `+0x2C[23:16]`; FM → ADC route. FM-1 switches the bypass with the vendor's three steps but without its amplifier power cycle and DIGCTL[3:2] = 2 (`atj2157_hal::dac::fm_*`): if FM is silent, those two first | Toggle with a station tuned (`fm route off` / `fm route on`); capture through the ADC | FM-1 |
| U-FM-4 | Does the 0x5804 part decode RDS (RDA5807M class: it also answers at 0x11 and 0x60)? | `fm status` on a station that sends RDS: `groups=` grows, `ps="…"` | FM-1 |
| U-ACC-1 | Accelerometer id (register `0x01`), exact part, INT pin wiring | Read; enable an interrupt and scan GPIO inputs while the user taps (**user check**) | SENS-1 |
| U-FM-2 | Tuner reference clock present without further set-up | Tune a strong local station, read RSSI/stereo flags | FM-1 |
| U-FM-3 | Meaning of mixer bits `+0x2C[23:16]`; FM → ADC route | Toggle with a station tuned; capture through the ADC | FM-1 |
| U-ACC-1 | Accelerometer id (register `0x01`), exact part, INT pin wiring; **whether it has a FIFO or a step counter** (DA213/215/217/226/228 share id `0x13`) | Read; enable an interrupt and scan GPIO inputs while the user taps (**user check**). SENS-1 built `acc regs` (registers `0x00–0x3F`, reads only) and `acc read` (one sample, id, ODR, mode): their output identifies the part. The id `0x13` is answered (i2c image). Until the part is known the firmware uses only the stock firmware's configuration: no FIFO, no interrupt, polled at 25 Hz (`yoton_bsp::accel`, **VERBATIM** open sequence of fm-i2c-imu.md §3.2 steps 1–4, 7–9, 14) | SENS-1 |
| U-I2C-1 | The software I2C at a true 100 kHz (half periods ≥ 5 µs on T0, AU-PERF 2026-11-25; before, about 30 kHz) and faster: both chips are 400 kHz parts and the stock firmware's accelerometer delay is a quarter of the tuner's (fm-i2c-imu.md §1.3) | The step counter's sample costs 181 half periods 25 times a second: ≈ 7.9 % of the CPU at the old timing (T-8 PC profile), ≈ 2.5 % at 100 kHz, ≈ 1.2 % at 2 µs halves | `dev cmd 'steps status'`: `i2c_errors` stays put and `bus_us_avg` ≈ 1,000–1,100 µs (was ≈ 3,000); `dev cmd 'acc read'` gives ≈ 1,000 mg at rest; then `acc bus 2` and the same; `fm` scan/tune for the tuner (FM-1) | AU-PERF |
| U-BT-1 | Which of GPIO38/39 is TX; BAUD register halves. **SoC side answered [DS]**: function 10 makes GPIO38 UART1_TX and GPIO39 UART1_RX (no swapped set-up exists; the other UART1 pad pairs 4/5, 22/23, 28/29 belong to the panel, backlight/keys and card); BR halves = TX/RX divisors (§9 HAL-0). Board side: `bt listen` (both pads as pulled-up inputs, module powered, falling edges counted) and `bt probe` (identity answered) | `xtask dev cmd "bt listen"`, `"bt probe"` (BT-2 device) | BT-2 |
| U-BT-4 | UART1 RX by DMA **single transfers with reload** (`0x00260082`, `CTL` `RDIC` = 1 byte) into a 256-byte ring, write position from the channel's remain counter (`+0x1C`): does the counter read correctly while the channel runs, and does reload re-arm a peripheral-paced channel (U-DMA-2 remainder)? The vendor ran burst-8 without reload and drained the tail by CPU | `bt status` after `bt on`: `ring_rem` moves, `rx bytes` grows, frames decode; else `bt rx cpu` (1 ms FIFO poll) | BT-2 — **answered 2026-11-24 [HW]: yes** — `bt probe`: 37 bytes, 5 frames, 0 bad checksums, `ring_rem` moving, 3 commands acknowledged without resend; reload re-arms the peripheral-paced channel |
| U-BT-5 | DMA channel 9 completion interrupt (line 35 [DS]) for UART TX | `bt status`: `dma_no_irq` stays 0 | BT-2 |
| U-BT-2 | ~~Analogue tap point~~ **Answered 2026-11-24: after the PA** (silent at PA volume 0, full level at 7; measured through a host A2DP sink). Still open: headphone output live while streaming | **User check** (listen) | BT-2 |
| U-BT-6 | Module wire facts seen with a BlueZ A2DP sink (2026-11-24 [HW], lead) | Address text, volume, connect | **Answered**: addresses arrive least-significant byte first (HCI order: `E0:AD:47:32:1B:1F` arrives as `1F 1B 32 47 AD E0`; commands take the bytes back unchanged, only the text is reversed); the sink's absolute volume is 0 after every connection until command 0x26 (the player sends its volume on connect, UI-6a); connect (0x03) is refused while an inquiry runs (stop it first, UI-6a); the module's SDP record advertises the HID UUID 0x1124 (06 §4.3 step 1); `bt on` reconnects to the last device within about 10 s | BT-2/UI-6a |
| U-BT-7 | Command 0x05 subs 0x14 / 0x15 | Heard live on a speaker, music playing: `bt cmd 05 14 00`, 9 s later `bt cmd 05 15 00` | **Answered 2026-12-23 [HW]** (second player, stock before): `14 00` **silences** the module, `15 00` lets the sound through again (both acknowledged; the offline analysis had "active / stopped" the other way round). Without either command the module passes the sound from the connection on. Seen at the same time: the module reconnects to its last device by itself, also before the start-up exchange has ended | BT-2 |
| U-BT-3 … | bluetooth.md §8 questions 7–10 (unknown commands, incoming connections, upgrade image, enable pin) | 06 §4.3 | BT-3 |
| U-IMG-1 | What the image/video block at `0xC0090000` does (JPEG acceleration?) | Read `MMM_VP.AL`/`MMM_ID.AL` register use; only pursue if it decodes JPEG | later |

### HAL-0 reconciliation (datasheet vs. reports and port), 2026-11-23

Written while building `atj2157-pac` (details and tags in each module's doc
comments; module list in `crates/atj2157-pac/README.md`). Nothing here was
run on the player.

**Corrections to the lead's PAC modules**

* `cmu::HOSC_CTL` was at `0xC0000104`; per DS §4.2 `HOSC_CTL` is `0xC0000100`
  and `0xC0000104` is `LOSC_CTL`. So the port's timer start-up
  `0xC0000104 |= 1` enables the **32 kHz crystal oscillator** (LOSC_EN), not
  HOSC. New `cmu::LOSC_CTL`; `HOSC_CTL` moved.
* `gpio::mfp_bits::PULL` (`[11:8]`) removed: DS §10.4 has three separate
  pulls (bit 8 10K up, bit 9 100K down, bit 11 50K up) and bit 5 = Schmitt
  trigger (`SMIT`); new names added.
* `pmu::onoff::SHORT_PD` kept as an alias of `PRESS`: DS calls bit 1 a
  read-only live "being pressed" status, the vendor and port write 1 back as
  if it were a latch (works [HW]); INPUT-1 settles which.
* `pmu::pmuadc::lradc_en(n)` = bit 3 + n confirmed [DS] §9.3.4.1 (no longer
  [inferred]); `BAT_EN` bit 1 confirmed; bit 0 is `DC5V_EN`.
* `irq`: added `MPU` = 48, `SDMA` = 50, `dma(n)`; `UNUSED` extended to all
  "NC" lines (9, 25, 37, 38, 44, 46, 47).
* `rtc::tctl`: added `CAPTURE_SE` `[7:6]` and `LEVEL` bit 12 (T2/T3).
* All other existing addresses and bit positions matched the datasheet.

**Corrections to plan facts**

* 03 §10 "Battery: ADC enable `PMU+0x38` bit 0": bit 0 is DC5VADC_EN; the
  battery ADC is **bit 1** (reset 1). [DS]
* 03 §2.3 / system.md §1.5: SPI0 clock source codes are 0 HCLK, 1 CK24M,
  2 COREPLL, 3 DEVPLL; divider codes 0 ÷1, 1 ÷2, n ÷2n, 14 ÷1.5, 15 ÷2.5 [DS
  §4.3.3.5]. The ROM's `0x101` is therefore CK24M ÷2, not COREPLL; the port's
  `0x200` = COREPLL ÷1 = 48 MHz; the vendor's `0x303` is DEVPLL ÷6 = 30 MHz
  (its "90·d > DEVPLL" rule keeps SPI below 45 MHz). U-PWR-3 narrows to: why
  `0x101` measured ≈ 46 Mbit/s.
* Audio PLLs: by the `CMU_DACCLK` coding [DS], AudioPLL0 = 49.152 MHz
  (48 kHz family) and AudioPLL1 = 45.1584 MHz; `0xC0000118` / `0xC000011C`
  are presumably PLL0 / PLL1 [inferred].
* §7 power key: the vendor's running value `ONOFF_CTL[5:2]` = 8 decodes as
  **long press → restart after 8 s** ([5:4] = 2, [3:2] = 0), `[8:6]` = 3 = 1 s
  threshold. `VOUT_CTL[12:10]` = 4 (vendor MANAGER) is the reset default
  3.1 V, not a change.
* §6 / system.md §6: the special DMA channel at `0xC0071000` is the
  datasheet's **SDMA** (YUV/RGB LCD channel), interrupt **IRQ 50** (36 is
  EXTIRQ); its pending bits are `DMAIP` bits 10/26; `DMAIE` has no SDMA bits.
* §6 DMA: bit n + 16 of `DMAIP`/`DMAIE` is **half-transfer**, bit n complete
  [DS] (`payloads/dmatest.c` labels them the other way round). Only one of the
  ten channels moves data at a time (§5.1): pager and audio share one engine.
  `BC` is 18 bits (≤ 256 KiB − 1). UART1 RX `0x00200082` has no reload bit
  (circular only in software). SRAM2/3 DMA aliases are [HW] only (not in
  the datasheet memory map).
* §6 DMA selectors: DS names 5 "SDIO" and 6 "SD/MMC", but SD0 at
  `0xC0160000` (map: "SD/MMC") works with 5 [HW]: the pair is swapped in one
  of the two tables (U-SD-3).
* §4: UART2 `0xC00F0000`, UART3 `0xC0100000`, SPI1 `0xC00B0000`, SPI2
  `0xC00C0000`, SD1/SDIO `0xC0170000` (CLKEN0/RST0 b3, `CMU+0x18`), NAND
  `0xC0150000` [DS §3.4]. USB: RST0 b16 is pulsed first, then b15.
* §5: GPIO17 function 27 is **LRADC6** (ladder 2); `0xC01C0304` is
  **WIO1_CTL** (pin 63 "WIO1/LRADC1"), and `0x3001` there selects LRADC1 —
  it belongs to the ladder-1 row, whose "dedicated" pad is WIO1. GPIO24/25
  function 14 = TWI1_CLK/TWI1_DAT [DS §10.4]; GPIO38 function 10 = UART1_TX,
  GPIO39 = UART1_RX (SoC side of U-BT-1). GPIO48, 62 and 63 have no CTL
  register and no pad in the QFN68 list, so SWD group 0 probably cannot
  reach a pad (U-GPIO-3).
* U-GPIO-1 **answered [DS]**: `+0x200` is `GPIO_ODAT0`, the output latch; the
  output enable is bit 6 of each pin's CTL word.
* bluetooth.md §2: the UART BR value is `0x00D000D0` (disassembly), `[31:16]`
  TX divisor and `[15:0]` RX divisor = HOSC / baud [DS §7.4.5.5] (U-BT-1 baud
  half answered).
* system.md §1.5 / 03 §2.3 (LCM HOSC detour): the vendor switches to HOSC
  only around the PIO writer and GRAM read, not around the DMA blit. AHB/PIO
  strobes are timed by `EXT_CLK` in bus clocks, DMA strobes by `LCDC_CLK` in
  LCD-clock cycles [DS §9.1], so a DMA blit should not need the detour
  (U-LCM-1). The port's `LCM_RS` (`+0x10`) is `DEFAULT_COLOR`; RS is
  `LCD_CTL` bit 6. In DMA mode with `RGB565_FORMAT` = 1 a little-endian u16
  frame buffer needs no swap (U-LCM-2, to confirm by read-back).
* CMU_SD0CLK `0x41` decodes as CK24M ÷128 ÷2 = 93.75 kHz [DS], not ≈ 400 kHz.
* Audio (DS ch. 8 vs. audio.md): digital volume is 0.375 dB/step, `0xBF` =
  0 dB, `0xFF` = +24 dB, 0 = mute [DS] — so the port's `0xC0` is +0.375 dB,
  not a neutral level, and U-AUD-1 narrows to the PA gain steps and ramp
  timing. `DAC_FIFOCTL`/`ADC01_FIFOCTL`: bit 1 DRQ enable, bit 2 IRQ enable,
  `[5:4]` input select (audio.md had them shifted). `DIGCTL` bit 1 is dither.
  The FIFOs are 24-bit (`[31:8]`). A second DAC FIFO (`+0x10`, DMA selector
  0x0C) is summed into the output in hardware (`DIGCTL` bit 5) — a hardware
  path for key clicks. ADC: mic L/R and FD-buffer L/R fields are the reverse
  of audio.md; mic bias is `VMIC_CTL` (`+0x54`), never written by the vendor;
  the vendor does enable the ADC high-pass filter. The DAC supports up to
  96 kHz and the ADC 48 kHz in the datasheet; the IC-type gate is vendor
  software policy (U-AUD-2 remains a hardware try). `PA_CTL` (`+0x28`),
  `PA_ANTIPOP` (`+0x2C`) and `+0x30` are not in the datasheet ([HW]/[code]).
* For `CMU_DACCLK` bit 6 the "44.1 kHz family" reading holds only because of
  the vendor's audio-PLL values; either PLL can run at either frequency [DS].

**New unknowns** (tests in the module docs)

| Id | Question | Test | WP |
|---|---|---|---|
| U-DMA-3 | How the SDMA interrupt (IRQ 50) is enabled (no `DMAIE` bit) | SDMA transfer with NVIC 50 enabled; watch `DMAIP` bit 10 | LCD-1 |
| U-DMA-4 | "DMA0–7 can be triggered on selected events" (§5.1): no register describes it | Read-only search of vendor code | later |
| U-DMA-5 | Selectors 0x11, 0x1D (DSP) printed "-" | DSP bring-up | DSP-1 |
| U-SD-3 | Which of IRQ 17/18 and DMA selector 5/6 belongs to SD0 | SD0 read with mode `0x86` vs `0x85`; enable the SD0 interrupt and read `NVIC_ISPR` | SD-1 |
| U-SD-4 | ~~Does `SD_STATE` DAT0 show card busy (replacing CMD13 polling)~~ **Answered 2026-11-27 [HW]**: yes. `STATE` bit 7 (`DAT0S`) reads 1 on an idle card after the select, and after CMD12 of a multi-block write it reads 0 until the card has programmed: polling it before the confirming CMD13 cut the CMD13 polls to one per write (2,194 polls for 2,184 32 KiB writes; with the fixed 500 µs wait before, 722 for 552), and after a read's CMD12 it is high at once (the 500 µs wait there was ≈ 15 % of a 32 KiB read at 24 MHz). `Sd::wait_dat0`; a card whose DAT0 reads low when idle keeps the 500 µs wait (`DAT0_OK`) | — | PERF-SD |
| U-USB-13 | Registers `+0x000…0x0FC` (FOTG210 keeps OTG/EHCI registers there) | Read-only dump after init | USB-5 |
| U-USB-14 | EP0 when the host abandons a control transfer (bug USB-W1, 06 §2.6): is a newer SETUP drained by an EP0 OUT DMA that waits for data; does `GISR0` b5 `CX_COMABT` [FOTG210] get set, and must it be cleared (W1C, now done at every SETUP read) before the next SETUP is accepted; does writing the channel control word alone stop a running EP0 DMA (now `DMA_EN = 0` as the vendor); does `CX_STALL` clear at the next SETUP | `xtask dev usb-cancel` (counters `comabt`, `aborts`, `re-inits` in `xtask dev stats`); then a long `dev soak` | USB-W1 |
| U-SPI-1 | SPI0 `+0x14`, `+0x20…0x2C` (descrambler seed?) | Read-only dump in ROM state and after a descrambled read | UI-1 |
| U-TWI-1 | TWI SCL source (HOSC per formula; CMU+0x28 named "SPTWILK") | Time a 32-byte transfer at CLKDIV 15 against T0 | FM-1 |
| U-GPIO-2 | What `DNMOS` (bit 15) does (open drain?) | Spare pin with OUTEN+DNMOS, ODAT = 1, read IDAT | HAL-1 |
| U-GPIO-3 | SWD routing via `0xC01C0000` given that GPIO62/63 have no pad | **User check** with a probe on GPIO55/56 | later |
| U-GPIO-4 | Undocumented `+0x21C` and `+0x400` bit 6 toggled by vendor code | Read-only dump | HAL-1 |
| U-LCM-3 | Effect of `AHB_CFG_DATA` = 0 on the port's first command write | Send `0x11` in each mode, read display status | LCD-1 |
| U-PWM-1 | Does a `DUTY` write take effect while the channel runs. **Narrowed 2026-11-25 [code]:** the stock firmware never writes `DUTY` to a running channel without the stop/start: `PWM4_CTL &= ~0x10` (`CH_START` = 0), `DUTY[15:0]` = new value, `PWM4_CTL \|= 0x10`, with no wait between (`DRV_LCD.DRV` bank 1, LCD API 1, VA `0x13820000`, file `0x1C00`; **VERBATIM**, purpose not understood: the datasheet says `CH_START` = 0 takes effect only after the current period, §9.2.6.1). The Rockbox port writes `DUTY` and then ORs `0x1C` into `CTL` without clearing `CH_START` first; it has no measurement of a live change. **Since 2026-11-26 Orpheus uses the vendor's stop/start for every duty write** (`atj2157_hal::pwm::Pwm::set_duty_restart`, VERBATIM; `yoton_bsp::display::Backlight::set`), so a live change no longer depends on the answer | Change duty with and without the vendor's stop/start (look, or a light sensor); until then the firmware uses the vendor's stop/start | LCD-1 |
| U-PWM-2 | Breath and programmable (DMA) PWM modes | Bring-up on PWM4 | later |
| U-PWM-3 | ~~The stock firmware's brightness levels~~ **Answered 2026-11-25 [code]** (stock dump in `yoton/re/fw/`, read only). **Level table**: a 12-byte table, identical in all 14 APs that carry the common UI code (bank VA `0x18DA1A00`, table at `0x18DA1D98`; e.g. `SETTING.AP` file `0x11798`): level 0…11 → `DUTY` **2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15** (of `DUTYMAX` 16); a level above 11 gives 0. The function at `0x18DA1C60` maps the level and calls LCD driver API 1 (svc 7, r3 = 1) with the duty, which writes it as in U-PWM-1. The stock firmware never writes 1, 12, 14 or 16. **Setting**: the level is byte +2 of the system settings block (pointer at `0x202F88`); `CONFIG.TXT` `SETTING_AP_ID_LIGHTNESS = 6[1~11,1]` (default **6** = duty 8, 50 %, user range 1–11). The Settings slider (`SETTING.AP` `0x180613B4`) is built with 0, 11, step 1 [inferred field order] and applies each step at once through `0x180614EC`; leaving with Back restores the old level. **Dim**: after the backlight timer the common UI code (VA `0x18DC1A66`) applies level **0** (duty 2) and sets a dimmed flag; the UI's wake paths re-apply the stored level when that flag is set and clear it (`0x18B41A42`, `0x18E61A5E`, `0x18CC1BDC`). **On/off** (`DRV_LCD.DRV` bank 1, API 4 at `0x13820066`): on = `CMU_DEVCLKEN0` b25 and `MRCR0` (`0xC0000000`) b25 set (reset released); `CMU_PWM4CLK` (`CMU+0x60`) `\|= 0x200`, then `[8:0]` = `0xF` (CK24M ÷16 = 1.5 MHz [DS], so 93.75 kHz with `DUTYMAX` 16); `DUTYMAX[15:0]` = 16; `DUTY[15:0]` = the stored duty; `CTL` = `(CTL & ~3) \| 0x1C` (start, enable, active high, fixed mode); **mdelay(20)**; then pad config (`0xC01C0004 + 4·22`) `(v & ~0xDF) \| 0x10` (PWM4 function). Off = both b25 bits cleared (clock off, block held in reset), pad `(v & ~0x1F) \| 0x40` (GPIO, `GPIOOUTEN`) and the GPIO22 output-clear register bit (`0xC01C0220`), i.e. driven low. Display off (API 3) first writes duty 0 by the U-PWM-1 sequence, keeps the stored level, then backlight off, `0x28`, 10 ms, `0x10`; display on sends `0x29`, `0x11`, waits 200 ms, then backlight on. The 20 ms wait before muxing the pad is **VERBATIM**. Pin 22 and channel 4 come from bytes `0x202FE1`/`0x202FE2` (`CONFIG.TXT` `MFP_LCM_BL_PIN = 22`, `MFP_LCM_BL_PWM = 4`). **For Orpheus**: Brightness should offer the stock levels and write `[2,3,4,5,6,7,8,9,10,11,13,15][level]`, default level 6 (duty 8); a dim state, if wanted, is duty 2. The fixed 12 (on) and 16 (alert flash) are not stock values: 16 (100 %) is outside anything the stock firmware drives, so the flash should use 15 at most until a user check says otherwise. **Built 2026-11-26** (VER-13 follow-up): `orpheus_power::backlight` holds the table, a `Duty` can only be one of its values (host test over every `i16`), Settings › Display › Brightness (key `0x030D`, 1–11, default 6; the old `0x0301` 1–16 is retired) writes it live, the alert flash is 15 / 3, `ui top` reports `bl=`; no dim state (05 does not ask for one) | Settings › Display › Brightness on the player against the reference player at equal levels (**user check 32**, look only) | VER-13 follow-up |
| U-PMU-5 | `ONOFF_CTL` bit 1: live status (DS) or latch (vendor) | Hold the key, read without clearing, release, read again | INPUT-1 |
| U-AUD-7 | ~~`FIFOCTL.DMAWIDTH` with 16-bit DMA (vendor sets it, the port does not)~~ **Answered [HW] 2026-11-28 (AQ-0b): set it** — without it the FIFO overflows, ≈ 43 frames a second lost at 44.1 kHz (the ticks); see "Answered on the player by AQ-0b" | Toggle; compare level and channel order (by ear: user check 40) | AU-1 |
| U-AUD-8 | Hardware mixing of DAC FIFO1 (key clicks) | Second DMA stream on FIFO1 during playback | AU-1 |
| U-AUD-9 | ~~`DAC_FIFO0_CNT` as a playback-position counter~~ **Answered [HW] 2026-11-28 (AQ-0b)**: samples out of FIFO0, 16 bits, enable bit 16 | Compare with DMA bytes played | AU-1 |
| U-AUD-11 | Recording reprograms `CMU+0x80` (the ADC clock, whose `0x33000000` bits analogue output needs) while the FM bypass or the DAC runs: does the output stay clean, at 16 / 44.1 / 48 kHz? `atj2157_hal::adc` keeps those bits and puts the DAC power-up's value back at stop, instead of the vendor's `CMU+0x80 = 0` | `rec start fm wav 20` with the radio playing, at each quality; listen for clicks, pitch changes or silence | AU-13 |
| U-AUD-12 | Which 16 of the FIFO's 24 bits the capture DMA takes with `FIFO_DMAWIDTH` = 16-bit and DMA width 16 (`TWS` = 1, mode `0x0014008B`, the vendor's setting): the top 16 (as playback's widening suggests) or the low ones. The datasheet: FIFO words hold the sample in `[31:8]`, `[7:0]` zero (§8.2.6.7); a 16-bit DMA read ignores address bit 0 only (§5.3.1.5). **First run 2026-11-24 (`d7f59d7c`)**: data moves (`dma_events` counting, `FIFOSTA` `0x187`/`0x184`: overrun flag from before the DMA started, level 4–7), but the microphone read −60 dBFS throughout; the front end was wrong too (U-AUD-13), so this run does not decide it. Since then a runtime choice: `rec width 32` captures whole words (`FIFO_DMAWIDTH` = 0, mode `0x0004008B`) and keeps bits 31:16 in software (`orpheus_rec::pcm`); `rec raw` dumps the ring's words, `FIFOSTA` and two FIFO reads while capturing | `rec start mic wav 10`, `rec raw` and `rec status` while speaking, at `rec width 16` and `rec width 32`: same level both ways and clean speech = the 16-bit DMA takes the top 16. In `rec raw` at width 16 each word is two samples (first in the low half); at width 32 each word should have `[7:0]` = 0 | AU-13 |
| U-AUD-13 | The microphone's input mode (the vendor's `CONFIG.TXT` says differential, `MIC_MIX_CTL[4]` = 0) and its gain on this board (vendor 31 dB analogue + 21 dB digital). **First run 2026-11-24: silence (−60 dBFS) with `MIC_MIX_CTL` = `0x103`, `CTL` = `0x04000D2A`.** Cause found in the vendor code (B1:0x0D82058C–0x5E6, callers 0x0D8207F2–0x866): its mono microphone enables the *left* mic input `MIC_MIX_CTL[3:2]` (`0x10C`) and the left FD buffer `CTL` `0x70080` (FDBUFL_EN, FDBUFL_IRS 6 kΩ), mask `0xFFF8803F` first; we had the right mic input `[1:0]` and no buffer (audio.md §3.1 swapped the two arguments). Fixed [code]; expected now `MIC_MIX_CTL` = `0x10C`, `CTL` = `0x04070DAA` | Speak at 30 cm: peaks near −12 dBFS; if far lower or very noisy try `rec mic se` (single-ended). The vendor also calls `0x15840001(0, 1, 0, 1)` when a config byte at `0x306F02` is 1 (unknown purpose, not copied) | AU-13 |

### Answered on the player by AU-13b (FM capture level), 2026-11-29

Measured with `rec fm A D I` (the FM front end by hand, live while
recording), `rec raw` and recordings copied through the card reader
(92.9 MHz, rssi 70, stereo; earphones as the antenna).

| Topic | Answer | Where |
|---|---|---|
| **The vendor's FM preset clips** | AUX1 6 kΩ (`AUX_CTL` byte 1 `0xFB`), preamp index 10, digital 25 (`CTL` `0x04077AFF`, `CH0_DIGCTL` `0x180019`): 58–74 % of the samples at full scale, RMS −1 dBFS, at tuner volume 5 (UI 12) and still at tuner volume 1; the 32-bit FIFO words read `0x7FFFC000` / `0x80000000` (saturated in the ADC itself). With the digital gain at 0 the peaks stay at 0 dBFS without full-scale samples: the analogue stage clips too. Not a regression: `aa5a3528` (before the five merges of 2026-11-28) and `006087c7` read the same; the ADC code is unchanged since 2026-11-24 | `orpheus_rec::fmgain`, `rec::Capture` |
| **The tuner's line level by its volume** | Peak of a fully modulated station (FM is peak-limited: the peak over 4 s is the station's 100 %) at AUX1 60 kΩ, preamp index 0, digital 0, by register 05h volume: 1 −38.2, 2 −30.0, 3 −28.7, 4 −27.8, 5 −25.4, 6 −24.3, 7 −22.6, 8 −21.5, 9 −19.9, 11 −19.2, 12 −18.3, 13 −18.0, 14 −17.3, 15 −17.0 dBFS (10 is not in the vendor's table). The volume reaches the ADC (the tuner's output feeds the bypass and AUX1 alike): a recording's level followed the listening volume over 21 dB | `orpheus_rec::fmgain::PEAK_REF_DB10` |
| AUX1 input resistor (`AUX_CTL[9:8]`) gain | Against 60 kΩ at preamp index 0: 120 kΩ −5.6 dB, 30 kΩ +5.0, 6 kΩ +15 dB (the datasheet's table: −6 / +6 / +20; the 6 kΩ input loads the tuner's output) | `fmgain::IRS_DB10` |
| Preamp index (`CTL[11:8]`) | Index 8 at 30 kΩ: +12.8 dB over index 0 (datasheet +12); index 10 at 6 kΩ: +14 dB, the analogue stage then clips on a station | `fmgain::PG_DB10` |
| FIFO words at 32-bit width | The low 14 bits read 0 (`0x1D084000`, `0x659F8000`, …): 18 significant bits at 44.1 kHz | `rec raw` |
| Front end used since AU-13b | AUX1 30 kΩ, preamp index and digital step from the tuner's volume (UI 12, tuner 5: index 9, digital 1, `CTL` `0x040779FF`, `CH0` `0x180001`, `AUX_CTL` `0xFA00`), followed while recording: peaks −4…−8 dBFS and RMS −14…−18 dBFS over UI volume 1–30, no sample at full scale. The microphone's front end is unchanged (`CTL` `0x04070DAA`, `MIC_MIX_CTL` `0x10C`, `CH0` `0x180028`) | `rec::fm_front_end`, journey `fm_level` |

### Clean hardware audio of the Rockbox port, noted 2026-12-31

At the owner's request, from `timschmidt/yoton-rockbox` (main `326d7b0a`),
patches 0007 and 0008 by JoustaGuy. They report a constant buzz of the DAC gone
and more usable volume. Read for the register facts only: the patches are GPL,
no code is taken (D-1). Nothing here was measured on Orpheus' player.

| Point of the patches | Orpheus |
|---|---|
| `DAC_FIFOCTL` bit 7, FIFO width 16 bits like the DMA's | the same since AQ-0b (U-AUD-7); it was the cause of our ticks |
| Volume by the DAC's own registers `+0x14`/`+0x18`, 0.375 dB a step, soft steps `0x33700`, `0xBF` = 0 dB as the top | the same; the player's top step is 3 dB below |
| Amplifier gain `PA_CTL[14:12]` = 7; `DIGCTL[3:2]` = 2 (OSR 64×); `PA_ANTIPOP` `0x808` stays set | the same (`DIGCTL` reads so without a write) |
| `DAC_BIAS` `[14:12]` = 4, `[26:24]` = 6 and `PA_CTL` bit 27, as the vendor | **not set**; test command `dac vendor` (U-AUD-17, user check 40 step 3, not yet listened to) |
| ADC clock (`CLKEN1` bit 0) and reset bit 0 left alone when only the DAC plays; `CMU+0x80` still written | **both switched on** in `dac::power_up` |
| Digital volume 0 while nothing plays, a soft step back at the start | **not done**: the volume stays; to be looked at together with pops at the start and the recorder's and radio's paths |

The three points in bold are candidates of AQ-2: one at a time, first by
listening and by the measuring rig, because the patches changed all of them
together.

### Answered on the player by AQ-0b, 2026-11-28

Measured with the diagnostic builds `37f13028`, `360f6324`, `fa939cd2`
(the commands `dac probe`, `dac width 16|32` are in those commits only).

| Topic | Answer | Where |
|---|---|---|
| **U-AUD-7: `DAC_FIFOCTL` bit 7 with 16-bit DMA** | **Must be set.** `DACFIFO01_DMAWIDTH` = 0 (32-bit, as the Rockbox port and Orpheus until AQ-0b) with the channel writing 16-bit samples (`TWS` = 1, mode `0x00148B00`) plays, but the FIFO overflows: with a 1,378 Hz tone from RAM the FIFO read *full* ≈ 56 times a second (`DAC_FIFOSTA` bit 6, polled ≈ 3 µs apart) and the DMA moved **44,142–44,148 frames a second** into a DAC whose sample counter (`DAC_FIFO0_CNT`) counted **88,200 samples a second** (44,100 frames): ≈ 43 frames a second dropped, in bursts at the full FIFO — the ≈ 10 ticks a second of user check 40. At 16 kHz (speech alone) 16,016–16,019 against 16,001: ≈ 16 a second. With bit 7 set (the vendor's `FIFOCTL \|= fmt16 << 7`, B0:0x0D80055C; [DS] §8.1.4.2 "match width DMA width") the DMA moves 44,099–44,100 frames a second, equal to the counter, the FIFO never full at 44.1 kHz; the same with card refills, UI redraws and paging, USB transfers (`dev shot`). The same 16-bit samples reach the FIFO either way (one write, one sample); level and channel order are the vendor's, to confirm by ear (user check 40). Why the mismatched width overflows is not known (the FIFO's request logic counts the 32-bit width; [inferred]) | `atj2157_pac::dac::FIFOCTL_DMA_16`, `dac::power_up` |
| U-AUD-10: DAC rate +0.15 % | **Answered: the rate was right**, the DMA over-delivered (above). The DAC plays 44,099.0–44,099.9 Hz against T0 (≈ −15 ppm: the audio PLL against HOSC) | `dev cmd 'dac rate'` |
| U-AUD-9: `DAC_FIFO0_CNT` | Counts samples (2 a stereo frame) out of FIFO0 once `EN` (bit 16) is set; 16 bits, wraps every 0.74 s at 44.1 kHz; with the FIFO width right it equals the DMA's frames × 2 | AQ-0b `dac probe` |
| DAC FIFO level under traffic | Free sample pairs (`DAC_FIFOSTA[4:0]`, 16 = empty) stay 4–8 at 44.1 kHz with the 16-bit width, also while the card DMA, the LCD DMA, the NOR pager (UI paging) and USB run; never above 8: **no starvation** below the PCM ring at any measured traffic (the DMA's pace equals the DAC's to < 1 frame a second). The DMA tops the FIFO up in bursts of 8 samples whenever ≥ 4 pairs are free. At 16 kHz the FIFO also reads full now and then with the right width, without loss | AQ-0b `dac probe` |
| Developer `dev mem` in the code window | Reading `0x00200000` (the paged code window, SRAM2's virtual alias) from the developer channel resets the player (no fault record); repeated during the start-up, the boot counter ran out and stage 2 started the other slot (2026-11-28). Read RAM (`0x00000000…`, `0x00300000…` SRAM3), the frame buffer (`dev shot`) or registers instead | — |

### Answered on the player by UI-5e (radio tapes), 2026-11-28

| Topic | Answer | Where |
|---|---|---|
| Single-sector card writes | The test card (58.2 GB FAT32, 128 KiB clusters) takes ≈ 6 ms per single-sector write: a new folder, whose cluster `orpheus-fs` zeroes one sector per write (256 writes), took 1.57 s; zero-filling a gap before a file's end the same way took longer than the radio it stood for (one tape step 59 s). Code that writes on a deadline never lets the file system zero-fill | `orpheus_tape::io::Card::ring_step`, `Card::start_in` |
| 8 KiB writes of a growing file on the RT executor | 10–12 ms each (wall time, with the tape's capture between: 0.7–0.8 MB/s), longest 50–80 ms; the card task spins for its transfers, so this is CPU time | `tape steps` |

### Answered on the player by PERF-SD round 2, 2026-11-27

| Topic | Answer | Where |
|---|---|---|
| Polling and the DMAs | A CPU loop reading a peripheral register back to back (`SD_CTL`, the T0 counter, the USB `DMA_STAT`) at 288 MHz was suspected of starving the DMAs (the 48 MHz write failure of U-SD-1): a ≈ 1 µs CPU-only pause between reads (`delay::pause`) did **not** cure it; the core level did. The pause stays (it costs nothing measurable) | `atj2157_hal::delay` |
| USB split-phase bulk DMA | A bulk IN or OUT DMA of a whole piece (≤ 64 KiB) runs by itself after its start; the CPU may run an SD transfer meanwhile and wait for the USB DMA's done bit afterwards (`EndpointIn::start`, `EndpointOut::start`, `InFlight`). Reads (USB IN beside SD read DMA) work at every core level | `atj2157_hal::usb` |
| Card reader time budget | Before round 2 the card reader spent ≈ 90 % of its time loading code lines (≈ 5,000 NOR line loads/s, 1,300–1,550 per MiB moved): every USB DMA or SD wait slept and sent the USB task back through the executor and its `select`. With the waits spinning and a data phase in one poll, 25–50 loads per MiB | `firmware::usbdev`, `hot.toml` `usb-msc` |
| Linux transfer size | usb-storage on the workstation (Fedora 43) sends READ/WRITE(10) of at most 120 KiB (`max_sectors_kb` 120 = `max_hw_sectors_kb`); `dd` block sizes 1–16 MiB give the same rate | — |
| SD read at 24 MHz | 32 KiB per CMD18 + CMD12 takes 3.4 ms (9.6 MB/s; the bus alone 2.78 ms); at 48 MHz 2.0 ms (16 MB/s) | `card bench`, `usb msc stats` |

### Answered on the player by bring-up images, 2026-11-23

Raw numbers are in `docs/STATUS.md` §4; each item names the bring-up image
(`fw/bringup/<name>`, run with `cargo xtask dev ram <name> --test <name>`).

| Id / topic | Answer | Image |
|---|---|---|
| Interrupt masking at start | crt0 leaves BASEPRI = `0x40`; levels 1–3 stay masked until `hal::init` lowers it. Priority bytes `0x00/0x40/0x80/0xC0` work as four levels | hello |
| U-IRQ-2 | NVIC line 9 (no source) serves the software-pended RT executor at level 2 | hello |
| Timers | `CMU_TIMERnCLK = 1` (CK24M/24) gives an exact 1 MHz count: 10 s of T0 = 10,000,025 µs; T1 one-shot alarms wake on time (worst 21 µs late at 1 kHz). The port's `0xC0000104 \|= 1` is `LOSC_CTL` (32 kHz crystal enable) per HAL-0 | hello |
| U-WDT-1 (part) | Reboot = period code 0 + enable; the stage-2 mailbox `"ADFU"` then lands in USB recovery with SRAM0 intact | hello |
| U-LCM-1/2 | DMA blit with `IN_BUS = 1`, `EMDE`, `RS`, `RGB565_FORMAT = 1`, `DISP_SIZE = (h−1)<<16 \| (w−1)`, `STARTT`, DMA mode `0x9600` to `LCD_DATA`: the little-endian frame buffer goes out unchanged; no HOSC detour needed (LCD clock CK24M, `LCDC_CLK = 0`; read back as 0 with `CMU_LCDCLK` 0 on 2026-12-30, so the write after the LCD block's reset is not dropped). Panel id `7C 89 F0` (ST7735S); RAMRD read-back works in PIO mode | lcd |
| Keys | Idle ladder 1 = 743, ladder 2 = 837 (±3) | keys |
| Audio inputs on the board | The ADC's line front end (§2) is not brought out on the YM03: its one jack is the headphone output, and the inputs in use are the microphone and the FM tuner (U-AUD-4, U-AUD-13) [inferred: no line input has been found in the vendor configuration, the stock firmware or on the board]. Settings › Recording › Source offers Microphone and FM radio only (VER-13, 2026-11-27); `rec start line` stays for probing | recorder |
| Charger | `CHG_CTL` reset state `0x8C40073A`: CHGEN 0, `CHG_VLOT` 14 (4.1875 V), `STOPV` 1 (4.18 V), `ENCHGATDT` 1. Vendor sequence with code 4 gives `0x8C450738` and `CHG_DET = 0xB8` (CC phase, current > 87.5 %) | charge |
| U-SD (no card) | With no card, CMD8 returns STATE `0xCB8`: bit 4 set without bit 0 means "no response" | sd |
| SD speed | 24 MHz data clock (CK24M), 4-bit, multi-block DMA: 9.3 MB/s with 64 KiB requests | sd |
| SD clock while the card is busy | The data sheet says only "send continuous clock to support SDIO card" (§6.2.1; `SD_CTL.SCC`, bit 12, which we leave clear) and nothing about the clock between commands. The SD specification lets a host stop the clock while the card programs, but the card needs a clock edge to release DAT0. Seen on the player (U-SD-4): `DAT0S` rises by itself after a write with no command in between, so on this card the clock runs or is not needed. Not seen: a card left alone for 10-300 ms and looked at once (`card bench late`, BOOK-GAP). A pulled card's DAT0 reads high (51 kΩ pull-up, §6.2.1): "not busy" never means "stored" | sd |
| SD write busy time (2026-12-25) | A card can hold the bus far longer than the specification's 250 ms: an old 1.9 GB card (CSD v1, CID manufacturer `0x00`, OEM `0x3000`) was busy for 1.14–1.15 s inside one 64-block write (6 ms otherwise), in two runs of 100 such writes from LBA 46. A data command given up on (DMA aborted at 1.0 s) leaves the host controller stuck: every later command, CMD13 included, timed out for 5 s more; `Sd::new` (reset of the block) clears it. Limits: `orpheus_sdcard::data_limit_ms` | sd, firmware |
| The same old card's pauses (2026-12-26) | The 1.9 GB SDSC card above (3,934,208 blocks) stands still for 1.09–1.13 s about once in every 768 KiB written, with stretches of 4.6–5 MB without a pause; only the first pass over sectors not used before had none in 60 s. `card bench paced` (feature `card-trace`), 60 s into reserved clusters, two runs each, pauses over 250 ms: 176 KB/s in 8 KiB pieces unaligned 6 and 7, aligned 8 and 9, 16 KiB 8 and 8, 32 KiB 7 and 9, 64 KiB 6 and 3, one open 1 MiB CMD25 fed in 8 KiB pieces 5 and 5; 88 KB/s in 8 KiB 3 and 7, 16 KiB 7 and 7; 24 KB/s in 8 KiB 2 and 2. It goes by the amount written AND by the place on the card: a 5-minute WAV tape (54 MB into a new reserved ring) had 14 pauses, all in its first 15 MB and 85 s (17.4 s of sound lost), and none in the 39 MB after; why was not tested. Piece size, alignment, reserved clusters or one open write do not avoid it (the open writes had fewer, never none). To ride it out a buffer must hold 1.13 s. This says nothing about other cards: a newer one has not been measured. Erasing first (CMD38) was not tried: on SDSC a card may erase in larger units than asked. **Where it pauses (2026-12-31, device session, card reader mode, 16 KB `O_DIRECT` writes; details in `docs/status-inbox/DEVICE-2026-12-25.md`):** in some 4 MiB blocks of the card (8,192 sectors) it stops for 1.08–1.19 s after every 1,536 sectors (37 of 50 distances), in most blocks never. Two blocks that a pass left written in part stopped all through the next whole pass, and not in the three after it. But 175 and 177 stopped at the test file's very first write, and 178, never written in part by the test, in both slow passes (200 KB/s); while 196–199 took eleven whole passes, slow ones, rests of 1.5 s and a 4 KB write elsewhere four times a block with two stops in all. So writing in part makes blocks bad, something else does too, and **the cause is not known**. Open, for after the release: a block after 1, 2 and 4 fast whole passes, each followed by a slow one; whether an erase (CMD32/33/38, which the HAL does not have) makes a block good: `blkdiscard` on the file's own sectors in a card reader of the PC, which needs a person to move the card. A single sector away from the last write took about 205 ms, the way back to it 86–605 ms | sd, recorder |
| SD data and memory addresses (2026-12-31) | The card's DMA takes memory only at multiples of 4 in `0x100000–0x137FFF` (`yoton_bsp::card`, `dma_ok`; the rule is from our driver, other addresses were not tried). For any other address the driver reads sector by sector, each a command of its own, and copies. By the player's log one command for one sector takes 1.1 to 1.4 ms on the old 1.9 GB card, so 17 of them were most of a step of 26 to 34 ms (reckoned). Read into a multiple of 4, starting at a sector | sd (RINGALIGN, PREPSECT) |
| One multi-block write fed in pieces (2026-12-26) | Works: `BLK_NUM` = all blocks (2,048 tried), `TM_WRITE` without `TOUTEN`, then one DMA transfer per piece; the controller waits for its FIFO in between (46 ms tried). End: `TS` clears after the last block, then CMD12, 0.9 ms. Ending one early was not tried | sd (`Sd::open_write`) |
| U-DMA-1 | The general DMA reads a PCM ring at `0x304000` through `0x18000000` | audio |
| U-DMA-2 | Reload mode re-arms automatically; the half-transfer interrupt needs `DMAIE` bit n+16 (pending bit n+16); then half/complete interrupts alternate | audio |
| DAC rate | Consumption measured against T0: 44,168 Hz for 44.1 kHz and 48,076 Hz for 48 kHz (≈ +0.15 %); **answered 2026-11-28 (AQ-0b): the DMA over-delivered into an overflowing FIFO (U-AUD-7); the DAC plays 44,099 Hz** | audio |
| U-FM-1 (part) / U-ACC-1 | Software I2C with released (open-drain) lines and the 10 kΩ pad pull-ups works at the driver's "100 kHz" setting; devices at 0x10, 0x11, 0x60 (tuner, RDA5807 id `0x5804`) and 0x27 (accelerometer, id `0x13`). **Correction (AU-PERF, 2026-11-25, from the code):** that setting timed each half period with `delay::spin_us(5)`, which spins about 15 µs (`cortex_m::asm::delay(n)` runs `n` loops of 3–4 cycles and is given `core_hz / 1 MHz × us`), so the bus was proven at roughly 30 kHz, not 100 kHz. The driver now times half periods on T0 (100 kHz in fact): U-I2C-1 | i2c |
| Tuner bands (from the vendor tables, [code], FM-1) | All three init tables set register 07h bit 9, so `BAND = 11` is 65–76 MHz (not 50–76): the Wide region is 65–108 MHz in two hardware bands. The vendor's volume write leaves 05h's low byte at 0x80 plus the volume (LNA input LNAP, LNA current field 0); FM-1 does the same | `orpheus-fm` |
| NOR | FAST READ by DMA: 175 µs per 1 KiB line at `CMU_SPI0CLK = 0x200`, 693 µs at `0x101`; 4 KiB erase + program + verify works in the free region | nor |
| PA volume / U-BT-2 (part) | `PA_CTL[14:12]` (PA volume) left at 0 makes the analogue output practically silent; 7 (vendor music value) gives full level. Measured 2026-11-24 with the Bluetooth module streaming to a host A2DP sink: 522 Hz test tone at PA 0 → digital silence, at PA 7 → RMS within 1.06 dB of the reference decode (DAC volume 0 dB). So the module's analogue tap is **after the PA** (post-amplifier, post-volume). Read registers live with `xtask dev mem` (word reads; byte reads of the DAC block return 0) | firmware |
| Bluetooth sink volume | After connect the sink's AVRCP absolute volume starts at 0 (BlueZ `MediaTransport1.Volume = 0`) until the source sends command 0x26: the stream is silent without it | firmware |
| ADC FIFO layout (U-AUD-12) | 24-bit samples left-aligned in bits 31:8 of the FIFO word; the 16-bit DMA width (FIFOCTL `0x93`, DMA mode `0x0014008B`) delivers the top 16 bits, two samples per 32-bit word, first in the low half. Mic: left input `MIC_MIX_CTL` 0x10C + left feedback buffer `ADC_CTL` 0x70080 (2026-11-24) | firmware |
| USB interrupt IN (U-USB-11, part) | The HID boot keyboard on EP 0x81 (interrupt IN, 8 B, bInterval 4) delivers every report: 24 reports for a 12-character string read on hidraw, none lost or doubled (2026-11-24) | firmware |
| Headphone output is direct drive | With the jack connected to a grounded input (the workstation's microphone input, sharing ground with the USB cable) the firmware failed to initialise the microSD card at boot every time; unplugged, it booted at once. The output's return is the amplifier's virtual ground (`PA_CTL` bit 6, VRO; `PA_OUTPUT_MODE = 1`), so a grounded input shorts it. **Never connect the headphone jack to equipment that shares ground with the USB host**; use a 1:1 audio isolation transformer (ground-loop isolator) or the Bluetooth capture for measurements (2026-11-24) | firmware |
| Bluetooth module HID record | Subclass 0xC0, report 1 boot keyboard (modifiers, LEDs, 3 keys, usages 0–255), report 2 consumer control (Vol±, Mute, Play/Pause, Next, Previous, Recall last, Rewind); **no mouse**; virtual cable, normally connectable, supervision timeout 5000. Read by raw SDP from the workstation 2026-11-24 | firmware |
| Bluetooth module SDP | The module (`ATS2851`, appears as "ZS285AH_TARNS") offers A2DP source+sink, AVRCP CT/TG, HFP HF/AG, **HID (0x1124)** and PnP records to a host; pairing used no PIN prompt (host agent NoInputNoOutput) | firmware |
| Bluetooth module identification | The matching spare YM03 shows a `BT8` daughterboard with an `ATS2851` chip. A live probe on 2026-11-29 returned the same model over UART1. Passive startup sampling observed 13 falling edges on GPIO39 (module TX), one on GPIO38 (module RX), and 8,975,610 samples. Actions lists a 234 MHz 32-bit RISC CPU, 203 KB RAM, 16 Mbit SPI NOR, two UARTs and a 4 × 4 mm QFN32 package. The four round pad assignments remain open. [Board photo](../photos/PXL_20261129_132034528.NIGHT.jpg) [Actions transmitter specifications](https://www.actionstech.com/index.php?id=3575&siteId=4) | photo, firmware, vendor |
| Bluetooth startup timing | The factory module's Ready frame completed 959.9–961.5 ms after asserting enable over eight sampled starts. With four identity requests queued 0–150 ms after Ready, ACKs arrived 1,150.2–1,151.5 ms after enable. [Measurement and replay](../STATUS.md#2026-11-29--ym03-factory-bluetooth-startup-timing) | ATJ2157 timer and UART |
| Bluetooth GPIO31 and UART flow control | With the player driving GPIO31 high, the factory module completed Ready and both identity reply frames. During a 25 ms high pulse started after the first identity byte, the final 12 bytes arrived in 1.043 ms. The module-side pad connection remains open. [Capture](../STATUS.md#2026-11-29--ym03-bluetooth-gpio31-and-uart-flow-control) | ATJ2157 GPIO and UART |
| Bluetooth controller version | Standard HCI remote-version read on 2026-11-29 returned company `0x03E0` (Actions Technology), LMP version `0x09` (Bluetooth 5.0), and subversion `0x0201`. Page-0 features were `BF FE 0D FA DB BD 79 87`. [Bluetooth SIG Assigned Numbers](https://www.bluetooth.com/wp-content/uploads/Files/Specification/HTML/Assigned_Numbers/out/en/index-en.html) | firmware |
| Bluetooth firmware build and ISA | UART command `06 03` returned firmware code `0x00010101` on the connected YM03. Command `06 01` returned protocol bytes `01 00`. The decoded AGPTEK ATS2851 reference stores firmware code `0x00070700` and contains little-endian MIPS32r2 and MIPS16e startup code. The connected module's exact image remains unavailable. [Firmware investigation](../STATUS.md#2026-11-29--bt-firmware-investigation-d-6) | firmware, vendor reference |
| Bluetooth module startup RAM | The AGPTEK boot and system entries select stacks at `0xbfc4bff0` and `0xbfc2d118` respectively. Boot calls ROM directory slot `0x1c` with a 32-byte buffer at `0xbfc20ee0`, then stores its fourth entry argument there. The system entry relocates the exception code and data into RAM starting at `0xbfc21000`. The usable ranges on BT8 remain open. [Reference startup](../STATUS.md#2026-11-30--ats2851-replays-archived-startup-through-ram-initialization) | vendor reference, emulated |
| Bluetooth module interrupts | AGPTEK Timer0 uses source 4. DMA channels 0–4 use sources 18–22 and channels 5–7 use 39–41. The pending banks start at `0xc00b0000` and the enable banks at `0xc00b0010`. The CPU's live peripheral interrupt routing remains open. [Reference interrupt routing](../STATUS.md#2026-11-29--ats2851-timer0-and-dma-interrupt-routing) | vendor reference, modeled |
| Bluetooth controller callbacks | The AGPTEK dispatcher at `0xbf02c3f0` calls its receive callback with packet pointer, total byte count and HCI kind in `a0`, `a1` and `a2`. The prototype's RAM interface stages events and ACL packets for the foreground. YM03 callback registration and controller startup remain open. [Callback evidence](../STATUS.md#2026-11-29--ats2851-controller-callback-inbox) | vendor reference, modeled |
| Bluetooth module ADC FIFO | The AGPTEK ATS2851 reference enables bit 24 of `0xc0001008` before ADC setup. It clears bit 0 of `0xc005100c`, writes `0x0b`, then sets bit 7. Its stop path clears bit 0. The BT8 board's input routing and physical DMA remain open. [ADC FIFO probe](../STATUS.md#2026-11-29--ats2851-adc-fifo-and-clock-probe) | vendor reference, modeled |
| Boot ROM without ymon | The ROM's ADFU jump (0x20) starts a payload at `0x11E000`; the HAL's `nor::init` and polled reads work from there; ROM entries `0x11D5`, `0x1259`, `0x1145` then re-enter USB recovery with `0x122000–0x131FFF` intact. 2 × 8 MiB in 234 s (2026-12-30, contributor anibarro's stock YM03) | payload-norread |
| Original firmware's flash, raw | Sector 0 is scrambled like the rest (starts `76 22 6F 23`), so the record's type 0xA5 is not visible; the sampled parts of `0x7DF000–0x7DFFFF` are erased; `0x7E0000` starts `AA 55` and is not scrambled (2026-12-30, contributor anibarro's stock YM03) | payload-norread |
| Boot record | 512 bytes at NOR 0, loaded to `0x101000`, entered at `0x101011`: halfword 0 = `0x1234` + the sum of the other 255 halfwords, byte 2 = `0xA5`, byte 3 = `0x01`; no signature. Tried descrambled, then plain; without a valid record the ROM goes on to SD and then USB recovery. It has no key for recovery (companion repository, FINDINGS §8, §10; the record is `orpheus_proto::bootrec`). Our stage 1 runs from RAM on a stock player and ends in USB recovery when stage 2's place is erased (2026-12-30, the same unit); the ROM started it from the NOR, plain, before the original's own bytes, after a watchdog restart (2026-12-30, contributor anibarro's stock YM03) | stage1, `orpheus-ramtest --boot`, `orpheus-boottest` |
| Scrambling differs between players | The stock flash is XORed with a key stream that repeats every 1 KiB at most. In the reference player's dumps (raw and descrambled, companion repository) bytes 2–3 of sector 0 are `B2 DD` for `A5 01`; contributor anibarro's player has `6F 23` there. If its record is of the same type, its key stream is another one, so one player's backup would not start in another. **Inferred** from two units, not tried (2026-12-30). The installer knows a player by it: bytes 0x200–0xFFF of sector 0, which an install keeps, must be the backup's (`orpheus_host::flows`, 2027-01-01). Were they equal in two players, the key stream would be too, and the backup of either would fit both | FORK-2, dumps only |
| Vendor area above `0x7E0000` | The original firmware writes there between two starts: sectors `7E0`, `7E1`, `7E2`, `7E6`, `7E8`, `7E9`, `7EC`–`7F2`, `7F6` (× 0x1000) had changed within hours; nothing below had (2026-12-30, contributor anibarro's stock YM03). On another unit `7E7`, `7E9`, `7EA`, `7EC`, `7EE`, `7EF`. It is the settings log of `docs/hw/system.md` §9.3, whose two blocks take turns, so no sector of it can be counted on to stay: it proves no player | `orpheus-ramtest`, `xtask dev restore vendor --verify` |
| ROM's USB link taken over | A program in RAM can serve the bulk endpoints the ROM has set up, polled, without a bus reset: 8 MiB read in 24 s, the same connection after 20 s of rest and after the host closed and opened it (2026-12-30, contributor anibarro's stock YM03) | payload-monitor |
| Flash writes in recovery mode | Erase, page program and read back of 34 sectors and sector 0 by RAM payloads on the ROM's clocks passed; the original firmware then started as before (2026-12-30, contributor anibarro's stock YM03) | payload-norwrite |
| Boot ROM: watchdog | The ROM writes `WD_CTL` (`0xC003001C`) = `0x1D` at its start and before each record it loads (function `0x28D8`: on, reset, code 6 = 11.2 s): stage 1 starts with the watchdog armed, and a hang in stage 1 or 2 ends in a reset. Its USB recovery loop feeds it. Its fault handlers are endless loops that do not. The ROM's code run in an emulator (2026-12-30, the reference player's dump); on a player: `dev stage1-ramtest --hang` | `boot-emu` test `rom` |
| Boot ROM: sector 0 blank or half written | The ROM tries NOR `0x0`, `0x1000` and `0x10000`, each descrambled and plain (byte 2 = `0xA5` or `0x5A` and the sum), then the SD card, then USB recovery (`0x1144`). Its code, emulated, ends there after a cut at each of the 17 steps of writing sector 0, both ways, and with sector 0 blank, zero or random (2026-12-30). NAND, eFuse and SD were stand-ins that found nothing | `boot-emu` test `rom` |
| Boot ROM: RAM it uses | Before stage 1 starts, the ROM writes only below `0x107F00` (emulated, 2026-12-30). What the firmware left above it, the area `0x137C00–0x137FFF` included, is there after a reset; [HW] for the mailbox | `boot-emu` test `rom` |
| Power key held | `ONOFF_CTL` (`PMU+0x2C`) resets the chip in hardware after 8 s by its reset values ([5:4] = 1, [3:2] = 0) [DS] §4.1.4.8; the original firmware sets "restart" with the same time. **Not tried** on a player. It starts the same boot record again: against a boot code that hangs it helps only through stage 1's mark | datasheet |
| Boot ROM: returning to it | A payload started with the ADFU jump (0x20) that returns leaves the ROM not answering on USB (2026-12-30, contributor anibarro's stock YM03). It must re-enter recovery (the player leaves the bus) or be run by a monitor that serves the USB link itself | `orpheus-ramtest --boot` |

## 10. Rules for hardware discovery work

1. One question per bring-up image or poke session; write the raw numbers into
   the log, then the conclusion here.
2. Read before write. Dump the block's registers first; keep the dump in
   `docs/hw/dumps/` (text) so the reset state is known.
3. Never write a register in the PMU regulator/charger group, the eFuse block
   or NOR sector 0 as an experiment (07 §7).
4. A test that could leave the player needing a key press says so and is
   scheduled as a user check.
5. When a vendor sequence is copied without understanding, mark it `VERBATIM`
   (02 §10 rule 8) and add an entry here.
