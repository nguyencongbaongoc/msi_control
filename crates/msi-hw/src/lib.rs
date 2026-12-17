//! Hardware abstraction, safety guards, Win32 power management, and legacy codecs for `msi_lite`.

pub mod fan;
pub mod legacy_codec;
pub mod mock;
pub mod power;
pub mod power_events;
pub mod safety;
pub mod sensors;

pub use fan::SuperIoFanController;
pub use legacy_codec::{
    cw_fan_to_curve_config, decode_smartfan_b64, eval_curve_duty, parse_afterburner_ini,
    parse_cw_data_json, validate_curve_points, AfterburnerProfileData, DecodedCwData,
    DecodedCwFan,
};
pub use mock::{MockBackend, MockScenario};
pub use power::WinPowerPlan;
pub use power_events::{
    handle_power_broadcast_code, PowerBroadcastListener, PBT_APMRESUMEAUTOMATIC,
    PBT_APMRESUMESUSPEND, PBT_APMSUSPEND,
};
pub use safety::FanSafetyGuard;
pub use sensors::{
    dump_raw_hwinfo, probe_pawnio_availability, probe_shared_memory, probe_wmi_sensors,
    CompositeSensorBackend, PawnIoStatus,
};
