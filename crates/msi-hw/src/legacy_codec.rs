//! Legacy MSI Center / MSI Afterburner fan curve & profile codecs.
//!
//! Ported from Category (B) pure-logic / config-parser reference units and verified
//! for input/output parity via `rust-anything` (see `docs/RUST_ANYTHING_PARITY.md`).

use msi_contracts::{ContractError, CurveConfig, FanCurvePoint};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Decoded single fan header entry from MSI Center `CW_Data` JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecodedCwFan {
    pub channel_index: usize,
    pub mode: i64,
    pub manual_duty: i64,
    pub temp_id: i64,
    pub temps: Vec<u8>,
    pub duties: Vec<u8>,
}

/// Decoded MSI Center `CW_Data` JSON payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecodedCwData {
    pub model: String,
    pub profile: String,
    pub fans: Vec<DecodedCwFan>,
}

/// Extracted settings from an MSI Afterburner `.cfg` INI profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AfterburnerProfileData {
    pub has_startup: bool,
    pub has_profile1: bool,
    pub format: Option<i64>,
    pub power_limit: Option<i64>,
    pub thermal_limit: Option<i64>,
    pub core_clk_boost: Option<i64>,
    pub mem_clk_boost: Option<i64>,
    pub fan_mode: Option<i64>,
    pub fan_speed: Option<i64>,
    pub section_names: Vec<String>,
}

fn decode_b64_strict(input: &str) -> Result<Vec<u8>, ContractError> {
    if !input.is_ascii() {
        return Err(ContractError::InvalidConfig(
            "invalid base64: non-ASCII characters".to_string(),
        ));
    }
    let bytes = input.as_bytes();
    if bytes.is_empty() {
        return Err(ContractError::InvalidConfig(
            "empty base64 string".to_string(),
        ));
    }
    if !bytes.len().is_multiple_of(4) {
        return Err(ContractError::InvalidConfig(
            "invalid base64: incorrect padding".to_string(),
        ));
    }

    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    let mut padding_seen = false;

    for chunk in bytes.as_chunks::<4>().0 {
        if padding_seen {
            return Err(ContractError::InvalidConfig(
                "invalid base64: data after padding".to_string(),
            ));
        }
        let mut vals = [0u8; 4];
        let mut pad = 0usize;
        for (i, &b) in chunk.iter().enumerate() {
            if b == b'=' {
                if i < 2 {
                    return Err(ContractError::InvalidConfig(
                        "invalid base64: unexpected padding".to_string(),
                    ));
                }
                pad += 1;
                vals[i] = 0;
            } else {
                if pad > 0 {
                    return Err(ContractError::InvalidConfig(
                        "invalid base64: non-padding after padding".to_string(),
                    ));
                }
                vals[i] = match b {
                    b'A'..=b'Z' => b - b'A',
                    b'a'..=b'z' => b - b'a' + 26,
                    b'0'..=b'9' => b - b'0' + 52,
                    b'+' => 62,
                    b'/' => 63,
                    _ => {
                        return Err(ContractError::InvalidConfig(
                            "invalid base64: disallowed character".to_string(),
                        ))
                    }
                };
            }
        }
        if pad > 0 {
            padding_seen = true;
        }
        let b0 = (vals[0] << 2) | (vals[1] >> 4);
        let b1 = (vals[1] << 4) | (vals[2] >> 2);
        let b2 = (vals[2] << 6) | vals[3];
        out.push(b0);
        if pad < 2 {
            out.push(b1);
        }
        if pad == 0 {
            out.push(b2);
        }
    }

    Ok(out)
}

/// Decodes a Base64-encoded MSI SmartFAN_Info byte array (`Level_T` or `Level_D`).
pub fn decode_smartfan_b64(b64_text: &str) -> Result<Vec<u8>, ContractError> {
    let stripped = b64_text.trim();
    let raw = decode_b64_strict(stripped)?;
    if raw.is_empty() {
        return Err(ContractError::InvalidConfig(
            "decoded SmartFAN array is empty".to_string(),
        ));
    }
    Ok(raw)
}

