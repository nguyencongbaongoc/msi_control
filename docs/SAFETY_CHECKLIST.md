# Safety Checklist Before Enabling Fan Writes (`--enable-fan-write`)

> **Default Policy:** `msi_lite` ships in **Read-Only / Dry-Run** mode (`dry_run = true`, `verified_board = false`). Direct Super I/O `0x2E`/`0x4E` port I/O is never performed from user mode, and `SuperIoFanController::apply_pwm()` rejects writes with `ContractError::ReadOnlyMode`.

Complete **every** verification step below on the target **MSI B560M-A PRO (MS-7D20)** system before ever enabling hardware fan writes (`--enable-fan-write` + verified signed driver backend).

---

## 1. Pre-Flight Telemetry Cross-Check (Read-Only Mode)

Launch `msi_lite` in default read-only mode alongside **HWiNFO64** (with Shared Memory Support enabled) or **MSI Center** (do **not** kill MSI Center until parity is confirmed):

1. **CPU Package / Core Temperature Parity:**
   - Verify `msi_lite` `cpu_temp_c` matches HWiNFO64 `CPU Package` / MSI Center CPU temperature within `±1.5 °C` across idle (`~35–45 °C`) and sustained load (`~65–80 °C`).
2. **Motherboard / System Temperature Parity:**
   - Verify `msi_lite` `mobo_temp_c` matches HWiNFO64 `Motherboard` / `System` within `±1.5 °C`.
3. **Fan RPM Channel Mapping Parity:**
   - Compare every reported `FanReading` (`CPU_FAN1`, `SYS_FAN1`, etc.) against HWiNFO64 and MSI Center Cooling Wizard:
     - Confirm channel indices (`FAN1`, `FAN4`, etc.) map to the physical motherboard headers on B560M-A PRO.
     - Confirm RPM readings match within `±50 RPM` at idle and under load.
     - Confirm no zero-RPM false negatives on spinning fans.
4. **GPU Telemetry Parity (GTX 1660 Ti via NVML):**
   - Confirm GPU temperature, fan %, power (W), and clocks match `nvidia-smi` / HWiNFO64.

---

## 2. Windows Security & Driver Integrity Check

- [x] `VulnerableDriverBlocklistEnable = 1` remains **enabled** (never disable Windows Vulnerable Driver Blocklist, HVCI, or Defender).
- [x] `VBS = 2` (HVCI) remains **running**.
- [x] No blocked legacy driver (`WinRing0*.sys`, `RTCore64.sys`) is present or loaded.
- [x] Signed `PawnIO 2.2.0` (`Valid` Authenticode, `CN=namazso.eu`) + `LpcIO.bin` (`0.2.12`) verified for `MS-7D20` (`NCT6687D 0xD592`, `ch0 CPU_FAN1` only; `ch1..ch7` locked Read-Only).
- [x] `msi_lite` does not spawn child processes (`powershell`, `wmic`, `nvidia-smi`) during polling loops.

---

## 3. Failsafe & Lifecycle Verification (`tests/safety_tests.rs` & Live Wave 3C)

Verify all automated and live safety checks before unattended `--enable-fan-write`:

- [x] **Drop Restore:** Exiting `msi_lite` cleanly invokes `restore_bios_auto()` via `FanSafetyGuard::Drop` (verified in `safety_tests.rs` and live `--pwm-failsafe-probe`: `0xA00` `0x41 -> 0x40`).
- [x] **Console/OS Signal Restore:** `Ctrl+C`, console close, logoff, and OS shutdown invoke `restore_bios_auto()` via `SetConsoleCtrlHandler`.
- [x] **Panic Hook Restore:** Any unexpected panic invokes `restore_bios_auto()` idempotently before unwinding.
- [x] **Conflicting Writer Lock:** `--enable-fan-write` automatically refuses writes and drops to Read-Only whenever `MSI_Central_Service`, `CC_Engine_x64`, `FanControl`, or similar writers are detected.
- [x] **Sleep / Suspend Restore:** `WM_POWERBROADCAST` (`PBT_APMSUSPEND`) triggers `restore_bios_auto()` **before** the system enters Sleep (verified in `safety_tests.rs` + live `PawnIO::reconnect()`).
- [x] **Wake Grace Window:** On `PBT_APMRESUMEAUTOMATIC` / `PBT_APMRESUMESUSPEND`, `stale_ticks` resets and `WakeGrace` avoids false stale-sensor panic while sensors reconnect.
- [x] **Thermal Override:** `cpu_temp_c >= 88.0 °C` immediately forces `100%` duty regardless of `WakeGrace` or custom curve settings.
- [x] **Minimum Duty Floor:** No curve or manual override can command `< 25%` duty (`safety_floor_pct >= 25`).

---

## 4. Final User Pre-Merge Physical Check

1. Confirm BIOS fan curves in UEFI Setup are already configured to a safe baseline (so `restore_bios_auto()` immediately returns fans to safe cooling).
2. Ensure `MSI_Central_Service` / `CC_Engine_x64` are stopped before passing `--enable-fan-write` (never run two fan writers simultaneously on `NCT6687D`).
3. Perform 1 physical Windows Sleep -> Wake cycle while `msi_lite` is running in Tray to visually confirm `WakeGrace` (5 s) and smooth resume on your local machine.
4. Keep `--dry-run` (default) whenever MSI Center or another fan controller is running.
