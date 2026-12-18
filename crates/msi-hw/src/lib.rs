//! Hardware abstraction, safety guards, Win32 power management, PawnIO NCT6687D driver, and legacy codecs for `msi_lite`.

pub mod fan;
pub mod legacy_codec;
pub mod mock;
pub mod pawnio;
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
pub use pawnio::{
    decode_nct6687_rpm, decode_nct6687_temp, default_lpcio_module_path,
    detect_conflicting_fan_writers, filter_conflicting_process_names, is_current_process_admin,
    parse_smbios_baseboard, pct_to_pwm_u8, pwm_u8_to_pct, read_dmi_board_info,
    run_pawnio_read_stability, run_pwm_channel_probe, verify_board_identity, DmiBoardInfo,
    IsaBusMutexGuard, Nct6687dDriver, Nct6687dExtendedTemps, PawnIoClient,
    CONFLICTING_FAN_WRITER_EXES, NCT6687D_CHIP_ID, NCT6687D_FAN_CHANNEL_COUNT,
    NCT6687D_FAN_LABELS,
};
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
