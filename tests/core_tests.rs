use msi_contracts::{
    BackendKind, ContractError, CurveConfig, FanBackend, FanCurvePoint, FanProfile, FanReading,
    FanSource, GpuBackend, PollingConfig, PowerBackend, PowerEvent, PowerPlanInfo, SafetyState,
    SensorBackend, SensorSample, UiCommand,
};
use msi_core::{
    collect_once, import_legacy_config, preset_curve, AppConfig, FanCurve, SafetyPolicy,
    SchedulerConfig, TelemetryScheduler,
};
use msi_gpu::{NvmlGpuBackend, StubGpuBackend, SystemMonitor};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "msi_lite_{prefix}_{}_{}",
            std::process::id(),
            id
        ));
        fs::create_dir_all(&path).expect("create temp test dir");
        Self { path }
    }

    fn path(&self) -> &std::path::Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct MockSensor {
    temps: Arc<Mutex<Option<f32>>>,
    reconnect_calls: Arc<AtomicU32>,
}

impl MockSensor {
    fn new(initial_temp: Option<f32>) -> (Self, Arc<Mutex<Option<f32>>>, Arc<AtomicU32>) {
        let temps = Arc::new(Mutex::new(initial_temp));
        let reconnects = Arc::new(AtomicU32::new(0));
        (
            Self {
                temps: Arc::clone(&temps),
                reconnect_calls: Arc::clone(&reconnects),
            },
            temps,
            reconnects,
        )
    }
}

impl SensorBackend for MockSensor {
    fn backend_kind(&self) -> BackendKind {
        BackendKind::Mock
    }

    fn read_sensors(&mut self) -> Result<SensorSample, ContractError> {
        let cpu_temp_c = *self.temps.lock().unwrap();
        Ok(SensorSample {
            cpu_temp_c,
            mobo_temp_c: Some(36.0),
            fan_rpm: vec![FanReading {
                channel: 0,
                label: "CPU_FAN".to_string(),
                rpm: 1200,
                duty_pct: Some(45),
                source: FanSource::Motherboard,
                verified_pwm: false,
            }],
            gpu_fan_rpm: None,
            super_io_chip: None,
            status_note: None,
        })
    }

