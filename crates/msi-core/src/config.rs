use crate::curve::FanCurve;
use crate::safety::MIN_SAFETY_FLOOR_PCT;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use msi_contracts::{ContractError, CurveConfig, FanCurvePoint, FanProfile, PollingConfig, UiSettings};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

/// Persistent user configuration serialized as TOML.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub active_profile: FanProfile,
    pub curve: CurveConfig,
    pub polling: PollingConfig,
    pub ui: UiSettings,
    pub active_power_plan_guid: Option<String>,
    pub fan_channel: u8,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            active_profile: FanProfile::Balanced,
            curve: preset_curve(FanProfile::Balanced),
            polling: PollingConfig::default(),
            ui: UiSettings::default(),
            active_power_plan_guid: None,
            fan_channel: 0,
        }
    }
}

/// Returns the built-in [`CurveConfig`] preset for a given [`FanProfile`].
pub fn preset_curve(profile: FanProfile) -> CurveConfig {
    match profile {
        FanProfile::Silent => CurveConfig {
            points: vec![
                FanCurvePoint { temp_c: 35.0, duty_pct: 25 },
                FanCurvePoint { temp_c: 55.0, duty_pct: 35 },
                FanCurvePoint { temp_c: 70.0, duty_pct: 55 },
                FanCurvePoint { temp_c: 82.0, duty_pct: 85 },
            ],
            hysteresis_c: 4.0,
            ramp_down_delay_secs: 8,
            safety_floor_pct: 25,
        },
        FanProfile::Balanced | FanProfile::BiosAuto | FanProfile::Custom => CurveConfig::default(),
        FanProfile::Gaming => CurveConfig {
            points: vec![
                FanCurvePoint { temp_c: 35.0, duty_pct: 40 },
                FanCurvePoint { temp_c: 50.0, duty_pct: 60 },
                FanCurvePoint { temp_c: 65.0, duty_pct: 85 },
                FanCurvePoint { temp_c: 78.0, duty_pct: 100 },
            ],
            hysteresis_c: 2.0,
            ramp_down_delay_secs: 10,
            safety_floor_pct: 30,
        },
    }
}

/// Returns the default configuration directory (`%APPDATA%\msi_lite` on Windows).
pub fn default_app_dir() -> PathBuf {
    if let Some(appdata) = std::env::var_os("APPDATA") {
        if !appdata.is_empty() {
            return PathBuf::from(appdata).join("msi_lite");
        }
    }
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join("msi_lite");
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        if !home.is_empty() {
            return PathBuf::from(home).join(".config").join("msi_lite");
        }
    }
    std::env::temp_dir().join("msi_lite")
}

/// Returns the default configuration file path (`%APPDATA%\msi_lite\config.toml`).
pub fn default_config_path() -> PathBuf {
    default_app_dir().join("config.toml")
}

impl AppConfig {
    /// Loads [`AppConfig`] from `path` and validates its curve.
    pub fn load_from_path(path: &Path) -> Result<Self, ContractError> {
        let raw = fs::read_to_string(path)?;
        let mut config: Self = toml::from_str(&raw)
            .map_err(|e| ContractError::InvalidConfig(format!("failed to parse TOML config: {e}")))?;
        config.curve.safety_floor_pct = config
            .curve
            .safety_floor_pct
            .clamp(MIN_SAFETY_FLOOR_PCT, 100);
        FanCurve::validate(&config.curve)?;
        Ok(config)
    }

    /// Loads [`AppConfig`] from `path`, returning [`AppConfig::default()`] if the file does not exist.
    pub fn load_or_default(path: &Path) -> Result<Self, ContractError> {
        match Self::load_from_path(path) {
            Ok(cfg) => Ok(cfg),
            Err(ContractError::Io(err)) if err.kind() == ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(err),
        }
    }

