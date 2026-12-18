pub mod config;
pub mod curve;
pub mod safety;
pub mod scheduler;

pub use config::{
    default_app_dir, default_config_path, import_legacy_config, import_legacy_config_from_str,
    preset_curve, AppConfig,
};
pub use curve::{interpolate_points, FanCurve};
pub use safety::{
    SafetyDecision, SafetyPolicy, DEFAULT_MAX_STALE_TICKS, DEFAULT_THERMAL_OVERRIDE_C,
    MIN_SAFETY_FLOOR_PCT,
};
pub use scheduler::{
    collect_once, SchedulerConfig, SchedulerHandle, SystemMetrics, SystemSampler,
    TelemetryScheduler,
};

pub use crossbeam_channel;

pub fn core_ready() -> bool {
    true
}