    fn reconnect(&mut self) -> Result<(), ContractError> {
        self.reconnect_calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

struct MockFan {
    dry_run: Arc<AtomicBool>,
    verified: Arc<AtomicBool>,
    restore_calls: Arc<AtomicU32>,
    applied_duties: Arc<Mutex<Vec<(u8, u8)>>>,
}

impl MockFan {
    fn new(dry_run: bool, verified: bool) -> Self {
        Self {
            dry_run: Arc::new(AtomicBool::new(dry_run)),
            verified: Arc::new(AtomicBool::new(verified)),
            restore_calls: Arc::new(AtomicU32::new(0)),
            applied_duties: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

#[derive(Clone)]
struct SharedMockFan(Arc<MockFan>);

impl FanBackend for SharedMockFan {
    fn is_dry_run(&self) -> bool {
        self.0.dry_run.load(Ordering::SeqCst)
    }

    fn can_write_verified(&self) -> bool {
        self.0.verified.load(Ordering::SeqCst)
    }

    fn apply_pwm(&self, channel: u8, duty_pct: u8) -> Result<(), ContractError> {
        if self.is_dry_run() || !self.can_write_verified() {
            return Err(ContractError::ReadOnlyMode("mock read-only".to_string()));
        }
        self.0.applied_duties.lock().unwrap().push((channel, duty_pct));
        Ok(())
    }

    fn restore_bios_auto(&self) -> Result<(), ContractError> {
        self.0.restore_calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

struct MockPower;

impl PowerBackend for MockPower {
    fn list_plans(&self) -> Result<Vec<PowerPlanInfo>, ContractError> {
        Ok(vec![PowerPlanInfo {
            guid: "381b4222-f694-41f0-9685-ff5bb260df2e".to_string(),
            name: "Balanced".to_string(),
            active: true,
        }])
    }

    fn active_plan(&self) -> Result<Option<PowerPlanInfo>, ContractError> {
        Ok(Some(PowerPlanInfo {
            guid: "381b4222-f694-41f0-9685-ff5bb260df2e".to_string(),
            name: "Balanced".to_string(),
            active: true,
        }))
    }

    fn set_active_plan(&self, _guid: &str) -> Result<(), ContractError> {
        Ok(())
    }
}

#[test]
fn curve_validation_rejects_invalid_and_accepts_valid() {
    assert!(FanCurve::new(CurveConfig {
        points: vec![],
        ..CurveConfig::default()
    })
    .is_err());

    // Duplicate temperature
    assert!(FanCurve::new(CurveConfig {
        points: vec![
            FanCurvePoint { temp_c: 40.0, duty_pct: 30 },
            FanCurvePoint { temp_c: 40.0, duty_pct: 50 },
        ],
        ..CurveConfig::default()
    })
    .is_err());

    // Decreasing temperature
    assert!(FanCurve::new(CurveConfig {
        points: vec![
            FanCurvePoint { temp_c: 60.0, duty_pct: 30 },
            FanCurvePoint { temp_c: 50.0, duty_pct: 50 },
        ],
        ..CurveConfig::default()
    })
    .is_err());

    // Duty > 100
    assert!(FanCurve::new(CurveConfig {
        points: vec![FanCurvePoint { temp_c: 40.0, duty_pct: 101 }],
        ..CurveConfig::default()
    })
    .is_err());

    // Negative hysteresis or NaN temp
    assert!(FanCurve::new(CurveConfig {
        hysteresis_c: -1.0,
        ..CurveConfig::default()
    })
    .is_err());
    assert!(FanCurve::new(CurveConfig {
        points: vec![FanCurvePoint {
            temp_c: f32::NAN,
            duty_pct: 40,
        }],
        ..CurveConfig::default()
    })
    .is_err());

    assert!(FanCurve::new(CurveConfig::default()).is_ok());
}

#[test]
fn curve_linear_interpolation_and_endpoint_clamping() {
    let curve = FanCurve::new(CurveConfig {
        points: vec![
            FanCurvePoint { temp_c: 35.0, duty_pct: 30 },
            FanCurvePoint { temp_c: 55.0, duty_pct: 50 },
            FanCurvePoint { temp_c: 75.0, duty_pct: 90 },
        ],
        hysteresis_c: 0.0,
        ramp_down_delay_secs: 0,
        safety_floor_pct: 25,
    })
    .unwrap();

    // Clamped endpoints
    assert_eq!(curve.interpolate(10.0), 30);
    assert_eq!(curve.interpolate(35.0), 30);
    assert_eq!(curve.interpolate(75.0), 90);
    assert_eq!(curve.interpolate(95.0), 90);

    // Exact & midpoint interpolation
    assert_eq!(curve.interpolate(45.0), 40);
    assert_eq!(curve.interpolate(55.0), 50);
    assert_eq!(curve.interpolate(65.0), 70);
}

#[test]
fn curve_two_way_hysteresis_resists_minor_oscillations() {
    let mut curve = FanCurve::new(CurveConfig {
        points: vec![
            FanCurvePoint { temp_c: 35.0, duty_pct: 30 },
            FanCurvePoint { temp_c: 55.0, duty_pct: 50 },
            FanCurvePoint { temp_c: 75.0, duty_pct: 90 },
        ],
        hysteresis_c: 3.0,
        ramp_down_delay_secs: 0,
        safety_floor_pct: 25,
    })
    .unwrap();

    let t0 = Instant::now();
    // Initial anchor at 55°C -> 50%
    assert_eq!(curve.evaluate(55.0, t0), 50);

    // Minor upward oscillation (+2°C < 3°C) held at 50%
    assert_eq!(curve.evaluate(57.0, t0 + Duration::from_secs(1)), 50);

    // Minor downward oscillation (-2.5°C < 3°C) held at 50%
    assert_eq!(curve.evaluate(52.5, t0 + Duration::from_secs(2)), 50);

    // Exceeds upward hysteresis (+5°C >= 3°C) -> ramps UP immediately to 60%
    assert_eq!(curve.evaluate(60.0, t0 + Duration::from_secs(3)), 60);

    // Minor oscillation around new 60°C anchor held at 60%
    assert_eq!(curve.evaluate(58.0, t0 + Duration::from_secs(4)), 60);
    assert_eq!(curve.evaluate(62.0, t0 + Duration::from_secs(5)), 60);
}

#[test]
fn curve_deterministic_ramp_down_delay_and_immediate_ramp_up() {
    let mut curve = FanCurve::new(CurveConfig {
        points: vec![
            FanCurvePoint { temp_c: 35.0, duty_pct: 30 },
            FanCurvePoint { temp_c: 55.0, duty_pct: 50 },
            FanCurvePoint { temp_c: 75.0, duty_pct: 90 },
        ],
        hysteresis_c: 3.0,
        ramp_down_delay_secs: 6,
        safety_floor_pct: 25,
    })
    .unwrap();

    let t0 = Instant::now();
    assert_eq!(curve.evaluate(70.0, t0), 80);

    // Temp drops sharply to 55°C (duty target 50%), starts ramp-down timer at t0+1s
    assert_eq!(curve.evaluate(55.0, t0 + Duration::from_secs(1)), 80);
    // Still below 6s elapsed -> stays at 80%
    assert_eq!(curve.evaluate(55.0, t0 + Duration::from_secs(6)), 80);

    // Brief spike back to 70°C cancels pending ramp-down timer
    assert_eq!(curve.evaluate(70.0, t0 + Duration::from_secs(6)), 80);

    // Drop again at t0+7s; at t0+12s (5s elapsed) still held at 80%
    assert_eq!(curve.evaluate(55.0, t0 + Duration::from_secs(7)), 80);
    assert_eq!(curve.evaluate(55.0, t0 + Duration::from_secs(12)), 80);
    // At t0+13s (6s elapsed >= 6s) -> ramps down to 50%
    assert_eq!(curve.evaluate(55.0, t0 + Duration::from_secs(13)), 50);

    // Rising temp to 75°C ramps UP immediately (no delay)
    assert_eq!(curve.evaluate(75.0, t0 + Duration::from_secs(13)), 90);
}

#[test]
fn safety_policy_thermal_override_beats_wake_grace_and_readonly() {
    let mut policy = SafetyPolicy::new(5);
    let t0 = Instant::now();
    policy.on_power_event(PowerEvent::Resume, t0);

    let decision = policy.evaluate(Some(88.0), Some(30), 25, false, t0 + Duration::from_secs(1));
    assert_eq!(decision.state, SafetyState::ThermalOverride);
    assert_eq!(decision.target_duty_pct, Some(100));
}

#[test]
fn safety_policy_stale_fallback_and_wake_grace_suppression() {
    let mut policy = SafetyPolicy::new(5);
    let t0 = Instant::now();

    // First 3 missing ticks stay Normal (or ReadOnly if fan writes disabled)
    for i in 1..=3 {
        let d = policy.evaluate(None, None, 25, true, t0 + Duration::from_secs(i));
        assert_eq!(d.stale_ticks, i as u32);
        assert_eq!(d.state, SafetyState::Normal);
    }

    // 4th missing tick (> 3) forces 100% StaleFallback
    let d4 = policy.evaluate(None, None, 25, true, t0 + Duration::from_secs(4));
    assert_eq!(d4.stale_ticks, 4);
    assert_eq!(d4.state, SafetyState::StaleFallback);
    assert_eq!(d4.target_duty_pct, Some(100));

    // Resume resets stale_ticks and opens 5s WakeGrace window
    let t_resume = t0 + Duration::from_secs(10);
    policy.on_power_event(PowerEvent::Resume, t_resume);
    assert_eq!(policy.stale_ticks(), 0);

    for i in 1..=4 {
        let d = policy.evaluate(None, None, 25, true, t_resume + Duration::from_secs(i));
        assert_eq!(d.state, SafetyState::WakeGrace);
        assert_eq!(d.target_duty_pct, None);
    }

    // Once WakeGrace expires (>= 5s) and sensor is still missing (> 3 ticks), fallback triggers
    let d_expired = policy.evaluate(None, None, 25, true, t_resume + Duration::from_secs(5));
    assert_eq!(d_expired.state, SafetyState::StaleFallback);
    assert_eq!(d_expired.target_duty_pct, Some(100));
}

#[test]
fn safety_policy_enforces_floor_and_readonly_awareness() {
    let mut policy = SafetyPolicy::new(5);
    let now = Instant::now();

    // Enforces minimum 25% even if requested floor is lower
    let d_min = policy.evaluate(Some(42.0), Some(10), 10, true, now);
    assert_eq!(d_min.state, SafetyState::Normal);
    assert_eq!(d_min.target_duty_pct, Some(25));

    // Enforces higher custom floor (35%)
    let d_custom = policy.evaluate(Some(42.0), Some(28), 35, true, now);
    assert_eq!(d_custom.state, SafetyState::Normal);
    assert_eq!(d_custom.target_duty_pct, Some(35));

    // ReadOnly reported when fan_write_enabled == false and no override
    let d_ro = policy.evaluate(Some(42.0), Some(45), 25, false, now);
    assert_eq!(d_ro.state, SafetyState::ReadOnly);
    assert_eq!(d_ro.target_duty_pct, Some(45));
}

#[test]
fn atomic_toml_roundtrip_and_presets() {
    for profile in [
        FanProfile::Silent,
        FanProfile::Balanced,
        FanProfile::Gaming,
        FanProfile::BiosAuto,
    ] {
        assert!(FanCurve::validate(&preset_curve(profile)).is_ok());
    }

    let dir = TempDir::new("config_roundtrip");
    let cfg_path = dir.path().join("nested").join("config.toml");

    // Non-existent path loads default cleanly
    let default_loaded = AppConfig::load_or_default(&cfg_path).unwrap();
    assert_eq!(default_loaded, AppConfig::default());

    let custom = AppConfig {
        active_profile: FanProfile::Gaming,
        curve: preset_curve(FanProfile::Gaming),
        polling: PollingConfig {
            tray_ms: 3000,
            ui_open_ms: 800,
            wake_grace_secs: 7,
        },
        active_power_plan_guid: Some("8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c".to_string()),
        fan_channel: 1,
        ..Default::default()
    };

    custom.save_to_path(&cfg_path).unwrap();
    assert!(cfg_path.exists());
    assert!(!cfg_path.with_file_name("config.toml.tmp").exists());

    let loaded = AppConfig::load_from_path(&cfg_path).unwrap();
    assert_eq!(loaded, custom);
}

#[test]
fn legacy_importer_supports_cw_data_afterburner_and_generic_formats() {
    let dir = TempDir::new("legacy_import");

    // (a) MSI Center CW_Data JSON with Base64 SmartFAN_Info (real FAN4 bytes: [40,55,70,85,0..], [50,70,90,100,0..])
    let cw_path = dir.path().join("cw_data.json");
    let cw_json = r#"[
      {
        "Model": "B560M-A PRO",
        "Profile": "User",
        "Content": [
          {
            "SmartFAN_Info": [
              {
                "Level_T": "KDdGVQAAAAAAAA==",
                "Level_D": "MkZaZAAAAAAAAA=="
              }
            ]
          }
        ]
      }
    ]"#;
    fs::write(&cw_path, cw_json).unwrap();
    let imported_cw = import_legacy_config(&cw_path).unwrap();
    assert_eq!(imported_cw.points.len(), 4);
    assert_eq!(imported_cw.points[0], FanCurvePoint { temp_c: 40.0, duty_pct: 50 });
    assert_eq!(imported_cw.points[1], FanCurvePoint { temp_c: 55.0, duty_pct: 70 });
    assert_eq!(imported_cw.points[2], FanCurvePoint { temp_c: 70.0, duty_pct: 90 });
    assert_eq!(imported_cw.points[3], FanCurvePoint { temp_c: 85.0, duty_pct: 100 });

    // (b) MSI Afterburner VEN_*.cfg INI
    let ab_path = dir.path().join("VEN_10DE_DEV_2182.cfg");
    let ab_ini = "\
[Startup]
Format=2
[Profile1]
Format=2
PowerLimit=100
ThermalLimit=83
FanMode=1
FanSpeed=65
";
    fs::write(&ab_path, ab_ini).unwrap();
    let imported_ab = import_legacy_config(&ab_path).unwrap();
    assert!(FanCurve::validate(&imported_ab).is_ok());
    assert_eq!(imported_ab.points[0].duty_pct, 65);
    assert!(imported_ab.safety_floor_pct >= 25);

    // (c) Generic FanControl-like JSON clamping out-of-range duty (>100) safely
    let fc_path = dir.path().join("fancontrol.json");
    let fc_json = r#"{
      "Points": [
        { "Temperature": 35.0, "Value": 30 },
        { "Temperature": 65.0, "Value": 120 }
      ]
    }"#;
    fs::write(&fc_path, fc_json).unwrap();
    let imported_fc = import_legacy_config(&fc_path).unwrap();
    assert_eq!(imported_fc.points[0], FanCurvePoint { temp_c: 35.0, duty_pct: 30 });
    assert_eq!(imported_fc.points[1], FanCurvePoint { temp_c: 65.0, duty_pct: 100 });

    // Invalid inputs rejected
    let bad_b64 = dir.path().join("bad_cw.json");
    fs::write(&bad_b64, r#"{"SmartFAN_Info":[{"Level_T":"!!!","Level_D":"AAA="}]}"#).unwrap();
    assert!(import_legacy_config(&bad_b64).is_err());

    let bad_ini = dir.path().join("bad.cfg");
    fs::write(&bad_ini, "[Other]\nFoo=Bar\n").unwrap();
    assert!(import_legacy_config(&bad_ini).is_err());

    let bad_unsorted = dir.path().join("unsorted.json");
    fs::write(
        &bad_unsorted,
        r#"{"points":[{"temp_c":60,"duty_pct":40},{"temp_c":50,"duty_pct":60}]}"#,
    )
    .unwrap();
    assert!(import_legacy_config(&bad_unsorted).is_err());
}

#[test]
fn scheduler_lifecycle_suspend_resume_and_collect_once() {
    let dir = TempDir::new("scheduler");
    let cfg_path = dir.path().join("config.toml");

    let (mut sensor, temp_handle, reconnects) = MockSensor::new(Some(50.0));
    let fan_inner = Arc::new(MockFan::new(false, true));
    let fan = SharedMockFan(Arc::clone(&fan_inner));
    let mut gpu = StubGpuBackend;
    let power = MockPower;
    let mut sys = || (18.5_f32, 4096_u64, 16384_u64);

    let snap = collect_once(
        &mut sensor,
        &mut gpu,
        &power,
        &fan,
        &mut sys,
        &AppConfig::default(),
    );
    assert_eq!(snap.cpu_temp_c, Some(50.0));
    assert_eq!(snap.backend_kind, BackendKind::Mock);
    assert_eq!(snap.ram_total_mb, 16384);

    let (sensor2, _, reconnects2) = MockSensor::new(Some(50.0));
    let _ = (temp_handle, reconnects);

    let app_cfg = AppConfig {
        polling: PollingConfig {
            tray_ms: 40,
            ui_open_ms: 20,
            wake_grace_secs: 5,
        },
        ..Default::default()
    };

    let handle = TelemetryScheduler::spawn(SchedulerConfig {
        sensor: Box::new(sensor2),
        gpu: Box::new(StubGpuBackend),
        fan: Box::new(fan),
        power: Box::new(MockPower),
        system: Box::new(|| (22.0_f32, 5000_u64, 16384_u64)),
        app_config: app_cfg,
        config_path: Some(cfg_path.clone()),
        initial_ui_visible: false,
        on_snapshot: None,
    });

    // Initial snapshot emitted promptly
    let first = handle
        .snapshot_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("initial snapshot");
    assert_eq!(first.active_profile, FanProfile::Balanced);
    assert_eq!(first.safety_state, SafetyState::Normal);

    // Suspend restores BIOS auto; Resume triggers reconnect
    handle.send_power_event(PowerEvent::Suspend).unwrap();
    handle.send_power_event(PowerEvent::Resume).unwrap();
    handle.send_command(UiCommand::SetUiVisible(true)).unwrap();

    let mut saw_reconnect = false;
    for _ in 0..10 {
        if handle
            .snapshot_rx
            .recv_timeout(Duration::from_secs(1))
            .is_ok()
            && reconnects2.load(Ordering::SeqCst) >= 1
        {
            saw_reconnect = true;
            break;
        }
    }
    assert!(saw_reconnect, "expected sensor reconnect on PowerEvent::Resume");
    assert!(fan_inner.restore_calls.load(Ordering::SeqCst) >= 1);

    handle.shutdown();
    assert!(cfg_path.exists());
}

#[test]
fn scheduler_bounded_channel_drops_oldest_without_blocking() {
    let (sensor, temp_handle, _) = MockSensor::new(Some(40.0));
    let fan = SharedMockFan(Arc::new(MockFan::new(true, false)));

    let app_cfg = AppConfig {
        polling: PollingConfig {
            tray_ms: 15,
            ui_open_ms: 15,
            wake_grace_secs: 5,
        },
        ..Default::default()
    };

    let tick_count = Arc::new(AtomicU32::new(0));
    let tick_count_cb = Arc::clone(&tick_count);
    let handle = TelemetryScheduler::spawn(SchedulerConfig {
        sensor: Box::new(sensor),
        gpu: Box::new(StubGpuBackend),
        fan: Box::new(fan),
        power: Box::new(MockPower),
        system: Box::new(|| (10.0_f32, 2048_u64, 16384_u64)),
        app_config: app_cfg,
        config_path: None,
        initial_ui_visible: true,
        on_snapshot: Some(Box::new(move || {
            let n = tick_count_cb.fetch_add(1, Ordering::SeqCst) + 1;
            if n == 6 {
                // Change temp on later ticks so we can verify latest snapshots survive eviction
            }
        })),
    });

    // Let more than 4 snapshots accumulate without reading
    let deadline = Instant::now() + Duration::from_secs(2);
    while tick_count.load(Ordering::SeqCst) < 6 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(tick_count.load(Ordering::SeqCst) >= 6);

    *temp_handle.lock().unwrap() = Some(62.0);
    handle.send_command(UiCommand::SetProfile(FanProfile::Gaming)).unwrap();

    // Drain bounded(4) channel and confirm newest Gaming / 62°C snapshot is present
    let mut drained = Vec::new();
    std::thread::sleep(Duration::from_millis(40));
    while let Ok(s) = handle.snapshot_rx.try_recv() {
        drained.push(s);
    }
    assert!(drained.len() <= 4);
    assert!(!drained.is_empty());
    assert_eq!(drained.last().unwrap().active_profile, FanProfile::Gaming);

    handle.shutdown();
}

#[test]
fn system_monitor_and_nvml_graceful_smoke() {
    let mut sys = SystemMonitor::new();
    let (cpu, used_mb, total_mb) = sys.sample();
    assert!((0.0..=100.0).contains(&cpu));
    assert!(total_mb > 0);
    assert!(used_mb <= total_mb);

    let mut gpu = NvmlGpuBackend::new();
    let _maybe_metrics = gpu.read_gpu();
    assert!(gpu.reconnect().is_ok());
}
