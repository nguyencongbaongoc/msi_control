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

- [ ] `VulnerableDriverBlocklistEnable = 1` remains **enabled** (never disable Windows Vulnerable Driver Blocklist, HVCI, or Defender).
- [ ] No blocked legacy driver (`WinRing0*.sys`, `RTCore64.sys`) is present or loaded.
- [ ] If using a Tier 3 kernel sensor/PWM bridge in the future, only a **Microsoft-attestation-signed `PawnIO`** module explicitly validated for **MS-7D20** Super I/O registers is permitted.
- [ ] `msi_lite` does not spawn child processes (`powershell`, `wmic`, `nvidia-smi`) during polling loops.

---

## 3. Failsafe & Lifecycle Verification (`tests/safety_tests.rs`)

Verify all automated safety checks pass before testing on live hardware:

- [ ] **Drop Restore:** Exiting `msi_lite` cleanly invokes `restore_bios_auto()` via `FanSafetyGuard::Drop`.
- [ ] **Console/OS Signal Restore:** `Ctrl+C`, console close, logoff, and OS shutdown invoke `restore_bios_auto()` via `SetConsoleCtrlHandler`.
- [ ] **Panic Hook Restore:** Any unexpected panic invokes `restore_bios_auto()` idempotently before unwinding.
- [ ] **Sleep / Suspend Restore:** `WM_POWERBROADCAST` (`PBT_APMSUSPEND`) triggers `restore_bios_auto()` **before** the system enters Sleep.
- [ ] **Wake Grace Window:** On `PBT_APMRESUMEAUTOMATIC` / `PBT_APMRESUMESUSPEND`, `stale_ticks` resets and `WakeGrace` avoids false stale-sensor panic while sensors reconnect.
- [ ] **Thermal Override:** `cpu_temp_c >= 88.0 °C` immediately forces `100%` duty regardless of `WakeGrace` or custom curve settings.
- [ ] **Minimum Duty Floor:** No curve or manual override can command `< 25%` duty (`safety_floor_pct >= 25`).

---

## 4. Controlled Live Burn-In Procedure (Only After Steps 1–3 Pass)

1. Confirm BIOS fan curves in UEFI Setup are already configured to a safe baseline (so `restore_bios_auto()` immediately returns fans to safe cooling).
2. Close conflicting fan controllers (do not run two fan writers simultaneously on the same Super I/O chip).
3. Test `--enable-fan-write` with a single gentle step (`50% -> 60%`) while watching live HWiNFO64 RPMs respond monotonically.
4. Trigger a clean exit, a `Ctrl+C`, and a Sleep/Resume cycle; confirm in HWiNFO64 that fan control immediately reverts to BIOS automatic duty on every exit/suspend event.
5. Only after all 4 checks pass with zero anomalies should `msi_lite` be used for unattended fan control.
