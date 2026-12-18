# `msi_lite`

Siêu nhẹ, một file thực thi duy nhất (`~10 MB`) viết bằng Rust để thay thế **MSI Center** trên **MSI B560M-A PRO (`MS-7D20 rev 1.0`, `Nuvoton NCT6687D`)** + **Intel Core i5-11400F** + **NVIDIA GeForce GTX 1660 Ti**, giữ nguyên `VBS = 2` (HVCI) và `VulnerableDriverBlocklistEnable = 1`.

---

## Điểm nổi bật & An toàn
- **An toàn mặc định (`--dry-run = true`):** Mọi thao tác ghi PWM quạt đều bị khóa trừ khi truyền `--enable-fan-write`, khớp đồng thời SMBIOS `MS-7D20` + Chip ID `0xD592` (`NCT6687D`), kênh quạt đã xác minh (`ch0 CPU_FAN1`), và **không có writer tranh chấp** (`MSI_Central_Service`, `CC_Engine_x64`, `FanControl`, ...).
- **Bảo vệ 4 đường (`FanSafetyGuard`) + Sleep/Wake (`WM_POWERBROADCAST`):**
  - Tự trả quạt về `BIOS Auto` khi `Drop`, tín hiệu hệ thống (`SetConsoleCtrlHandler`: Ctrl+C / Close / Logoff / Shutdown), `panic` hook (`panic = "unwind"`), và `PBT_APMSUSPEND` trước khi máy ngủ.
  - Hard clamp **100%** khi CPU `>= 88.0°C` hoặc cảm biến stale `> 3` chu kỳ (tạm hoãn trong `wake_grace_secs` sau Resume); safety floor mặc định `>= 25%`.
- **Kiến trúc Tray 0-polling + UI tắt hẳn GPU loop khi ẩn:**
  - Tiến trình chính giữ **System Tray** (`GetMessageW` 0 polling). Khi mở bảng điều khiển, spawn chính `msi_lite.exe --ui-window` (`eframe`/`egui`, 4 màn hình tiếng Việt sắc nét, Dark/Light/System, adaptive frame pacing); bấm `X` hoặc `Thu gọn Tray` sẽ **thoát hẳn tiến trình UI**, giải phóng toàn bộ bộ nhớ OpenGL/render loop.
- **Đa tầng cảm biến (`CompositeSensorBackend`):**
  1. `PawnIO 2.2.0` (`LpcIO.bin`, chạy dưới quyền Admin, giữ nguyên HVCI/Blocklist) → đọc trực tiếp `NCT6687D` EC Space (`0x0A20`)
  2. Read-only Shared Memory (`Global\HWiNFO_SENS_SM2` / `MAHMSharedMemory`, tách riêng `GPU Fan1` khỏi kênh mainboard)
  3. Read-only WMI (`root\LibreHardwareMonitor` / `root\OpenHardwareMonitor` / `root\WMI`)
  4. `Hybrid` fallback (`nvml-wrapper` + `sysinfo` + `powrprof.dll`), không bao giờ crash khi thiếu quyền Admin hoặc chạy trên CI.

---

## Cấu trúc Workspace

```text
msi_lite/
├── Cargo.toml                  # Workspace + [profile.release] (lto="thin", strip=true, panic="unwind")
├── crates/
│   ├── msi-contracts/          # Shared traits & DTOs
│   ├── msi-hw/                 # PawnIO NCT6687D, HWiNFO SHM/WMI, WinPowerPlan, FanSafetyGuard, WM_POWERBROADCAST
│   ├── msi-gpu/                # nvml-wrapper (GTX 1660 Ti) + sysinfo tối giản
│   ├── msi-core/               # FanCurve (hysteresis + ramp-down), SafetyPolicy, TOML config + importer, TelemetryScheduler
│   └── msi-ui/                 # System Tray (tray-icon) + 4-tab eframe/egui dashboard + IPC + --ui-capture
├── src/                        # Single-binary entrypoint, CLI flags, Win32 single-instance mutex, local IPC server
├── tests/                      # safety_tests.rs + core_tests.rs
├── scripts/                    # recon.ps1 (read-only) + bench.ps1 (3-scenario live benchmark)
└── docs/                       # RECON.md, MIGRATION_MAP.md, RUST_ANYTHING_PARITY.md, BOARD_VERIFICATION.md, BENCHMARK.md, SAFETY_CHECKLIST.md
```

---

## Hướng dẫn chạy trên PowerShell 7 (`pwsh`)

> **Lưu ý về GUI subsystem (`windows_subsystem = "windows"`):** Khi chạy các lệnh CLI xuất ra terminal từ `pwsh`, hãy pipe qua `Out-String` hoặc `Out-Host` để PowerShell đợi tiến trình GUI thoát và nhận đầy đủ stdout + `$LASTEXITCODE`:

```powershell
# Kiểm tra CLI flags & trạng thái an toàn mặc định
.\target\release\msi_lite.exe --help | Out-Host

# Đọc 1 snapshot JSON tức thì (mặc định Read-Only)
(& .\target\release\msi_lite.exe --dump-sensors | Out-String) | ConvertFrom-Json

# Chạy nền System Tray (Read-Only) hoặc mở ngay bảng điều khiển
Start-Process .\target\release\msi_lite.exe
Start-Process .\target\release\msi_lite.exe -ArgumentList '--open-ui'

# Import fan curve cũ (MSI Center / Afterburner / JSON)
.\target\release\msi_lite.exe --import-config "C:\Program Files (x86)\MSI Afterburner\Profiles\Profile1.cfg" | Out-Host

# Mở khóa ghi PWM (chỉ hoạt động khi chạy Admin, đã dừng MSI Center, và đúng MS-7D20 + NCT6687D)
Start-Process .\target\release\msi_lite.exe -ArgumentList '--enable-fan-write','--open-ui'
```

Xem thêm:
- Kết quả xác minh bo mạch `MS-7D20 rev 1.0` & `PawnIO 2.2.0`: [`docs/BOARD_VERIFICATION.md`](docs/BOARD_VERIFICATION.md)
- Kết quả benchmark 3 kịch bản so với MSI Center: [`docs/BENCHMARK.md`](docs/BENCHMARK.md)
- Checklist an toàn trước khi bật ghi PWM: [`docs/SAFETY_CHECKLIST.md`](docs/SAFETY_CHECKLIST.md)