    /// Atomically saves [`AppConfig`] to `path` via a sibling `.tmp` file + rename.
    pub fn save_to_path(&self, path: &Path) -> Result<(), ContractError> {
        FanCurve::validate(&self.curve)?;
        let encoded = toml::to_string_pretty(self)
            .map_err(|e| ContractError::InvalidConfig(format!("failed to serialize TOML config: {e}")))?;

        let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
        if let Some(dir) = parent {
            fs::create_dir_all(dir)?;
        }

        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("config.toml");
        let tmp_path = match parent {
            Some(dir) => dir.join(format!("{file_name}.tmp")),
            None => PathBuf::from(format!("{file_name}.tmp")),
        };

        let write_result = (|| -> Result<(), std::io::Error> {
            let mut file = fs::File::create(&tmp_path)?;
            file.write_all(encoded.as_bytes())?;
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp_path, path)?;
            Ok(())
        })();

        if let Err(err) = write_result {
            let _ = fs::remove_file(&tmp_path);
            return Err(ContractError::Io(err));
        }

        Ok(())
    }
}

/// Imports a legacy fan curve configuration from disk and returns a validated,
/// safely clamped [`CurveConfig`].
///
/// Supported formats:
/// - MSI Center `CW_Data` JSON (Base64 `SmartFAN_Info` `Level_T` / `Level_D` arrays)
/// - MSI Afterburner `.cfg` / `VEN_*.cfg` INI (`[Profile1]` `FanMode`, `FanSpeed`, etc.)
/// - Generic JSON or TOML curve files (including `AppConfig`, `CurveConfig`, or FanControl-style point lists)
pub fn import_legacy_config(path: &Path) -> Result<CurveConfig, ContractError> {
    let raw = fs::read_to_string(path)?;
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    import_legacy_config_from_str(&raw, ext.as_deref())
}

/// Parses a legacy configuration payload from a string with an optional extension hint.
pub fn import_legacy_config_from_str(
    raw: &str,
    ext_hint: Option<&str>,
) -> Result<CurveConfig, ContractError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ContractError::InvalidConfig(
            "legacy config file is empty".to_string(),
        ));
    }

    let mut curve = match ext_hint {
        Some("json") => import_json_payload(trimmed)?,
        Some("toml") => import_toml_payload(trimmed)?,
        Some("cfg") | Some("ini") => import_afterburner_ini(trimmed)?,
        _ => {
            if trimmed.starts_with('{') || trimmed.starts_with('[') && !is_ini_section_header(trimmed) {
                import_json_payload(trimmed)?
            } else if trimmed.starts_with('[') {
                import_afterburner_ini(trimmed)?
            } else {
                import_toml_payload(trimmed).or_else(|_| import_afterburner_ini(trimmed))?
            }
        }
    };

    finalize_imported_curve(&mut curve)?;
    Ok(curve)
}

fn is_ini_section_header(text: &str) -> bool {
    let first_line = text.lines().next().unwrap_or("").trim();
    first_line.starts_with('[')
        && first_line.ends_with(']')
        && !first_line.contains('{')
        && !first_line.contains(',')
}

fn finalize_imported_curve(curve: &mut CurveConfig) -> Result<(), ContractError> {
    if !curve.hysteresis_c.is_finite() || curve.hysteresis_c < 0.0 {
        curve.hysteresis_c = CurveConfig::default().hysteresis_c;
    }
    curve.safety_floor_pct = curve.safety_floor_pct.clamp(MIN_SAFETY_FLOOR_PCT, 100);
    for pt in &mut curve.points {
        pt.duty_pct = pt.duty_pct.min(100);
    }
    FanCurve::validate(curve)
}

fn import_json_payload(raw: &str) -> Result<CurveConfig, ContractError> {
    let value: Value = serde_json::from_str(raw)
        .map_err(|e| ContractError::InvalidConfig(format!("invalid JSON legacy config: {e}")))?;

    // 1. Try MSI Center CW_Data (contains SmartFAN_Info with Base64 Level_T / Level_D).
    if let Some(curve) = try_extract_cw_data(&value)? {
        return Ok(curve);
    }

    // 2. Try AppConfig JSON ({ "curve": { ... } }).
    if let Some(curve_val) = value.get("curve") {
        if let Ok(curve) = serde_json::from_value::<CurveConfig>(curve_val.clone()) {
            return Ok(curve);
        }
    }

    // 3. Try direct CurveConfig JSON.
    if let Ok(curve) = serde_json::from_value::<CurveConfig>(value.clone()) {
        return Ok(curve);
    }

    // 4. Try FanControl-style / generic point arrays.
    if let Some(points) = try_extract_generic_json_points(&value) {
        return Ok(CurveConfig {
            points,
            ..CurveConfig::default()
        });
    }

    Err(ContractError::InvalidConfig(
        "JSON does not match CW_Data, CurveConfig, or known curve point schema".to_string(),
    ))
}

