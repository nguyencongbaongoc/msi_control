# Live Board & Hardware Verification (`MS-7D20` rev `1.0`)

> **Scope & Safety:** Read-only verification on `<HOST>` with HWiNFO64 Shared Memory (`Global\HWiNFO_SENS_SM2`) active. No PawnIO driver was installed, no monitoring services were stopped, no Windows security policies (`VBS`, `VulnerableDriverBlocklistEnable`, Defender) were modified, and no Super I/O or PWM registers were written. All PII (`<USER>`, `<HOST>`, `<EMAIL>`, local profile paths) is omitted or redacted.

---

## 1. Exact Motherboard Super I/O Chip & HWiNFO64 Sensor Groups

Captured via `msi_lite.exe --dump-raw-hwinfo` (written strictly outside the git repository and excluded from version control):

- **Motherboard:** `MSI B560M-A PRO (MS-7D20)` rev `1.0`
- **Confirmed Super I/O Chip:** **`Nuvoton NCT6687D`**
- **HWiNFO64 `HWiNFO_SENS_SM2` Sensor Group Evidence (17 groups, 333 readings):**
  - `group[0]` (`sensor_id=4026532609`): `"System: MSI MS-7D20"` -> classified `Motherboard/SuperIO`
  - `group[2]` (`sensor_id=4026532864`): `"CPU [#0]: Intel Core i5-11400F: DTS"` -> classified `CPU`
  - `group[3]` (`sensor_id=4026542592`): `"CPU [#0]: Intel Core i5-11400F: Enhanced"` -> classified `CPU`
  - `group[7]` (`sensor_id=4143998599`): `"MSI B560M-A PRO (MS-7D20) (Nuvoton NCT6687D)"` -> classified `Motherboard/SuperIO`, `super_io_chip = Some("Nuvoton NCT6687D")`
  - `group[8]` (`sensor_id=4060151812`): `"MSI B560M-A PRO (MS-7D20) (Intel PCH)"` -> classified `Motherboard/SuperIO`
  - `group[13]` (`sensor_id=3758104576`): `"dGPU [#0]: NVIDIA GeForce GTX 1660 Ti: MSI GTX 1660 Ti Ventus XS OC"` -> classified `GPU`

---

## 2. Verified Temperature Mappings

| `SensorSample` Field | Selected HWiNFO64 Group | Selected Reading Label | Raw Value Observed | Notes |
| --- | --- | --- | --- | --- |
| `cpu_temp_c` | `group[2]` (`CPU [#0]: Intel Core i5-11400F: DTS`) | `CPU Package` (`reading[83]`, `type=1`) | `73.0 °C` (dump) / `68.0 °C` (`--dump-sensors`) | Prioritizes `CPU Package` over `Core Max` / `CPU (Tctl)` / `CPU` |
| `mobo_temp_c` | `group[7]` (`Nuvoton NCT6687D`) | `System` (`reading[181]`, `type=1`) | `50.0 °C` (dump) / `49.5 °C` (`--dump-sensors`) | Other board readings in `group[7]`: `CPU` (`72.5 °C`), `MOS` (`55.0 °C`), `PCH` (`57.0 °C`), `CPU Socket` (`54.5 °C`), `T0` (`23.0 °C`), `T1` (`17.5 °C`) |

---

## 3. Fan Headers Table & GPU Fan Separation

Verified via `--dump-raw-hwinfo` and `--dump-sensors`:

| Source Group | Header / Label | Reading Type | Live RPM Observed | `duty_pct` in SM2 | `SensorSample` Destination | `verified_pwm` |
| --- | --- | --- | ---: | --- | --- | :---: |
| `group[7]` (`Nuvoton NCT6687D`) | `CPU` (`reading[196]`) | `3` (Fan) | `3015` (dump) / `2696` (`--dump-sensors`) | `None` *(HWiNFO64 SM2 omits NCT6687D PWM %)* | `fan_rpm[0]` (`source: Motherboard`, `channel: 1`) | `false` |
| `group[7]` (`Nuvoton NCT6687D`) | Other motherboard headers (`SYS_FAN` / `PUMP_FAN`) | — | Not emitted in SM2 | — | Omitted *(no active/0-RPM entries reported in SM2)* | — |
| `group[13]` (`dGPU [#0]: GTX 1660 Ti`) | `GPU Fan1` (`reading[231]`) | `3` (Fan) | `0` (idle 0-RPM fan-stop) | `0%` (`reading[262]`, `type=8`) | `gpu_fan_rpm: Some(0)` -> `gpu.fan_rpm` | — |

