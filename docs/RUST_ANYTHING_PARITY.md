# `rust-anything` Category (B) Porting & Parity Report

> **Scope & Safety:** `rust-anything 6.1.0` was executed **only** on Category (B) pure-logic and config-parser reference units identified in [`docs/MIGRATION_MAP.md`](MIGRATION_MAP.md). No closed-source MSI binaries or kernel `.sys` drivers were passed to `rust-anything`. Temporary bridge crates reside exclusively under the gitignored `rust-anything-work/` directory, and the verified pure-Rust implementations are integrated into [`crates/msi-hw/src/legacy_codec.rs`](../crates/msi-hw/src/legacy_codec.rs). Zero PII is present in inputs, recordings, or docs.

---

## 1. Environment & Tooling

- **Tool:** `rust-anything.exe` (`6.1.0`, `x86_64-pc-windows-msvc`)
- **Verified Runtimes (`rust-anything doctor`):**
  - `cargo 1.97.1`
  - `python3` (`Python 3.12.10`) — **Verified** (`PyO3` bridge, `record`, `build`, `diff`, `gate` with held-out fuzzing)
  - `node v24.22.1` (`ok`), `pwsh 7.6.10` (`ok`), `rustfmt` & `clippy` (`ok`)
- **Allocator Flag:** `--allocator rusty_alloc` (pure-Rust allocator avoiding C compiler requirement on `PATH`)

---

## 2. Category (B) Reference Units & Exact CLI Commands

Reference Python units modeling the real MSI B560M-A PRO / Afterburner configuration formats discovered in [`docs/RECON.md`](RECON.md) were placed in `rust-anything-work/msi_legacy_ref/`:
1. `fan_curve_eval.py`: `eval_curve_duty(temp_c, temps, duties, prev_duty, hysteresis_c, safety_floor_pct)` — piecewise-linear interpolation, endpoint clamping, two-way ramp-down hysteresis, `>= 88 °C` 100% thermal override, and `>= 25%` safety floor.
2. `fan_curve_codec.py`:
   - `decode_smartfan_b64(b64_text)` — strict Base64 decoder for `SmartFAN_Info` `Level_T`/`Level_D` 10-byte arrays (`[0, 20, 65, 70, 0, ...]` -> `ABRBRgAAAAAAAA==`, `[20, 20, 75, 100, 0, ...]` -> `FBRLZAAAAAAAAA==`, `[40, 55, 70, 85, 0, ...]` -> `KDdGVQAAAAAAAA==`, `[50, 70, 90, 100, 0, ...]` -> `MkZaZAAAAAAAAA==`).
   - `validate_curve_points(temps, duties, min_duty)` — trims trailing `(0, 0)` SmartFAN padding slots, enforces strictly increasing temperatures, `0..=100` bounds, and `>= 25%` floor.
   - `parse_cw_data_json(json_text)` — parses MSI Center `CW_Data` JSON (`Model`, `Profile`, `Content[]`, `CurMode`, `CurManualDuty`, `CurFan_TempID`, `SmartFAN_Info[]`).
3. `afterburner_cfg_parser.py`: `parse_afterburner_ini(text)` — parses MSI Afterburner `VEN_*.cfg` / `MSIAfterburner.cfg` INI sections (`[Startup]`, `[Profile1]`: `Format`, `PowerLimit`, `ThermalLimit`, `CoreClkBoost`, `MemClkBoost`, `FanMode`, `FanSpeed`).

### Commands Executed (`pwsh`)

```powershell
$ra = "D:\Downloads\rust-anything-v6.1.0-x86_64-pc-windows-msvc\rust-anything-v6.1.0-x86_64-pc-windows-msvc\rust-anything.exe"

# 1. Analyze Python reference units
& $ra analyze .\rust-anything-work\msi_legacy_ref

# 2. Bridge each unit with pure-Rust allocator
& $ra bridge .\rust-anything-work\msi_legacy_ref fan_curve_eval.py --allocator rusty_alloc -o .\rust-anything-work\rust\fan_curve_eval_rs
& $ra bridge .\rust-anything-work\msi_legacy_ref fan_curve_codec.py --allocator rusty_alloc -o .\rust-anything-work\rust\fan_curve_codec_rs
& $ra bridge .\rust-anything-work\msi_legacy_ref afterburner_cfg_parser.py --allocator rusty_alloc -o .\rust-anything-work\rust\afterburner_cfg_parser_rs

# 3. Record reference outputs (generated + sanitized MSI/Afterburner fixture inputs)
& $ra record .\rust-anything-work\rust\fan_curve_eval_rs --count 60 --inputs .\rust-anything-work\eval_inputs.jsonl
& $ra record .\rust-anything-work\rust\fan_curve_codec_rs --count 60 --inputs .\rust-anything-work\codec_inputs.jsonl
& $ra record .\rust-anything-work\rust\afterburner_cfg_parser_rs --count 60 --inputs .\rust-anything-work\ab_inputs.jsonl

# 4. Format, build PyO3 extension, diff against recordings, and run gate with held-out fuzzing
cargo fmt --manifest-path .\rust-anything-work\rust\fan_curve_eval_rs\Cargo.toml
cargo fmt --manifest-path .\rust-anything-work\rust\fan_curve_codec_rs\Cargo.toml
cargo fmt --manifest-path .\rust-anything-work\rust\afterburner_cfg_parser_rs\Cargo.toml

foreach ($c in @("fan_curve_eval_rs", "fan_curve_codec_rs", "afterburner_cfg_parser_rs")) {
  & $ra build ".\rust-anything-work\rust\$c"
  & $ra diff ".\rust-anything-work\rust\$c"
  & $ra gate ".\rust-anything-work\rust\$c" --held-out-cases 50
}
```