fn try_extract_cw_data(value: &Value) -> Result<Option<CurveConfig>, ContractError> {
    let mut smartfan_entries = Vec::new();
    collect_smartfan_objects(value, &mut smartfan_entries);

    if smartfan_entries.is_empty() {
        return Ok(None);
    }

    let mut saw_decode_error: Option<ContractError> = None;
    for entry in smartfan_entries {
        let Some(level_t_b64) = entry.get("Level_T").and_then(Value::as_str) else {
            continue;
        };
        let Some(level_d_b64) = entry.get("Level_D").and_then(Value::as_str) else {
            continue;
        };

        match decode_smartfan_pair(level_t_b64, level_d_b64) {
            Ok(Some(curve)) => return Ok(Some(curve)),
            Ok(None) => continue,
            Err(err) => {
                if saw_decode_error.is_none() {
                    saw_decode_error = Some(err);
                }
            }
        }
    }

    if let Some(err) = saw_decode_error {
        return Err(err);
    }

    Err(ContractError::InvalidConfig(
        "CW_Data SmartFAN_Info contained no valid curve points".to_string(),
    ))
}

fn collect_smartfan_objects<'a>(value: &'a Value, out: &mut Vec<&'a serde_json::Map<String, Value>>) {
    match value {
        Value::Object(map) => {
            if map.contains_key("Level_T") && map.contains_key("Level_D") {
                out.push(map);
            }
            if let Some(arr) = map.get("SmartFAN_Info").and_then(Value::as_array) {
                for item in arr {
                    collect_smartfan_objects(item, out);
                }
            }
            if let Some(arr) = map.get("Content").and_then(Value::as_array) {
                for item in arr {
                    collect_smartfan_objects(item, out);
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                collect_smartfan_objects(item, out);
            }
        }
        _ => {}
    }
}

fn decode_smartfan_pair(
    level_t_b64: &str,
    level_d_b64: &str,
) -> Result<Option<CurveConfig>, ContractError> {
    let temps = BASE64_STANDARD
        .decode(level_t_b64.trim())
        .map_err(|e| ContractError::InvalidConfig(format!("invalid SmartFAN Level_T base64: {e}")))?;
    let duties = BASE64_STANDARD
        .decode(level_d_b64.trim())
        .map_err(|e| ContractError::InvalidConfig(format!("invalid SmartFAN Level_D base64: {e}")))?;

    if temps.is_empty() || temps.len() != duties.len() {
        return Err(ContractError::InvalidConfig(
            "SmartFAN Level_T and Level_D must be non-empty and equal length".to_string(),
        ));
    }

    let mut points = Vec::new();
    for (idx, (&t, &d)) in temps.iter().zip(duties.iter()).enumerate() {
        // Unused trailing slots in MSI Center 10-byte arrays are zero-padded.
        if t == 0 && d == 0 {
            if idx > 0 {
                break;
            }
            continue;
        }
        if idx > 0 && t == 0 && !points.is_empty() {
            break;
        }

        points.push(FanCurvePoint {
            temp_c: f32::from(t),
            duty_pct: d.min(100),
        });
    }

    if points.is_empty() {
        return Ok(None);
    }

    let curve = CurveConfig {
        points,
        ..CurveConfig::default()
    };
    FanCurve::validate(&curve)?;
    Ok(Some(curve))
}

