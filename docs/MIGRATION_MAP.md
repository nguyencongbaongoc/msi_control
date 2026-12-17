# Migration Map (`msi_lite`)

Classification of every `msi_lite` component based on live machine evidence in [`docs/RECON.md`](RECON.md) and `rust-anything 6.1.0` capabilities on `<HOST>`.

---

## Default Hardware Read Backend & Hybrid Fallback Strategy

### Best Feasible Default Backend Right Now: `NativeUserModeBackend`
With `VulnerableDriverBlocklistEnable = 1` and VBS active (`2`), `PawnIO` absent, `root\LibreHardwareMonitor` absent, and `Global\HWiNFO_SENS_SM2` / `MAHMSharedMemory` currently closed, the **only zero-driver, zero-elevation backend that works out of the box right now without modifying Windows security** is **`NativeUserModeBackend`**:
1. **NVIDIA GPU Telemetry (`nvml-wrapper` -> `C:\Windows\System32\nvml.dll`):** Verified live on the GTX 1660 Ti (temperature °C, fan speed %, power draw W, core/memory clocks, utilization) in standard user mode.
2. **CPU Load, Memory & Process Metrics (`sysinfo` + Win32 PDH / `Win32_PerfRawData_*`):** Verified working in standard user mode across all 12 logical cores and 15.88 GB RAM.
3. **Windows Power Plans (`windows` crate -> `powrprof.dll`):** Enumerates and switches all 5 discovered power schemes (`Balanced`, `High performance`, `Power saver`, `Ultimate Performance`) via official Win32 APIs.

> **Honest Scope Limitation:** On the B560M-A PRO without a kernel sensor driver or external SHM bridge, Windows does **not** expose CPU package/core temperatures or motherboard Super I/O fan RPMs to standard user-mode APIs (`MSAcpi_ThermalZoneTemperature` returns 0 instances).

### Hybrid Fallback & Auto-Promotion Chain (`HybridSensorBackend`)
`msi_lite` wraps `NativeUserModeBackend` inside a tiered `HybridSensorBackend` that auto-promotes when higher-detail channels appear and degrades gracefully when they close:

1. **Tier 1 — Always-On Core (`NativeUserModeBackend`):** `nvml-wrapper` + `sysinfo`/PDH + `powrprof.dll`. Never requires admin or third-party apps.
2. **Tier 2 — Zero-Driver Shared Memory Bridge (Auto-Detected):** Read-only probe of `Global\HWiNFO_SENS_SM2` (HWiNFO64 `8.48` is already installed on `<HOST>`) and `MAHMSharedMemory` (MSI Afterburner `4.6.6` is already installed). If the user launches HWiNFO64 with Shared Memory Support enabled, `msi_lite` automatically enriches telemetry with CPU package/core temps, VRM/board temps, and Super I/O fan RPMs without touching any kernel driver or Windows security setting.
3. **Tier 3 — Optional WMI / Signed `PawnIO` Backend (Future / Opt-In):** Probe `root\LibreHardwareMonitor` WMI if present, or an optional signed `PawnIO` module if the user explicitly installs `PawnIO` (Microsoft-attestation-signed and compatible with `VulnerableDriverBlocklistEnable = 1`, unlike blocked `WinRing0`).
4. **Fallback Behavior:** If a Tier 2/3 channel disconnects, times out, or produces stale timestamps, `HybridSensorBackend` marks only those sensors `Unavailable` (with exponential backoff re-probe), keeps Tier 1 active without UI/tray stalls, and falls back to safe/BIOS-managed fan curves.

---

## Component Classification Matrix

### (A) Reuse Directly (Rust Ecosystem Crates & OS Interfaces)

| Component | Crate / OS Interface | Machine Evidence / Rationale |
| --- | --- | --- |
| NVIDIA GPU Telemetry | `nvml-wrapper` -> `C:\Windows\System32\nvml.dll` | Verified present (1,408,232 B) & readable in user mode (Driver `610.47`) |
| Host CPU/RAM/Process Telemetry | `sysinfo` + `windows` (PDH / PerfCounters) | Verified 12 logical threads, 15.88 GB RAM, normalized CPU sampling |
| Windows Power Plan Control | `windows` (`Win32::System::Power` / `powrprof.dll`) | Verified 5 schemes via `powercfg /list` (`Balanced` active) |
| Shared Memory Sensor Reader | `windows` (`OpenFileMappingW` / `MapViewOfFile` read-only) | Ready for `Global\HWiNFO_SENS_SM2` & `MAHMSharedMemory` (both apps installed) |
| WMI Metadata & Optional LHM | `wmi` / `windows` (`IWbemLocator`) | Reads `root\cimv2` / `root\WMI` and optional `root\LibreHardwareMonitor` |
| MSI Registry Curve Reader (read-only) | `winreg` / `windows` (`RegOpenKeyExW`) | Reads `Setting\FAN1`/`FAN4`, `User Scenario`, and `CW_Data` JSON |

