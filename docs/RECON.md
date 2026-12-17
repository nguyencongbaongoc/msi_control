# Live System Reconnaissance (`msi_lite`)

> **Scope & Safety:** Collected via read-only PowerShell 7 script [`scripts/recon.ps1`](../scripts/recon.ps1) on `<HOST>`. No services were stopped, no registry/security policies were altered, and no Super I/O ports (`0x2E`/`0x4E`) were accessed. All PII (`<USER>`, `<HOST>`, `<SID>`, user profile paths) is redacted for public repository safety.

---

## 1. Toolchain & `rust-anything` Verification

| Component | Verified Value / Version | Notes |
| --- | --- | --- |
| PowerShell | `7.6.10` (`pwsh`) | Verified via `$PSVersionTable.PSVersion` |
| Rust compiler | `rustc 1.97.1` (`8bab26f4f 2026-07-14`) | Host `x86_64-pc-windows-msvc` |
| Cargo | `cargo 1.97.1` (`c980f4866 2026-06-30`) | `rustfmt` and `clippy` installed |
| Installed Rust target | `x86_64-pc-windows-msvc` | Confirmed via `rustup target list --installed` |
| Visual Studio / MSVC | Visual Studio Build Tools 2022 `17.14.37710.0` | `MSVC 14.44.35207` (`Hostx64\x64` `cl.exe` & `link.exe` present; not on default `PATH`, resolved via `vswhere`/Cargo) |
| Windows SDK | `10.0.26100.0` | Found under `Windows Kits\10\Include` |
| `rust-anything` CLI | `rust-anything 6.1.0` | Binary at `D:\Downloads\rust-anything-v6.1.0-x86_64-pc-windows-msvc\...\rust-anything.exe`; MCP server reports 38 tools |