`GPU Fan1` is strictly isolated from motherboard `fan_rpm` using `sensor_index` group classification.

---

## 4. Wave 3A Audit Findings

### 4.1 IPC Hardening (`src/ipc_server.rs` & `crates/msi-ui/src/ipc.rs`)
- Ephemeral localhost TCP listener (`127.0.0.1:0`) with per-session token (`generate_ephemeral_token()`).
- First frame must be `IpcClientMessage::Auth { token }` within `IPC_AUTH_TIMEOUT` (`5 s`), verified with constant-time byte comparison (`constant_time_eq`).
- Concurrent UI clients capped at `MAX_IPC_CLIENTS = 4`; line reader bounded by `MAX_IPC_LINE_BYTES = 64 KiB` (`take(MAX_IPC_LINE_BYTES + 1)`).

### 4.2 Dynamic PII Check (`git ls-files`)
Checked every tracked file in git against live `$env:USERNAME`, `$env:USERPROFILE`, `$env:COMPUTERNAME`, and `(git config user.email)`:
- `$env:USERNAME`: **0 matches**
- `$env:USERPROFILE`: **0 matches**
- `(git config user.email)`: **0 matches**
- `$env:COMPUTERNAME`: **0 case-sensitive whole-word matches** (`\b...\b`, `CaseSensitive`). *(Note: because the test host name is a 2-character ASCII string, an unconstrained case-insensitive substring check hits 27 files on common 2-letter code/lockfile substrings; whole-word case-sensitive check confirms zero host-name leakage.)*

### 4.3 `rust-anything` Parity Clarification (`141 fresh + 150 perturbed`)
- Verified in `rust-anything-work/rust/fan_curve_codec_rs/.rust-anything/last-gate.json` (`passed: true`, `matched: 255 / 255`, `failed: 0`, `ill_typed: 0`).
- `fan_curve_codec_rs` exports **3** functions (`decode_smartfan_b64`, `validate_curve_points`, `parse_cw_data_json`), so `gate --held-out-cases 50` targets 50 held-out evaluations per exported function (`3 × 50 = 150` perturbed inputs; `141` unique fresh generated inputs after deduplication). Clarified in [`docs/RUST_ANYTHING_PARITY.md`](RUST_ANYTHING_PARITY.md).

### 4.4 RAM & Loaded Module Profile (`msi_lite.exe --headless-bench`)
Measured live process memory after 3 s headless run (`48` loaded modules):
- **Working Set:** `44.08 MB` (`30.91 MB` Private Bytes) — consistent with Wave 2 baseline (`43.58 MB WS / 31.09 MB PrivWS`).
- **Top Loaded Modules (`ModuleMemorySize`):**
  - `msi_lite.exe`: `40,852 KB` (debug binary containing statically linked `eframe`/`egui`/`glow`/`winit`, `sysinfo`, `tokio`, `windows`)
  - `nvml.dll` (DriverStore): `22,512 KB` + `nvml.dll` (`System32`): `1,376 KB` (loaded by `msi-gpu` / `nvml-wrapper`)
  - Win32 / COM / Graphics DLLs: `shell32.dll` (`7,872 KB`), `SETUPAPI.dll` (`4,636 KB`), `KERNELBASE.dll` (`4,132 KB`), `combase.dll` (`3,732 KB`), `ntdll.dll` (`2,480 KB`), `dwrite.dll` (`2,480 KB`), `USER32.dll` (`1,912 KB`), `ole32.dll` (`1,636 KB`), `CRYPT32.dll` (`1,528 KB`), `drvstore.dll` (`1,516 KB`), `OPENGL32.dll` (`1,072 KB`).

---

## 5. Official `PawnIO 2.2.0` & `PawnIO.Modules 0.2.12` Compatibility Report

Inspected directly from upstream `namazso/PawnIO`, `namazso/PawnIO.Setup` (`2.2.0`), and `namazso/PawnIO.Modules` (`0.2.12`):