---

## 3. Verification Results & Post-Port Fixes

### Initial Issues Caught by `rust-anything gate`
1. **Arbitrary-precision float-to-int divergence (`fan_curve_codec_rs` held-out seed `130120034`):**
   - `gate`'s JSON perturbation fuzzer mutated `CurMode[1]` to `1.7976931348623157e+308`. Python `int(...)` returned a 309-digit integer while Rust `f64 as i64` saturated to `9223372036854775807`.
   - **Fix applied:** Enforced explicit `i64` range validation (`[-2^63, 2^63 - 1]`) in both `fan_curve_codec.py` (`_to_i64`) and the Rust port (`value_as_py_int` / `value_as_i64`), then re-recorded and re-ran `gate`.
2. **Rounding semantics (`eval_curve_duty`):**
   - Python `round()` uses round-half-to-even (banker's rounding), whereas Rust `f64::round()` rounds half away from zero. Implemented `round_half_to_even` in Rust to guarantee bit-exact duty parity across `.5` boundaries.
3. **Formatting & Clippy (`fmt` / `clippy::collapsible-if`):**
   - Ran `cargo fmt` and collapsed nested `if` blocks in `fan_curve_codec_rs/src/port.rs` and `afterburner_cfg_parser_rs/src/port.rs`.

### Final Passing `gate` Summary

| Bridged Crate | Recorded Cases (`diff`) | Held-Out Fresh + Perturbed (`gate`) | `fmt` / `clippy` / `cargo test` / `unsafe` | Verdict |
| --- | ---: | ---: | --- | --- |
| `fan_curve_eval_rs` | **105 / 105** exact match | **50 fresh + 50 perturbed** match (`seed 943829357`) | All pass (`0` unsafe, `0` warnings) | **Gate passed** |
| `fan_curve_codec_rs` | **255 / 255** exact match | **141 fresh + 150 perturbed** match (`seed 232713369`) | All pass (`0` unsafe, `0` warnings) | **Gate passed** |
| `afterburner_cfg_parser_rs` | **74 / 74** exact match | **20 fresh + 50 perturbed** match (`seed 677804323`) | All pass (`0` unsafe, `0` warnings) | **Gate passed** |

> **Note on `141 fresh + 150 perturbed` (`fan_curve_codec_rs`):** `fan_curve_codec_rs` exports 3 functions (`decode_smartfan_b64`, `validate_curve_points`, `parse_cw_data_json`), so `--held-out-cases 50` budgets ~50 held-out evaluations per exported function (`3 × 50 = 150` perturbed cases; `141` unique fresh generated cases after deduplication). Per `.rust-anything/last-gate.json` (`passed: true`), `failed: 0`, `ill_typed: 0`, and `255 / 255` recorded cases matched (`0` skipped or failed).

---

## 4. Integration into `crates/msi-hw`

The verified pure-Rust implementations (`#![forbid(unsafe_code)]` logic) were integrated into [`crates/msi-hw/src/legacy_codec.rs`](../crates/msi-hw/src/legacy_codec.rs) and re-exported from `msi_hw`:
- `decode_smartfan_b64(&str) -> Result<Vec<u8>, ContractError>`
- `validate_curve_points(&[f32], &[u8], u8) -> Result<Vec<FanCurvePoint>, ContractError>`
- `parse_cw_data_json(&str) -> Result<DecodedCwData, ContractError>`
- `cw_fan_to_curve_config(&DecodedCwFan, f32, u64, u8) -> Result<CurveConfig, ContractError>`
- `eval_curve_duty(f32, &[FanCurvePoint], Option<u8>, f32, u8) -> Result<u8, ContractError>`
- `parse_afterburner_ini(&str) -> Result<AfterburnerProfileData, ContractError>`