fn try_extract_generic_json_points(value: &Value) -> Option<Vec<FanCurvePoint>> {
    let arr = match value {
        Value::Array(arr) => arr,
        Value::Object(map) => map
            .get("points")
            .or_else(|| map.get("Points"))
            .and_then(Value::as_array)?,
        _ => return None,
    };

    let mut points = Vec::with_capacity(arr.len());
    for item in arr {
        let obj = item.as_object()?;
        let temp = obj
            .get("temp_c")
            .or_else(|| obj.get("Temperature"))
            .or_else(|| obj.get("temp"))
            .and_then(Value::as_f64)? as f32;
        let duty = obj
            .get("duty_pct")
            .or_else(|| obj.get("Value"))
            .or_else(|| obj.get("duty"))
            .and_then(Value::as_f64)?;
        if !duty.is_finite() {
            return None;
        }
        let clamped_duty = duty.round().clamp(0.0, 100.0) as u8;
        points.push(FanCurvePoint {
            temp_c: temp,
            duty_pct: clamped_duty,
        });
    }

    if points.is_empty() {
        None
    } else {
        Some(points)
    }
}

fn import_toml_payload(raw: &str) -> Result<CurveConfig, ContractError> {
    if let Ok(curve) = toml::from_str::<CurveConfig>(raw) {
        return Ok(curve);
    }
    let table = toml::from_str::<toml::Table>(raw)
        .map_err(|e| ContractError::InvalidConfig(format!("invalid TOML curve config: {e}")))?;
    if table.contains_key("curve") {
        let app_cfg = toml::from_str::<AppConfig>(raw)
            .map_err(|e| ContractError::InvalidConfig(format!("invalid TOML app config: {e}")))?;
        return Ok(app_cfg.curve);
    }
    Err(ContractError::InvalidConfig(
        "TOML file does not contain a curve configuration".to_string(),
    ))
}

fn import_afterburner_ini(raw: &str) -> Result<CurveConfig, ContractError> {
    let mut section = String::new();
    let mut profile1_fan_mode: Option<i64> = None;
    let mut profile1_fan_speed: Option<i64> = None;
    let mut fallback_fan_mode: Option<i64> = None;
    let mut fallback_fan_speed: Option<i64> = None;
    let mut saw_profile1 = false;

    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].trim().to_ascii_lowercase();
            if section == "profile1" {
                saw_profile1 = true;
            }
            continue;
        }
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let val = val.trim();
        if val.is_empty() {
            continue;
        }

        let target_mode = if section == "profile1" {
            &mut profile1_fan_mode
        } else if section == "startup" || section == "settings" {
            &mut fallback_fan_mode
        } else {
            continue;
        };

        let target_speed = if section == "profile1" {
            &mut profile1_fan_speed
        } else {
            &mut fallback_fan_speed
        };

        match key.as_str() {
            "fanmode" => {
                let parsed = val.parse::<i64>().map_err(|_| {
                    ContractError::InvalidConfig(format!("invalid Afterburner FanMode: {val}"))
                })?;
                *target_mode = Some(parsed);
            }
            "fanspeed" => {
                let parsed = val.parse::<i64>().map_err(|_| {
                    ContractError::InvalidConfig(format!("invalid Afterburner FanSpeed: {val}"))
                })?;
                *target_speed = Some(parsed);
            }
            _ => {}
        }
    }

    let fan_speed = profile1_fan_speed.or(fallback_fan_speed);
    let fan_mode = profile1_fan_mode.or(fallback_fan_mode);

    if let Some(speed) = fan_speed {
        let duty = speed.clamp(i64::from(MIN_SAFETY_FLOOR_PCT), 100) as u8;
        return Ok(CurveConfig {
            points: vec![
                FanCurvePoint {
                    temp_c: 35.0,
                    duty_pct: duty,
                },
                FanCurvePoint {
                    temp_c: 75.0,
                    duty_pct: duty,
                },
                FanCurvePoint {
                    temp_c: 85.0,
                    duty_pct: duty.max(90),
                },
            ],
            ..CurveConfig::default()
        });
    }

    if saw_profile1 && fan_mode == Some(0) {
        return Ok(CurveConfig::default());
    }

    Err(ContractError::InvalidConfig(
        "Afterburner INI does not contain a valid [Profile1] FanSpeed or FanMode".to_string(),
    ))
}