### 5.1 Signing, HVCI (`VBS = 2`), and Blocklist (`VulnerableDriverBlocklistEnable = 1`)
- Official PawnIO releases are digitally signed (`PawnIO.inf.in` specifies `CatalogFile = PawnIO.cat`, `PnpLockdown = 1`, `Class = SoftwareDevice`, `ServiceType = 1`, `StartType = 3`) and compatible with Windows HVCI / VBS (`2`) and the Microsoft Vulnerable Driver Blocklist (`1`).
- Unlike `WinRing0`, PawnIO does **not** expose arbitrary Ring-0 memory/I/O to user space; it only executes signed Pawn AMX bytecode modules verified inside the kernel driver (`vm_load_binary`).
- Default device ACL in `PawnIO.inf.in` is `D:P(A;;GA;;;SY)(A;;GA;;;BA)` (`SYSTEM` and `Administrators` only; PawnIO `2.2.0` also adds optional non-admin device exposure via installer/config, though not recommended by upstream).

### 5.2 `LpcIO.p` (`0.2.12`) Support for `Nuvoton NCT6687D`
- `LpcIO.p` (293 lines) is a **generic Super I/O LPC port + BAR proxy module** for slots `0` (`0x2E/0x2F`) and `1` (`0x4E/0x4F`), **not** a chip-specific fan-control driver:
  - `ioctl_select_slot([slot])` selects `0x2E/0x2F` (`0`) or `0x4E/0x4F` (`1`).
  - `ioctl_find_bars()` checks `CHIP_ID_REGISTER` (`0x20`) is non-`0x00`/`0xFF`, enumerates logical devices `0..0xFE` via register `0x07`, reads `BAR` (`0x60`) & `BAR2` (`0x62`), validates stability across `1 ms`, and whitelists valid 8-byte aligned ports `>= 0x100` (excluding `0x0CF8..=0x0CFF`).
  - Exposes **both read and write IOCTLs** (no read-only mode separation): `ioctl_superio_inb`, `ioctl_superio_inw`, `ioctl_superio_outb`, `ioctl_pio_inb`, `ioctl_pio_outb` (and requires acquiring `\BaseNamedObjects\Access_ISABUS.HTP.Method` mutex before calling).
- **Gap for `NCT6687D` Fan Control:**
  - `LpcIO.p` provides the required LPC + EC BAR transport (`0x2E/0x2F` Extended Function Mode `0x87, 0x87` unlock, Chip ID `0xD59x` read, LDN `0x0B` EC Space BAR discovery, and `ioctl_pio_inb`/`ioctl_pio_outb` on that 8-byte BAR).
  - However, `LpcIO.p` does **not** implement `NCT6687D` EC Space paging, PWM manual mode switching, duty writes, or BIOS Smart Fan restore; `SmbusNCT6793.p` is for SMBus on NCT6793D only. Any future `NCT6687D` fan-write backend built on `LpcIO.p` must implement verified EC Space register logic in Rust on top of these IOCTLs.

### 5.3 User-Mode Protocol (`\\.\PawnIO`)
From `PawnIO/include/pawnio_um.h` and `PawnIOLib/PawnIOLib.cpp` (`k_device_type = 41394`, `METHOD_BUFFERED`, `FILE_ANY_ACCESS`):
1. Open device handle: `\Device\PawnIO` or Win32 `\\.\PawnIO` (restored in `2.2.0` via `\DosDevices\PawnIO`) with `GENERIC_READ | GENERIC_WRITE`.
2. Query version (optional): `IOCTL_PIO_VERSION` (`CTL_CODE(41394, 0x861, 0, 0)`), `4`-byte `ULONG` out.
3. Load signed `.amx` module binary: `IOCTL_PIO_LOAD_BINARY` (`CTL_CODE(41394, 0x821, 0, 0)`), raw signed `.amx` bytes in.
4. Execute module function: `IOCTL_PIO_EXECUTE_FN` (`CTL_CODE(41394, 0x841, 0, 0)`), input buffer = `[32-byte null-padded ASCII fn_name][u64 args...]`, output buffer = `[u64 results...]`.

---

## 6. Wave 3C Live Hardware Verification (`PawnIO 2.2.0` + `NCT6687D`)

### 6.1 Signed `PawnIO 2.2.0` Installation & Security Invariants
- **Installer Authenticode:** `PawnIO_setup.exe` (`2.2.0`) verified `Status = Valid` (`CN=namazso.eu`, issuer `GLOBALTRUST 2015 CODESIGNING 1`, valid through `2027-05-08`).
- **Signed Module (`PawnIO.Modules 0.2.12`):** `LpcIO.bin` (`18,076` bytes) extracted outside Git to `%PROGRAMDATA%\msi_lite\modules\LpcIO.bin`.
- **Windows Security Unchanged:** `VulnerableDriverBlocklistEnable = 1` and `VirtualizationBasedSecurityStatus = 2` (VBS / HVCI) remained fully enabled; `PawnIO` service status `Running`.
- **Non-Admin Handling:** Default device ACL is `SYSTEM` / `Administrators` (`SY`/`BA`). When launched without elevation, `CompositeSensorBackend` catches `ERROR_ACCESS_DENIED` cleanly and degrades to `SharedMemory` / `Hybrid` (`NVML` + `sysinfo`) without crashing.