### (B) Port via `rust-anything` (Pure-Logic & Config-Parser Reference Units)

> **Policy:** Only pure-logic / config-parser source code or reference scripts in supported languages (`JS`/`TS`, `Python`, `PowerShell`) are ported via `rust-anything`. Closed binaries and `.sys` drivers are **never** passed to `rust-anything`.
>
> **Environment Note:** `rust-anything 6.1.0` reports `node v24.22.1` and `python3 3.12.10` as **Verified** (supporting `analyze`, `bridge`, `record`, `diff`, `fuzz`, `shadow`, `enable`, `profile`, `gate`), and `pwsh 7.6.10` as **Tested** (supporting `analyze`, `bridge`, `record`, `diff`, `enable`, `gate`, without `shadow`/`profile`). `dotnet` is not installed on `<HOST>`.

Because no open-source external app source tree exists on `<HOST>`, Wave 1 uses concrete, genuinely useful pure-logic/config-parser reference units matching the **real config/curve formats discovered on `<HOST>`**:

| Reference Unit | Input Format Matched on `<HOST>` | Functions / Behavior Verified by `rust-anything` | Recommended Source Lang |
| --- | --- | --- | --- |
| `fan_curve_codec` | MSI Center `CW_Data` JSON + Base64 `SmartFAN_Info` (`Level_T`/`Level_D` 10-byte arrays) & `Setting\FAN1`/`FAN4` 4-point schema | `decode_smartfan_b64`, `parse_cw_data_json`, `validate_curve_points` (monotonicity, 0–100 bounds, min-duty floor) | JavaScript (`node v24`) or Python (`3.12`) for full `shadow`+`fuzz`+`gate` Verified loop *(or `pwsh 7.6` for `record`/`diff`/`gate`)* |
| `fan_curve_eval` | Piecewise-linear 4-point curve evaluation + hysteresis | `eval_curve_duty(temp_c, points, prev_duty, hysteresis_c)` with edge clamping & thermal safety floor | Same unit (shared crate) |
| `afterburner_cfg_parser` | MSI Afterburner INI (`VEN_10DE&DEV_2182...cfg`: `[Startup]`, `[Profile1]`) | `parse_afterburner_ini(text)` extracting `Format`, `PowerLimit`, `ThermalLimit`, `FanMode`, `FanSpeed` | Same unit or sibling unit |

### (C) Native Rust (Core Safety, Lifecycle, Scheduler, Tray UI)

| Component | Target Crate / Module | Rationale |
| --- | --- | --- |
| Shared Domain Contracts | `msi-contracts` | Rust enums/structs for sensors, fan curves, power plans, safety limits, and availability states |
| Safety Watchdog & Bounds | `FanSafetyGuard` | Enforces min/max duty clamps, slew-rate limiting, thermal panic override, and BIOS/auto restore on drop/exit |
| Power State Lifecycle | `WM_POWERBROADCAST` hidden message window | Handles `PBT_APMSUSPEND` / `PBT_APMRESUMESUSPEND` / `PBT_APMRESUMEAUTOMATIC` natively via Win32 message loop |
| Adaptive Polling Scheduler | `msi-scheduler` | Scales polling interval (e.g., fast under thermal delta or open UI, slow when idle/tray-only) to beat the 1.465% CPU baseline |
| Minimal Tray & Lazy GUI | `tray-icon` + `eframe`/`egui` | Tray-first lifecycle: GUI viewport renders lazily only when opened; zero background Electron/WebView2 memory (~358 MB WS / ~564 MB Commit saved) |

### (D) Skip (Do Not Port, Do Not Call, Do Not Ship)

| Item | Reason to Skip |
| --- | --- |
| MSI Center UWP (`DCv2.exe`), `MSI_Central_Service`, `MSI_Case_Service`, `CC_Engine_x64`, `MSI.CentralServer`, `MSI.TerminalServer`, `MSI.True Color`, `MSI_LAN_Manager_Tool` | Closed-source UWP/Electron/.NET services consuming **281.18 MB WS / 519.44 MB Commit**; replaced cleanly by native Rust |
| Closed third-party binaries (`HWMonitor.exe`, `HWiNFO64.exe`, `MSIAfterburner.exe`, `RTSS.exe`) | Proprietary executables; read only their public Shared Memory (Tier 2) if already running |
| Kernel drivers (`msisadrv.sys`, `NTIOLib_X64.sys`, `cpuz165`, `RTCore64.sys`, `WinRing0*.sys`) | Undocumented/proprietary or blocked by `VulnerableDriverBlocklistEnable = 1` |
| Direct Super I/O `0x2E`/`0x4E` port I/O | Unsafe in user mode and impossible without a kernel driver |
| USB HID Mystic Light RGB (`VID_1462` / `VID_0DB0`) | `0` matching USB/HID devices present on `<HOST>`; keep out of MVP scope |