/// Validates and normalizes `(temp_c, duty_pct)` slices, trimming trailing `(0, 0)`
/// SmartFAN padding slots and enforcing a minimum safety duty floor of at least 25%.
pub fn validate_curve_points(
    temps: &[f32],
    duties: &[u8],
    min_duty: u8,
) -> Result<Vec<FanCurvePoint>, ContractError> {
    if temps.is_empty() || temps.len() != duties.len() {
        return Err(ContractError::InvalidConfig(
            "temps and duties must be non-empty and equal length".to_string(),
        ));
    }
    if min_duty > 100 {
        return Err(ContractError::InvalidConfig(
            "min_duty must be in 0..=100".to_string(),
        ));
    }

    let floor = min_duty.max(25);
    let mut last_nonzero = temps.len() - 1;
    while last_nonzero > 0 && temps[last_nonzero] == 0.0 && duties[last_nonzero] == 0 {
        last_nonzero -= 1;
    }

    let mut points = Vec::with_capacity(last_nonzero + 1);
    let mut prev_temp: Option<f32> = None;

    for i in 0..=last_nonzero {
        let t = temps[i];
        let d = duties[i];
        if d > 100 {
            return Err(ContractError::InvalidConfig(format!(
                "duty out of 0..=100 bounds at index {i}: {d}"
            )));
        }
        if !t.is_finite() || !(0.0..=120.0).contains(&t) {
            return Err(ContractError::InvalidConfig(format!(
                "temp out of 0..=120 bounds at index {i}: {t}"
            )));
        }
        if let Some(prev) = prev_temp {
            if t <= prev {
                return Err(ContractError::InvalidConfig(format!(
                    "temperatures must be strictly increasing at index {i}: {t} <= {prev}"
                )));
            }
        }
        prev_temp = Some(t);
        points.push(FanCurvePoint {
            temp_c: t,
            duty_pct: d.max(floor),
        });
    }

    if points.is_empty() {
        return Err(ContractError::InvalidConfig(
            "no valid curve points after trimming".to_string(),
        ));
    }
    Ok(points)
}

fn value_to_str(v: &Value) -> String {
    match v {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn value_as_i64(v: &Value) -> Result<i64, ContractError> {
    match v {
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(i)
            } else if let Some(f) = n.as_f64() {
                if !f.is_finite()
                    || !(-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0).contains(&f)
                {
                    return Err(ContractError::InvalidConfig(format!(
                        "float out of i64 range: {f}"
                    )));
                }
                Ok(f as i64)
            } else {
                Err(ContractError::InvalidConfig(
                    "integer out of i64 range".to_string(),
                ))
            }
        }
        Value::Bool(b) => Ok(i64::from(*b)),
        Value::String(s) => s
            .trim()
            .parse::<i64>()
            .map_err(|e| ContractError::InvalidConfig(format!("invalid int string: {e}"))),
        _ => Err(ContractError::InvalidConfig(
            "value is not convertible to int".to_string(),
        )),
    }
}