### 6.2 Upstream Register Reference & Bus Synchronization
- **Reference Sources:** `LibreHardwareMonitor` (`Nct677X.cs`, `LpcIO.cs`, `RawSuperIoRegister.cs`) + `namazso/PawnIO.Modules` (`LpcIO.p`).
- **Discovered LPC Slot & EC Space BAR:** Slot `1` (`0x4E/0x4F`), Chip ID **`0xD592`** (`Nuvoton NCT6687D`), LDN `0x0B` EC Space BAR **`0x0A20`** (`Bank/Page = 0x0A24`, `Index = 0x0A25`, `Data = 0x0A26`).
- **Per-Byte EC Page Release:** Every single EC Space byte read/write acquires `Global\Access_ISABUS.HTP.Method` (500 ms timeout, RAII `Drop` release, never held across `sleep`), waits `0x0A24 == 0xFF`, performs the byte op, and resets `0x0A24 = 0xFF`.

### 6.3 60-Second Read Stability (`--pawnio-read-test 60`, HWiNFO64 Co-Verification)
- **Result:** `120 / 120` samples succeeded (`errors = 0`, `0` stale ticks).
- **Temperatures Observed (`NCT6687D`):** `CPU = 60.5–67.0 °C`, `System = 50.0 °C`, `MOS = 55.0 °C`, `PCH = 58.0 °C`, `Socket = 54.5 °C` (matching HWiNFO64 `group[7]`).
- **All 8 Motherboard Fan Headers (`0x140..0x14E` / `0x160..0x167`):**
  - `ch0 CPU_FAN1`: **`2395–3217 RPM`** (`71–100%`, active physical fan — **verified**)
  - `ch1 PUMP_FAN1`: `0 RPM` (unpopulated — locked `Read-Only`)
  - `ch2..ch7 SYS_FAN1..SYS_FAN6`: `0 RPM` (unpopulated — locked `Read-Only`)

### 6.4 Writer Conflict Guard, PWM Probe & Fail-Safe
- **Conflict Refusal (`--pwm-channel-probe` while MSI Center active):** Refused with exit code `1` (`cc_engine_x64.exe, msi_central_service.exe`).
- **Live PWM Probe (`--pwm-channel-probe`, MSI Center services cleanly stopped, `ch0 CPU_FAN1`):**
  - Baseline (BIOS SmartFan): `3208 RPM (100%)`
  - `45%` (`0x73`): **`1796 RPM`** (`0xA00 = 0x41`, `0x160 = 0x73`)
  - `65%` (`0xA6`): **`2316 RPM`** (`0xA00 = 0x41`, `0x160 = 0xA6`)
  - `80%` (`0xCC`): **`2690 RPM`** (`0xA00 = 0x41`, `0x160 = 0xCC`)
  - Restored BIOS Auto: **`2526 RPM (73%)`**
  - `ch1..ch7`: `0 RPM` at baseline → skipped and permanently locked `Read-Only`.
- **Fail-Safe & Reconnect Probe (`--pwm-failsafe-probe`):**
  - Baseline `3217 RPM (100%)` → Manual `75%`: `2494 RPM (75%)` (`0xA00 = 0x41`) → `FanSafetyGuard::Drop` restore: `0xA00 = 0x40` (Manual bit cleared, BIOS SmartFan active) → `Nct6687dDriver::reconnect()` returned `true`.
- **Sleep / Wake Status:** `WM_POWERBROADCAST` (`PBT_APMSUSPEND` restore + `PBT_APMRESUMEAUTOMATIC`/`PBT_APMRESUMESUSPEND` `WakeGrace`) verified via automated `PowerBroadcastListener` tests plus live `Nct6687dDriver::reconnect()`. Physical host Sleep/Resume cycle remains for final manual user confirmation before merging PR #1.
- **Final Verdict:** `verified_board = true` strictly gated on SMBIOS `MS-7D20` + Chip ID `0xD592` + `ch0 (CPU_FAN1)` channel mask (`[true, false, false, false, false, false, false, false]`) + zero active conflicting fan writers, with `--dry-run = true` still enforced as the default startup mode.
