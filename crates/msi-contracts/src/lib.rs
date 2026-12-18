use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;
use thiserror::Error;

/// Hardware telemetry backend active on the current machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BackendKind {
    Mock,
    WmiLhm,
    SharedMemory,
    PawnIo,
    Hybrid,
}

impl fmt::Display for BackendKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Mock => write!(f, "Mock"),
            Self::WmiLhm => write!(f, "WmiLhm"),
            Self::SharedMemory => write!(f, "SharedMemory"),
            Self::PawnIo => write!(f, "PawnIo"),
            Self::Hybrid => write!(f, "Hybrid"),
        }
    }
}

/// Supported fan control profiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FanProfile {
    Silent,
    Balanced,
    Gaming,
    BiosAuto,
    Custom,
}

impl fmt::Display for FanProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Silent => write!(f, "Silent"),
            Self::Balanced => write!(f, "Balanced"),
            Self::Gaming => write!(f, "Gaming"),
            Self::BiosAuto => write!(f, "BiosAuto"),
            Self::Custom => write!(f, "Custom"),
        }
    }
}

impl FromStr for FanProfile {
    type Err = ContractError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "silent" => Ok(Self::Silent),
            "balanced" => Ok(Self::Balanced),
            "gaming" => Ok(Self::Gaming),
            "bios-auto" | "bios_auto" | "biosauto" | "auto" => Ok(Self::BiosAuto),
            "custom" => Ok(Self::Custom),
            other => Err(ContractError::InvalidConfig(format!(
                "unknown fan profile: {other}"
            ))),
        }
    }
}

/// Active safety policy state reported to UI and logs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SafetyState {
    Normal,
    ReadOnly,
    ThermalOverride,
    StaleFallback,
    WakeGrace,
}

impl fmt::Display for SafetyState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Normal => write!(f, "Normal"),
            Self::ReadOnly => write!(f, "ReadOnly"),
            Self::ThermalOverride => write!(f, "ThermalOverride"),
            Self::StaleFallback => write!(f, "StaleFallback"),
            Self::WakeGrace => write!(f, "WakeGrace"),
        }
    }
}

/// Power transitions from Windows WM_POWERBROADCAST.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PowerEvent {
    Suspend,
    Resume,
}

/// Single control point on a fan curve.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FanCurvePoint {
    pub temp_c: f32,
    pub duty_pct: u8,
}

/// Fan curve and dynamic control parameters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CurveConfig {
    pub points: Vec<FanCurvePoint>,
    pub hysteresis_c: f32,
    pub ramp_down_delay_secs: u64,
    pub safety_floor_pct: u8,
}

impl Default for CurveConfig {
    fn default() -> Self {
        Self {
            points: vec![
                FanCurvePoint { temp_c: 35.0, duty_pct: 30 },
                FanCurvePoint { temp_c: 55.0, duty_pct: 45 },
                FanCurvePoint { temp_c: 70.0, duty_pct: 70 },
                FanCurvePoint { temp_c: 82.0, duty_pct: 95 },
            ],
            hysteresis_c: 3.0,
            ramp_down_delay_secs: 6,
            safety_floor_pct: 25,
        }
    }
}

/// Adaptive polling intervals and Sleep/Resume stabilization grace period.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PollingConfig {
    pub tray_ms: u64,
    pub ui_open_ms: u64,
    pub wake_grace_secs: u64,
}

impl Default for PollingConfig {
    fn default() -> Self {
        Self {
            tray_ms: 2500,
            ui_open_ms: 1000,
            wake_grace_secs: 5,
        }
    }
}

/// Origin of a fan tachometer reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum FanSource {
    #[default]
    Motherboard,
    Gpu,
}

/// UI color theme selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
    System,
}

/// UI accent color preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AccentPreset {
    #[default]
    CyanSteel,
    MsiCrimson,
    Emerald,
}

impl AccentPreset {
    pub const ALL: [Self; 3] = [Self::CyanSteel, Self::MsiCrimson, Self::Emerald];

    pub fn slug(self) -> &'static str {
        match self {
            Self::CyanSteel => "cyan",
            Self::MsiCrimson => "crimson",
            Self::Emerald => "emerald",
        }
    }
}

impl fmt::Display for AccentPreset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CyanSteel => write!(f, "Cyan Steel"),
            Self::MsiCrimson => write!(f, "MSI Crimson"),
            Self::Emerald => write!(f, "Emerald"),
        }
    }
}

/// User interface preferences persisted in `config.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct UiSettings {
    pub theme: ThemeMode,
    #[serde(default)]
    pub accent: AccentPreset,
    pub reduced_motion: bool,
    pub autostart_enabled: bool,
}

/// Single fan header reading.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FanReading {
    pub channel: u8,
    pub label: String,
    pub rpm: u32,
    pub duty_pct: Option<u8>,
    #[serde(default)]
    pub source: FanSource,
    #[serde(default)]
    pub verified_pwm: bool,
}