/// Parses MSI Center `CW_Data` JSON (array or object) and decodes each `SmartFAN_Info` entry.
pub fn parse_cw_data_json(json_text: &str) -> Result<DecodedCwData, ContractError> {
    let parsed: Value = serde_json::from_str(json_text)
        .map_err(|e| ContractError::InvalidConfig(format!("invalid CW_Data JSON: {e}")))?;

    let entry = match &parsed {
        Value::Array(arr) => {
            let first = arr.first().ok_or_else(|| {
                ContractError::InvalidConfig("empty CW_Data array".to_string())
            })?;
            first.as_object().ok_or_else(|| {
                ContractError::InvalidConfig("CW_Data entry must be an object".to_string())
            })?
        }
        Value::Object(obj) => obj,
        _ => {
            return Err(ContractError::InvalidConfig(
                "CW_Data JSON root must be an array or object".to_string(),
            ))
        }
    };

    let model = entry.get("Model").map(value_to_str).unwrap_or_default();
    let profile = entry.get("Profile").map(value_to_str).unwrap_or_default();

    let contents = entry
        .get("Content")
        .and_then(|v| v.as_array())
        .filter(|arr| !arr.is_empty())
        .ok_or_else(|| {
            ContractError::InvalidConfig("CW_Data entry missing non-empty Content list".to_string())
        })?;

    let first_content = contents[0].as_object().ok_or_else(|| {
        ContractError::InvalidConfig("CW_Data Content[0] must be an object".to_string())
    })?;

    let cur_modes = first_content.get("CurMode").and_then(|v| v.as_array());
    let cur_duties = first_content.get("CurManualDuty").and_then(|v| v.as_array());
    let cur_temp_ids = first_content.get("CurFan_TempID").and_then(|v| v.as_array());

    let smart_fans = match first_content.get("SmartFAN_Info") {
        None => &[][..],
        Some(v) => v
            .as_array()
            .ok_or_else(|| ContractError::InvalidConfig("SmartFAN_Info must be a list".to_string()))?
            .as_slice(),
    };

    let mut fans = Vec::new();
    for (idx, sf) in smart_fans.iter().enumerate() {
        let Some(sf_obj) = sf.as_object() else {
            continue;
        };
        let level_t_b64 = match sf_obj.get("Level_T") {
            None => "",
            Some(Value::String(s)) => s.as_str(),
            Some(_) => {
                return Err(ContractError::InvalidConfig(format!(
                    "SmartFAN_Info[{idx}] missing string Level_T"
                )))
            }
        };
        let level_d_b64 = match sf_obj.get("Level_D") {
            None => "",
            Some(Value::String(s)) => s.as_str(),
            Some(_) => {
                return Err(ContractError::InvalidConfig(format!(
                    "SmartFAN_Info[{idx}] missing string Level_D"
                )))
            }
        };

        let temps = decode_smartfan_b64(level_t_b64)?;
        let duties = decode_smartfan_b64(level_d_b64)?;

        let mode = match cur_modes.and_then(|arr| arr.get(idx)) {
            Some(v) => value_as_i64(v)?,
            None => 0,
        };
        let manual_duty = match cur_duties.and_then(|arr| arr.get(idx)) {
            Some(v) => value_as_i64(v)?,
            None => 0,
        };
        let temp_id = match cur_temp_ids.and_then(|arr| arr.get(idx)) {
            Some(v) => value_as_i64(v)?,
            None => 0,
        };

        fans.push(DecodedCwFan {
            channel_index: idx,
            mode,
            manual_duty,
            temp_id,
            temps,
            duties,
        });
    }

    Ok(DecodedCwData {
        model,
        profile,
        fans,
    })
}

/// Converts a decoded `DecodedCwFan` entry into a validated `CurveConfig`.
pub fn cw_fan_to_curve_config(
    fan: &DecodedCwFan,
    hysteresis_c: f32,
    ramp_down_delay_secs: u64,
    safety_floor_pct: u8,
) -> Result<CurveConfig, ContractError> {
    let temps_f32: Vec<f32> = fan.temps.iter().map(|&t| f32::from(t)).collect();
    let points = validate_curve_points(&temps_f32, &fan.duties, safety_floor_pct)?;
    Ok(CurveConfig {
        points,
        hysteresis_c,
        ramp_down_delay_secs,
        safety_floor_pct: safety_floor_pct.clamp(25, 100),
    })
}

fn round_half_to_even(x: f64) -> i64 {
    let f = x.floor();
    let frac = x - f;
    if frac < 0.5 {
        f as i64
    } else if frac > 0.5 {
        (f + 1.0) as i64
    } else {
        let fi = f as i64;
        if fi.rem_euclid(2) == 0 {
            fi
        } else {
            fi + 1
        }
    }
}