### `rust-anything doctor` & Language Readiness on This Machine
- **Ready runtimes (`ok`):** `cargo 1.97.1`, `node v24.22.1` (TS/JS — **Verified** end-to-end), `python3 3.12.10` (Python — **Verified** end-to-end), `go 1.27.4`, `java 27.0.1.0.3`, `pwsh 7.6.10` (**Tested** on fixtures; `analyze`, `bridge`, `record`, `diff`, `enable`, `gate` supported; `shadow` and `profile` are refused for PowerShell).
- **Missing optional runtimes (`missing`):** `dotnet` (.NET SDK 8 — C# porting unavailable here without installing SDK), `cc` on default `PATH` (MSVC Build Tools are installed under VS 2022 BuildTools), `ruby`, `php`, `kotlinc`, `swiftc`, `wasm-bindgen`.

---

## 2. Hardware Inventory

| Subsystem | Verified Specification |
| --- | --- |
| **Motherboard** | `Micro-Star International Co., Ltd.` — `B560M-A PRO (MS-7D20)`, rev `1.0` |
| **BIOS** | `American Megatrends International, LLC.`, SMBIOS version `2.80` (`2023-06-27`) |
| **CPU** | `11th Gen Intel(R) Core(TM) i5-11400F @ 2.60GHz` — **6 physical cores / 12 logical processors**, 2592 MHz base |
| **Memory** | **15.88 GB** usable (16 GB DDR4 — 1x 16 GB module `BAPC16G3000D4T8` @ 2132 MHz per MSI registry metadata) |
| **Discrete GPU** | `NVIDIA GeForce GTX 1660 Ti` — 4 GB VRAM, Windows Display Driver `32.0.16.1047` (NVIDIA Driver `610.47`) |
| **Virtual Display Adapters** | `MuMuPlayer Virtual Display Adapter` (`22.3.52.447`), `Parsec Virtual Display Adapter` (`0.45.0.0`), `Virtual Display Driver` (`11.30.4.434`) |
| **`nvml.dll` Paths** | `C:\Windows\System32\nvml.dll` (1,408,232 bytes) & DriverStore `nvmdi.inf_amd64_01095d3b50bff033\nvml.dll` (3,717,352 bytes) |
| **Live `nvidia-smi` Probe** | User-mode readable without elevation (`59 °C`, `0 %` fan at idle, `33.97 W`) |

### PnP / ACPI / Super I/O Visibility (Read-Only)
- `Intel(R) LPC Controller (B560) - 4387` (`PCI\VEN_8086&DEV_4387&SUBSYS_7D201462&REV_11\3&11583659&0&F8`)
- `Intel(R) SMBus - 43A3` (`PCI\VEN_8086&DEV_43A3&SUBSYS_7D201462&REV_11\3&11583659&0&FC`)
- 5x `ACPI Fan` nodes (`ACPI\PNP0C0B\0` through `ACPI\PNP0C0B\4`)
- 5x ACPI WMI nodes (`ACPI\PNP0C14\MFBI`, `MXM2`, `SAMPLEDEV`, `TESTDEV`, `WMIC`)
- Super I/O chip model is **not** directly named in Win32 PnP device strings (the LPC/SIO interface is accessed internally by MSI's `msisadrv.sys` / `NTIOLib_X64.sys` and HWMonitor's `cpuz165` driver).

---

## 3. Running & Installed Applications Baseline

Measured over a **3-second read-only sample window** via `Win32_PerfRawData_PerfProc_Process`, with CPU % normalized across **12 logical processors** (`ΔPercentProcessorTime / ΔTimestamp_Sys100NS / 12 * 100`):

| Process | PID | Working Set (MB) | Private WS (MB) | Commit / Private Bytes (MB) | Normalized CPU (%) |
| --- | ---: | ---: | ---: | ---: | ---: |
| `CC_Engine_x64` | 18704 | 37.83 | 8.03 | 13.87 | 0.377% |
| `DCv2` (MSI Center UWP) | 14968 | 86.98 | 62.81 | 269.57 | 0.084% |
| `MSI_Case_Service` | 3748 | 20.82 | 2.73 | 11.11 | 0.000% |
| `MSI_Central_Service` | 3764 | 15.49 | 0.74 | 2.37 | 0.000% |
| `MSI_LAN_Manager_Tool` | 10244 | 20.43 | 12.37 | 85.77 | 0.000% |
| `MSI.CentralServer` | 8772 | 75.12 | 32.59 | 48.54 | 0.209% |
| `MSI.TerminalServer` | 16412 | 11.44 | 6.45 | 35.25 | 0.000% |
| `MSI.TerminalServer#1` | 21124 | 7.14 | 1.29 | 22.06 | 0.000% |
| `MSI.True Color` | 17772 | 5.93 | 0.85 | 30.90 | 0.000% |
| **MSI Center Subtotal (9 procs)** | — | **281.18** | **127.86** | **519.44** | **0.670%** |
| `HWMonitor` | 10452 | 76.83 | 39.36 | 44.26 | 0.795% |
| **Total Monitoring/Control Baseline (10 procs)** | — | **358.01** | **167.22** | **563.70** | **1.465%** |

### Windows Services (Running)
- `MSI_Case_Service` (`Auto`, PID `3748`): `"C:\Program Files (x86)\MSI\MSI Center\Case\MSI_Case_Service.exe"`
- `MSI_Center_Service` (`Auto`, PID `3764`): `"C:\Program Files (x86)\MSI\MSI Center\MSI_Central_Service.exe"`

### Installed Monitoring / Fan / MSI Software (Registry Uninstall Inventory)
- `MSI Center` UWP `2.0.77.0` + `MSI Center SDK` `3.2026.1118.01` *(running)*
- `CPUID HWMonitor 1.64` *(running)*
- `HWiNFO® 64` `8.48` *(installed, not currently running)*
- `MSI Afterburner` `4.6.6` *(installed, not currently running)*
- `RivaTuner Statistics Server` `7.3.7` *(installed, not currently running)*
- `CPUID CPU-Z 2.20` & `CPUID CPU-Z MSI 2.19` *(installed, not currently running)*
- Absent: `LibreHardwareMonitor`, `OpenHardwareMonitor`, `FanControl`, `ThrottleStop`, `AIDA64`.

---

## 4. Data Channels (WMI, Shared Memory, Local IPC, Config Formats)

### WMI Namespaces & Classes
- `root\LibreHardwareMonitor`: **absent**
- `root\OpenHardwareMonitor`: **absent**
- `root\WMI`: **present** — contains `ISR_MSI`, `MSAcpi_ThermalZoneTemperature`, `Msi_Ap_Service`, `MSI_BiosPassword`, `MSI_BiosSetting`, `MSI_BootOption`, `MSI_LoadDefault`, `WMI_MS_AIO_DataEvent`, `WMI_MS_AIO_DataQuery`, `WMI_MSIMBWMXX`. However, read-only `Get-CimInstance` on `MSAcpi_ThermalZoneTemperature`, `MSI_BiosSetting`, `WMI_MSIMBWMXX`, and `WMI_MS_AIO_DataQuery` returns **0 instances** in standard user mode.
- `root\cimv2`: **present** (`Win32_Fan` and `Win32_TemperatureProbe` return 0 instances on this desktop board).

### Shared Memory (`MemoryMappedFile::OpenExisting` Read-Only)
All 14 probed mappings currently return `FileNotFoundException` (`absent`) because HWiNFO64, MSI Afterburner, RTSS, and LibreHardwareMonitor are not running:
- `Global\HWiNFO_SENS_SM2`, `HWiNFO_SENS_SM2`
- `MAHMSharedMemory`, `Global\MAHMSharedMemory`
- `RTSSSharedMemoryV2`, `Global\RTSSSharedMemoryV2`
- `AIDA64_SensorValues`, `Global\AIDA64_SensorValues`
- `GPUZShMem`, `CoreTempMappingObject`
- `Global\LibreHardwareMonitor`, `Global\OpenHardwareMonitor`
- `Global\MSI_Center_SM`, `Global\CC_Engine_SM`

### Local TCP Listeners & Named Pipes (MSI Center IPC)
- **TCP Loopback:** `127.0.0.1:26822` (`MSI.TerminalServer`), `127.0.0.1:32683` & `127.0.0.1:33683` (`MSI.CentralServer`), `127.0.0.1:55699` (`MSI_LAN_Manager_Tool`).
- **Named Pipes:** `\\.\pipe\MSI_CC_Engine`, `\\.\pipe\MSI_DCV2_LM_Tool`, `\\.\pipe\PSHost.*.MSI_LAN_Manager_Tool`.

### Discovered Configuration & Fan-Curve Formats
1. **MSI Center Cooling Wizard JSON + Base64 (`HKLM:\SOFTWARE\WOW6432Node\MSI\MSI Center\Component\Engine\CW_Data`):**
   - Stores a JSON array per user (`<USER>`) containing `Model` (`"B560M-A PRO"`), `Profile`, and `Content[]` entries with `CurMode[]`, `CurManualDuty[]`, `CurFan_TempID[]`, `US_Mode`, and `SmartFAN_Info[]` where `Level_T` and `Level_D` are Base64-encoded 10-byte arrays of temperatures (°C) and fan duty percentages (`0–100%`) for up to 15 headers:
     - Example decoded `FAN1`: `Level_T = [0, 20, 65, 70, 0, ...]` °C, `Level_D = [20, 20, 75, 100, 0, ...]` %.
     - Example decoded `FAN4`: `Level_T = [40, 55, 70, 85, 0, ...]` °C, `Level_D = [50, 70, 90, 100, 0, ...]` %.
2. **MSI Center Fan Settings (`HKLM:\SOFTWARE\WOW6432Node\MSI\MSI Center\Setting\FAN1` & `FAN4`):**
   - Mirrors the active 4-point curve as DWORDs (`Mode`, `Duty`, `Level_1_T..Level_4_T`, `Level_1_D..Level_4_D`).
3. **MSI Center User Scenario (`HKLM:\SOFTWARE\WOW6432Node\MSI\MSI Center\Component\User Scenario\User Scenario`):**
   - `CoolingWizardMode=1`, `Mode=Balanced`, `EngineerMode=Balanced`, `RealMode=Balanced`, `CurrentFanMode=Balanced`.
4. **MSI Center XML / JSON / CFG Files:**
   - `C:\ProgramData\MSI\MSI Center\DCv2\user.config` & `<SID>\user.config` (XML `.NET` settings)
   - `C:\ProgramData\MSI\MSI Center\LAN Manager\Profile\profile_json.cfg` (JSON)
   - `C:\Program Files (x86)\MSI\MSI Center\Data\CCE_List.xml`, `DuetDefaultProfile.xml`, `Lib\CCD_MB.xml` (XML)
5. **MSI Afterburner INI Profiles (`C:\Program Files (x86)\MSI Afterburner\Profiles\`):**
   - `MSIAfterburner.cfg` (7,962 B), `Profiles\MSIAfterburner.cfg` (6,308 B), `Profile1.cfg` (31 B), `VEN_10DE&DEV_2182&SUBSYS_37501462&REV_A1&BUS_1&DEV_0&FN_0.cfg` (6,854 B) — standard INI with `[Startup]`, `[PreSuspendedMode]`, `[Profile1]` (`Format=2`, `PowerLimit`, `ThermalLimit`, `CoreClkBoost`, `VFCurve`, `MemClkBoost`, `FanMode`, `FanSpeed`).
6. **HWiNFO64 INI:** `C:\Program Files\HWiNFO64\HWiNFO64.INI` (21 B).

---

## 5. Drivers & Windows Security Policy

| Driver / Component | Status | Notes |
| --- | --- | --- |
| `PawnIO` (`C:\Program Files\PawnIO`) | **Absent** | Not installed (modern signed driver compatible with Vulnerable Driver Blocklist) |
| `WinRing0` / `WinRing0_1_2_0` | **Absent** | Blocked by Windows Vulnerable Driver Blocklist |
| `LibreHardwareMonitor` / `OpenHardwareMonitor` / `RTCore64` | **Absent** | Not installed / not running |
| `msisadrv` | **Running** (`Boot`) | `C:\WINDOWS\system32\drivers\msisadrv.sys` (MSI proprietary) |
| `NTIOLib_CC_COMM` | **Running** (`Manual`) | `\??\C:\Program Files (x86)\MSI\MSI Center\Lib\SYS\NTIOLib_X64.sys` (MSI proprietary) |
| `cpuz165` | **Running** (`Manual`) | CPUID HWMonitor kernel driver |

- **`VulnerableDriverBlocklistEnable`:** `1` (**Enabled** under `HKLM:\SYSTEM\CurrentControlSet\Control\CI\Config`)
- **Virtualization-Based Security (VBS):** `2` (**Running** via `Win32_DeviceGuard`)
- **Code Integrity Policy Enforcement:** `2` (**Enforced**)
- **HVCI Scenario Registry Key:** Absent (`SecurityServicesRunning = 0`)

---

## 6. Windows Power Plans (`powercfg /list`)

| GUID | Name | Active |
| --- | --- | :---: |
| `381b4222-f694-41f0-9685-ff5bb260df2e` | Balanced | **Yes (`*`)** |
| `4de83311-2f27-49b7-8c97-782ab4f48af2` | Ultimate Performance | No |
| `7ef0ec7d-8cb3-42c2-a8da-118edbc57306` | Ultimate Performance | No |
| `8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c` | High performance | No |
| `a1841308-3541-4fab-bc81-f71556f20b4a` | Power saver | No |

---

## 7. USB / HID Devices (`VID_1462` / `VID_0DB0`)

- **None found** (`0` PnP/USB/HID devices matching MSI `VID_1462` or `VID_0DB0` on this machine). RGB/Mystic Light USB HID control is not present on this hardware configuration and can be deferred behind an optional feature/module.