/// GPU telemetry collected via NVML (optional when no NVIDIA GPU is available).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GpuMetrics {
    pub name: String,
    pub temp_c: Option<f32>,
    pub utilization_pct: Option<u32>,
    pub vram_used_mb: Option<u64>,
    pub vram_total_mb: Option<u64>,
    pub clock_mhz: Option<u32>,
    pub power_w: Option<f32>,
    pub fan_pct: Option<u32>,
    #[serde(default)]
    pub fan_rpm: Option<u32>,
}

/// Available Windows Power Plan metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PowerPlanInfo {
    pub guid: String,
    pub name: String,
    pub active: bool,
}

/// Raw hardware sample returned by a `SensorBackend`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SensorSample {
    pub cpu_temp_c: Option<f32>,
    pub mobo_temp_c: Option<f32>,
    pub fan_rpm: Vec<FanReading>,
    #[serde(default)]
    pub gpu_fan_rpm: Option<u32>,
    #[serde(default)]
    pub super_io_chip: Option<String>,
    pub status_note: Option<String>,
}

/// Unified snapshot emitted by the core scheduler to Tray and UI.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TelemetrySnapshot {
    pub timestamp_unix_ms: u64,
    pub cpu_temp_c: Option<f32>,
    pub mobo_temp_c: Option<f32>,
    pub cpu_usage_pct: f32,
    pub ram_used_mb: u64,
    pub ram_total_mb: u64,
    pub fan_rpm: Vec<FanReading>,
    pub gpu: Option<GpuMetrics>,
    pub active_power_plan: Option<PowerPlanInfo>,
    pub backend_kind: BackendKind,
    pub stale_ticks: u32,
    pub safety_state: SafetyState,
    pub active_profile: FanProfile,
    pub target_duty_pct: Option<u8>,
    pub fan_write_enabled: bool,
    #[serde(default)]
    pub board_verified: bool,
    #[serde(default)]
    pub super_io_chip: Option<String>,
    #[serde(default)]
    pub conflict_apps: Vec<String>,
    #[serde(default)]
    pub pawnio_ready: bool,
    #[serde(default)]
    pub is_admin: bool,
    pub status_note: Option<String>,
}

/// Commands sent from Tray or egui window to the core scheduler.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum UiCommand {
    SetProfile(FanProfile),
    UpdateCurve(CurveConfig),
    UpdatePolling(PollingConfig),
    UpdateUiSettings(UiSettings),
    SetPowerPlan(String),
    RestoreBiosAuto,
    ImportConfigPath(String),
    SetUiVisible(bool),
    Shutdown,
}

/// Initial state payload provided to the UI window on launch.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiStateInit {
    pub active_profile: FanProfile,
    pub curve: CurveConfig,
    pub polling: PollingConfig,
    pub power_plans: Vec<PowerPlanInfo>,
    pub fan_write_enabled: bool,
    #[serde(default)]
    pub enable_fan_write_requested: bool,
    #[serde(default)]
    pub board_verified: bool,
    #[serde(default)]
    pub super_io_chip: Option<String>,
    #[serde(default)]
    pub ui_settings: UiSettings,
    pub log_path: String,
    pub config_path: String,
    pub usb_hid_notes: String,
    pub latest_snapshot: Option<TelemetrySnapshot>,
}

/// Shared contract errors across hardware, GPU, core, and UI crates.
#[derive(Debug, Error)]
pub enum ContractError {
    #[error("read-only mode active: {0}")]
    ReadOnlyMode(String),
    #[error("sensor unavailable: {0}")]
    SensorUnavailable(String),
    #[error("backend error: {0}")]
    Backend(String),
    #[error("invalid configuration: {0}")]
    InvalidConfig(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

/// Reads motherboard/CPU temperatures and fan speeds.
pub trait SensorBackend: Send {
    fn backend_kind(&self) -> BackendKind;
    fn read_sensors(&mut self) -> Result<SensorSample, ContractError>;
    fn reconnect(&mut self) -> Result<(), ContractError> {
        Ok(())
    }
}

/// Controls fan PWM duty cycles and restores BIOS automatic control.
pub trait FanBackend: Send + Sync {
    fn is_dry_run(&self) -> bool;
    fn can_write_verified(&self) -> bool;
    fn apply_pwm(&self, channel: u8, duty_pct: u8) -> Result<(), ContractError>;
    fn restore_bios_auto(&self) -> Result<(), ContractError>;
}

/// Reads discrete GPU metrics (e.g., via NVML).
pub trait GpuBackend: Send {
    fn read_gpu(&mut self) -> Option<GpuMetrics>;
    fn reconnect(&mut self) -> Result<(), ContractError> {
        Ok(())
    }
}

/// Enumerates and switches existing Windows Power Plans.
pub trait PowerBackend: Send + Sync {
    fn list_plans(&self) -> Result<Vec<PowerPlanInfo>, ContractError>;
    fn active_plan(&self) -> Result<Option<PowerPlanInfo>, ContractError>;
    fn set_active_plan(&self, guid: &str) -> Result<(), ContractError>;
}