fn interp_duty(temp_c: f64, points: &[FanCurvePoint]) -> f64 {
    if temp_c <= f64::from(points[0].temp_c) {
        return f64::from(points[0].duty_pct);
    }
    let last = points.len() - 1;
    if temp_c >= f64::from(points[last].temp_c) {
        return f64::from(points[last].duty_pct);
    }
    for pair in points.windows(2) {
        let t0 = f64::from(pair[0].temp_c);
        let t1 = f64::from(pair[1].temp_c);
        if t0 <= temp_c && temp_c <= t1 {
            let span = t1 - t0;
            if span <= 0.0 {
                return f64::from(pair[1].duty_pct);
            }
            let ratio = (temp_c - t0) / span;
            let d0 = f64::from(pair[0].duty_pct);
            let d1 = f64::from(pair[1].duty_pct);
            return d0 + ratio * (d1 - d0);
        }
    }
    f64::from(points[last].duty_pct)
}

/// Evaluates a piecewise-linear fan curve with hysteresis and a minimum 25% safety floor.
///
/// Mirrors the `rust-anything` verified `eval_curve_duty` reference unit.
pub fn eval_curve_duty(
    temp_c: f32,
    points: &[FanCurvePoint],
    prev_duty: Option<u8>,
    hysteresis_c: f32,
    safety_floor_pct: u8,
) -> Result<u8, ContractError> {
    if !temp_c.is_finite() || !hysteresis_c.is_finite() {
        return Err(ContractError::InvalidConfig(
            "temp_c and hysteresis_c must be finite".to_string(),
        ));
    }
    if hysteresis_c < 0.0 {
        return Err(ContractError::InvalidConfig(
            "hysteresis_c must be non-negative".to_string(),
        ));
    }
    if points.is_empty() {
        return Err(ContractError::InvalidConfig(
            "curve points must be non-empty".to_string(),
        ));
    }

    for (i, pt) in points.iter().enumerate() {
        if !pt.temp_c.is_finite() {
            return Err(ContractError::InvalidConfig(format!(
                "non-finite temp at index {i}"
            )));
        }
        if i > 0 && pt.temp_c <= points[i - 1].temp_c {
            return Err(ContractError::InvalidConfig(
                "temps must be strictly increasing".to_string(),
            ));
        }
        if pt.duty_pct > 100 {
            return Err(ContractError::InvalidConfig(
                "duties must be within 0..=100".to_string(),
            ));
        }
    }

    let floor = i64::from(safety_floor_pct.clamp(25, 100));
    if temp_c >= 88.0 {
        return Ok(100);
    }

    let t = f64::from(temp_c);
    let h = f64::from(hysteresis_c);
    let raw = round_half_to_even(interp_duty(t, points)).clamp(floor, 100);

    if let Some(prev) = prev_duty {
        let prev_i = i64::from(prev);
        if prev_i <= 100 && raw < prev_i && h > 0.0 {
            let guarded = round_half_to_even(interp_duty(t + h, points)).clamp(floor, 100);
            if guarded >= prev_i {
                return Ok(prev_i.clamp(floor, 100) as u8);
            }
        }
    }

    Ok(raw as u8)
}

/// Parses an MSI Afterburner INI configuration/profile file (`[Startup]`, `[Profile1]`).
pub fn parse_afterburner_ini(text: &str) -> Result<AfterburnerProfileData, ContractError> {
    if text.trim().is_empty() {
        return Err(ContractError::InvalidConfig(
            "empty Afterburner INI text".to_string(),
        ));
    }

    let mut sections: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let mut current_section = String::new();

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') && line.len() >= 2 {
            let sec = line[1..line.len() - 1].trim().to_string();
            current_section = sec.clone();
            if !sec.is_empty() {
                sections.entry(sec).or_default();
            }
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            if !current_section.is_empty() {
                if let Some(map) = sections.get_mut(&current_section) {
                    map.insert(k.trim().to_string(), v.trim().to_string());
                }
            }
        }
    }

    if sections.is_empty() {
        return Err(ContractError::InvalidConfig(
            "no INI sections found".to_string(),
        ));
    }

    let profile1 = sections.get("Profile1");
    let startup = sections.get("Startup");

    let get_opt_int = |key: &str| -> Option<i64> {
        let raw = profile1
            .and_then(|m| m.get(key))
            .or_else(|| startup.and_then(|m| m.get(key)))?;
        if raw.is_empty() {
            return None;
        }
        raw.parse::<i64>().ok()
    };

    Ok(AfterburnerProfileData {
        has_startup: sections.contains_key("Startup"),
        has_profile1: sections.contains_key("Profile1"),
        format: get_opt_int("Format"),
        power_limit: get_opt_int("PowerLimit"),
        thermal_limit: get_opt_int("ThermalLimit"),
        core_clk_boost: get_opt_int("CoreClkBoost"),
        mem_clk_boost: get_opt_int("MemClkBoost"),
        fan_mode: get_opt_int("FanMode"),
        fan_speed: get_opt_int("FanSpeed"),
        section_names: sections.keys().cloned().collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_reconned_smartfan_arrays() {
        // [0, 20, 65, 70, 0, 0, 0, 0, 0, 0] & [20, 20, 75, 100, 0, 0, 0, 0, 0, 0]
        let t1 = decode_smartfan_b64("ABRBRgAAAAAAAA==").unwrap();
        let d1 = decode_smartfan_b64("FBRLZAAAAAAAAA==").unwrap();
        assert_eq!(t1, vec![0, 20, 65, 70, 0, 0, 0, 0, 0, 0]);
        assert_eq!(d1, vec![20, 20, 75, 100, 0, 0, 0, 0, 0, 0]);

        let t1_f: Vec<f32> = t1.iter().map(|&v| f32::from(v)).collect();
        let pts = validate_curve_points(&t1_f, &d1, 25).unwrap();
        assert_eq!(pts.len(), 4);
        assert_eq!(pts[0].duty_pct, 25); // clamped to floor 25
        assert_eq!(pts[3].temp_c, 70.0);
        assert_eq!(pts[3].duty_pct, 100);
    }

    #[test]
    fn parses_cw_data_and_evaluates_hysteresis() {
        let json = r#"[{
            "Model": "B560M-A PRO",
            "Profile": "Balanced",
            "Content": [{
                "CurMode": [2, 2],
                "CurManualDuty": [50, 50],
                "CurFan_TempID": [1, 1],
                "SmartFAN_Info": [
                    {"Level_T": "ABRBRgAAAAAAAA==", "Level_D": "FBRLZAAAAAAAAA=="},
                    {"Level_T": "KDdGVQAAAAAAAA==", "Level_D": "MkZaZAAAAAAAAA=="}
                ]
            }]
        }]"#;
        let cw = parse_cw_data_json(json).unwrap();
        assert_eq!(cw.model, "B560M-A PRO");
        assert_eq!(cw.fans.len(), 2);
        let cfg = cw_fan_to_curve_config(&cw.fans[1], 3.0, 6, 25).unwrap();
        assert_eq!(cfg.points.len(), 4);
        assert_eq!(cfg.points[0].temp_c, 40.0);
        assert_eq!(cfg.points[0].duty_pct, 50);

        // Ramp down held by hysteresis
        let d = eval_curve_duty(60.0, &cfg.points, Some(77), 3.0, 25).unwrap();
        assert_eq!(d, 77);
        // Thermal override >= 88C
        assert_eq!(eval_curve_duty(88.0, &cfg.points, Some(50), 3.0, 25).unwrap(), 100);
    }

    #[test]
    fn parses_afterburner_ini_profile() {
        let ini = "[Startup]\nFormat=2\nPowerLimit=100\n[Profile1]\nFormat=2\nPowerLimit=105\nThermalLimit=85\nFanMode=1\nFanSpeed=65\n";
        let parsed = parse_afterburner_ini(ini).unwrap();
        assert!(parsed.has_startup);
        assert!(parsed.has_profile1);
        assert_eq!(parsed.format, Some(2));
        assert_eq!(parsed.power_limit, Some(105));
        assert_eq!(parsed.fan_mode, Some(1));
        assert_eq!(parsed.fan_speed, Some(65));
    }
}
