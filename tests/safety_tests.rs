//! Safety, lifecycle, read-only enforcement, and hardware backend smoke tests for `msi-hw`.

use msi_contracts::{
    BackendKind, ContractError, FanBackend, PowerBackend, PowerEvent, SensorBackend,
};
use msi_hw::{
    decode_nct6687_rpm, decode_nct6687_temp, filter_conflicting_process_names,
    parse_smbios_baseboard, pawnio::{decode_execute_fn_output, encode_execute_fn_input},
    pct_to_pwm_u8, pwm_u8_to_pct, verify_board_identity, CompositeSensorBackend, DmiBoardInfo,
    FanSafetyGuard, MockBackend, MockScenario, Nct6687dDriver, PowerBroadcastListener,
    SuperIoFanController, WinPowerPlan, NCT6687D_CHIP_ID, PBT_APMRESUMEAUTOMATIC,
    PBT_APMRESUMESUSPEND, PBT_APMSUSPEND,
};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

static PANIC_HOOK_TEST_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn fan_safety_guard_restores_on_drop() {
    let mock = MockBackend::new();
    let fan: Arc<dyn FanBackend> = Arc::new(mock.clone());
    assert_eq!(mock.restore_bios_auto_count(), 0);

    {
        let _guard = FanSafetyGuard::new(fan);
    }

    assert_eq!(mock.restore_bios_auto_count(), 1);
}

#[test]
fn fan_safety_guard_restores_on_panic_unwind_idempotently() {
    let _serial = PANIC_HOOK_TEST_LOCK.lock().unwrap();
    let mock = MockBackend::new();
    let fan: Arc<dyn FanBackend> = Arc::new(mock.clone());
    let guard = FanSafetyGuard::new(fan);

    let res = catch_unwind(AssertUnwindSafe(move || {
        let _held = guard;
        panic!("simulated thermal loop panic");
    }));

    assert!(res.is_err(), "panic should unwind to catch_unwind");
    // Both the panic hook and Drop unwind fire, but FanSafetyGuard ensures idempotent 1 call.
    assert_eq!(mock.restore_bios_auto_count(), 1);
}

#[test]
fn fan_safety_guard_suspend_resume_cycle() {
    let mock = MockBackend::new();
    let fan: Arc<dyn FanBackend> = Arc::new(mock.clone());
    let guard = FanSafetyGuard::new(fan);

    guard.trigger_suspend_restore().unwrap();
    assert_eq!(mock.restore_bios_auto_count(), 1);
    assert!(guard.is_restored());

    // Duplicate suspend notification in the same cycle is idempotent.
    guard.trigger_suspend_restore().unwrap();
    assert_eq!(mock.restore_bios_auto_count(), 1);

    // Resume re-arms the guard for the next cycle / process exit.
    guard.mark_active();
    assert!(!guard.is_restored());

    drop(guard);
    assert_eq!(mock.restore_bios_auto_count(), 2);
}

#[test]
fn power_broadcast_listener_suspend_and_resume_transitions() {
    let mock = MockBackend::new();
    let fan: Arc<dyn FanBackend> = Arc::new(mock.clone());
    let guard = Arc::new(FanSafetyGuard::new(fan));
    let (tx, rx) = mpsc::channel::<PowerEvent>();

    let mut listener = PowerBroadcastListener::spawn(Some(Arc::clone(&guard)), move |ev| {
        let _ = tx.send(ev);
    })
    .expect("PowerBroadcastListener should spawn cleanly");

    listener
        .post_test_broadcast(PBT_APMSUSPEND)
        .expect("posting PBT_APMSUSPEND should succeed");

    #[cfg(windows)]
    {
        let ev1 = rx
            .recv_timeout(Duration::from_secs(3))
            .expect("should receive PowerEvent::Suspend");
        assert_eq!(ev1, PowerEvent::Suspend);
        assert_eq!(mock.restore_bios_auto_count(), 1);

        listener
            .post_test_broadcast(PBT_APMRESUMESUSPEND)
            .expect("posting PBT_APMRESUMESUSPEND should succeed");
        let ev2 = rx
            .recv_timeout(Duration::from_secs(3))
            .expect("should receive PowerEvent::Resume");
        assert_eq!(ev2, PowerEvent::Resume);
        assert!(!guard.is_restored(), "Resume should re-arm guard");

        listener
            .post_test_broadcast(PBT_APMRESUMEAUTOMATIC)
            .expect("posting PBT_APMRESUMEAUTOMATIC should succeed");
        let ev3 = rx
            .recv_timeout(Duration::from_secs(3))
            .expect("should receive PowerEvent::Resume (automatic)");
        assert_eq!(ev3, PowerEvent::Resume);
    }

    listener.shutdown();
    // Dropping Arc<FanSafetyGuard> after shutdown triggers final Drop restore.
    drop(guard);
    #[cfg(windows)]
    assert_eq!(mock.restore_bios_auto_count(), 2);
    #[cfg(not(windows))]
    {
        let _ = rx;
        assert_eq!(mock.restore_bios_auto_count(), 1);
    }
}

#[test]
fn super_io_fan_controller_enforces_read_only_mode() {
    let default_ctrl = SuperIoFanController::default();
    assert!(default_ctrl.is_dry_run());
    assert!(!default_ctrl.can_write_verified());

    let err = default_ctrl.apply_pwm(1, 55).unwrap_err();
    assert!(
        matches!(err, ContractError::ReadOnlyMode(_)),
        "expected ReadOnlyMode, got {err:?}"
    );

    let dry_only = SuperIoFanController::new(true, true);
    assert!(matches!(
        dry_only.apply_pwm(1, 55),
        Err(ContractError::ReadOnlyMode(_))
    ));

    let unverified = SuperIoFanController::new(false, false);
    assert!(matches!(
        unverified.apply_pwm(1, 55),
        Err(ContractError::ReadOnlyMode(_))
    ));

    // Verified + non-dry-run still never touches 0x2E/0x4E without an attached signed driver.
    let verified_no_drv = SuperIoFanController::new(false, true);
    assert!(verified_no_drv.can_write_verified());
    assert!(matches!(
        verified_no_drv.apply_pwm(1, 55),
        Err(ContractError::Backend(_))
    ));

    default_ctrl.restore_bios_auto().unwrap();
    assert_eq!(default_ctrl.restore_count(), 1);
    assert!(default_ctrl.is_bios_auto_active());
}

#[test]
fn win_power_plan_list_plans_smoke_without_mutation() {
    let power = WinPowerPlan::new();
    let active_before = power.active_plan().unwrap();
    let plans = power.list_plans().unwrap();

    #[cfg(windows)]
    {
        assert!(!plans.is_empty(), "Windows host should report at least one power plan");
        let active_count = plans.iter().filter(|p| p.active).count();
        assert!(active_count <= 1);
        if let Some(ref before) = active_before {
            assert!(
                plans.iter().any(|p| p.guid == before.guid && p.active),
                "active plan should match list_plans()"
            );
        }
    }

    let active_after = power.active_plan().unwrap();
    assert_eq!(
        active_before.as_ref().map(|p| &p.guid),
        active_after.as_ref().map(|p| &p.guid),
        "smoke test must never mutate the active Windows power plan"
    );
}

#[test]
fn composite_sensor_backend_degrades_gracefully() {
    let mut backend = CompositeSensorBackend::new();
    let sample = backend
        .read_sensors()
        .expect("CompositeSensorBackend should never panic or fail on driverless hosts");
    assert!(matches!(
        backend.backend_kind(),
        BackendKind::SharedMemory | BackendKind::WmiLhm | BackendKind::PawnIo | BackendKind::Hybrid
    ));
    let _ = sample.status_note;
}

#[test]
fn mock_backend_scenarios_and_counters() {
    let mut mock = MockBackend::with_scenario(MockScenario::Normal);
    assert_eq!(mock.backend_kind(), BackendKind::Mock);
    let normal = mock.read_sensors().unwrap();
    assert_eq!(normal.cpu_temp_c, Some(52.0));

    mock.set_scenario(MockScenario::ThermalOverride);
    let hot = mock.read_sensors().unwrap();
    assert!(hot.cpu_temp_c.unwrap() >= 88.0);

    mock.set_scenario(MockScenario::StaleSensor);
    let stale = mock.read_sensors().unwrap();
    assert_eq!(stale.cpu_temp_c, None);

    mock.set_scenario(MockScenario::FailingSensor);
    assert!(matches!(
        mock.read_sensors(),
        Err(ContractError::SensorUnavailable(_))
    ));

    mock.set_scenario(MockScenario::SuspendResume);
    mock.set_suspended(true);
    assert!(matches!(
        mock.read_sensors(),
        Err(ContractError::SensorUnavailable(_))
    ));
    mock.reconnect().unwrap();
    assert_eq!(mock.read_sensors().unwrap().cpu_temp_c, Some(52.0));

    mock.apply_pwm(1, 65).unwrap();
    mock.apply_pwm(4, 70).unwrap();
    assert_eq!(mock.apply_pwm_calls(), vec![(1, 65), (4, 70)]);
}

#[test]
fn nct6687d_pure_decoders_and_ioctl_codecs() {
    // Temperature: (sbyte)msb + 0.5 * (lsb >> 7)
    assert_eq!(decode_nct6687_temp(0x48, 0x00), Some(72.0));
    assert_eq!(decode_nct6687_temp(0x48, 0x80), Some(72.5));
    assert_eq!(decode_nct6687_temp(0x32, 0x7F), Some(50.0));
    assert_eq!(decode_nct6687_temp(0xFA, 0x80), Some(-5.5));
    assert_eq!(decode_nct6687_temp(0x80, 0x00), None);
    assert_eq!(decode_nct6687_temp(0x7F, 0x80), None);

    // 16-bit big-endian RPM within 0..=15000
    assert_eq!(decode_nct6687_rpm(0x0A, 0x88), 2696);
    assert_eq!(decode_nct6687_rpm(0x00, 0x00), 0);
    assert_eq!(decode_nct6687_rpm(0xFF, 0xFF), 0);
    assert_eq!(decode_nct6687_rpm(0x40, 0x00), 0);

    // Duty % <-> raw PWM u8 (clamped >= 25%)
    assert_eq!(pct_to_pwm_u8(0), 64);
    assert_eq!(pct_to_pwm_u8(25), 64);
    assert_eq!(pct_to_pwm_u8(50), 128);
    assert_eq!(pct_to_pwm_u8(100), 255);
    assert_eq!(pwm_u8_to_pct(0), 0);
    assert_eq!(pwm_u8_to_pct(64), 25);
    assert_eq!(pwm_u8_to_pct(128), 50);
    assert_eq!(pwm_u8_to_pct(255), 100);

    // IOCTL_PIO_EXECUTE_FN payload codec
    let encoded = encode_execute_fn_input("ioctl_pio_outb", &[0x2E, 0x87]).unwrap();
    assert_eq!(encoded.len(), 32 + 16);
    assert_eq!(&encoded[..14], b"ioctl_pio_outb");
    assert!(encoded[14..32].iter().all(|&b| b == 0));
    assert_eq!(
        u64::from_le_bytes(encoded[32..40].try_into().unwrap()),
        0x2E
    );
    assert_eq!(
        u64::from_le_bytes(encoded[40..48].try_into().unwrap()),
        0x87
    );
    assert!(encode_execute_fn_input("this_function_name_is_far_too_long_for_32b", &[]).is_err());

    let decoded = decode_execute_fn_output(&0xD5u64.to_le_bytes(), 1).unwrap();
    assert_eq!(decoded, vec![0xD5]);
    assert!(decode_execute_fn_output(&[0u8; 4], 1).is_err());
}

#[test]
fn dmi_smbios_parser_and_board_chip_id_gating() {
    // Construct synthetic Windows RSMB blob containing Type 0 (4 bytes + "\0\0") then Type 2.
    let mut table = Vec::new();
    table.extend_from_slice(&[0u8, 4, 0, 0, 0, 0]); // Type 0 dummy + empty strings
    // Type 2 (Baseboard): len=8, handle=0x0002, mfg=1, product=2, version=3
    table.extend_from_slice(&[2u8, 8, 2, 0, 1, 2, 3, 0]);
    table.extend_from_slice(b"Micro-Star International Co., Ltd.\0");
    table.extend_from_slice(b"B560M-A PRO (MS-7D20)\0");
    table.extend_from_slice(b"1.0\0");
    table.push(0); // end of Type 2 strings

    let mut rsmb = vec![0u8; 8];
    rsmb[4..8].copy_from_slice(&(table.len() as u32).to_le_bytes());
    rsmb.extend_from_slice(&table);

    let dmi = parse_smbios_baseboard(&rsmb).expect("should parse Type 2 baseboard");
    assert_eq!(dmi.manufacturer, "Micro-Star International Co., Ltd.");
    assert_eq!(dmi.product, "B560M-A PRO (MS-7D20)");
    assert_eq!(dmi.version, "1.0");
    assert!(verify_board_identity(&dmi, NCT6687D_CHIP_ID));
    assert!(!verify_board_identity(&dmi, 0xD593));

    let wrong_board = DmiBoardInfo {
        manufacturer: "ASUSTeK COMPUTER INC.".to_string(),
        product: "PRIME Z790-P".to_string(),
        version: "Rev 1.xx".to_string(),
    };
    assert!(!verify_board_identity(&wrong_board, NCT6687D_CHIP_ID));
}

#[test]
fn pawnio_fan_controller_enforces_dmi_chip_channel_and_dry_run_gates() {
    let msi_dmi = DmiBoardInfo {
        manufacturer: "Micro-Star International Co., Ltd.".to_string(),
        product: "B560M-A PRO (MS-7D20)".to_string(),
        version: "1.0".to_string(),
    };
    let wrong_dmi = DmiBoardInfo {
        manufacturer: "Gigabyte".to_string(),
        product: "B550 AORUS".to_string(),
        version: "1.0".to_string(),
    };

    // 1. Wrong DMI refuses writes even if dry_run=false.
    let unverified_dmi_drv = Arc::new(Mutex::new(Nct6687dDriver::new_for_unit_test(
        wrong_dmi.clone(),
        NCT6687D_CHIP_ID,
        0x290,
    )));
    let ctrl_bad_dmi = SuperIoFanController::with_pawnio(false, unverified_dmi_drv);
    assert!(!ctrl_bad_dmi.can_write_verified());
    assert!(matches!(
        ctrl_bad_dmi.apply_pwm(0, 60),
        Err(ContractError::ReadOnlyMode(_))
    ));

    // 2. Wrong Chip ID refuses writes.
    let bad_chip_drv = Arc::new(Mutex::new(Nct6687dDriver::new_for_unit_test(
        msi_dmi.clone(),
        0xC333,
        0x290,
    )));
    let ctrl_bad_chip = SuperIoFanController::with_pawnio(false, bad_chip_drv);
    assert!(!ctrl_bad_chip.can_write_verified());
    assert!(matches!(
        ctrl_bad_chip.apply_pwm(0, 60),
        Err(ContractError::ReadOnlyMode(_))
    ));

    // 3. Verified board & chip, but channel 0 is unverified by default -> ReadOnlyMode.
    let verified_drv = Arc::new(Mutex::new(Nct6687dDriver::new_for_unit_test(
        msi_dmi.clone(),
        NCT6687D_CHIP_ID,
        0x290,
    )));
    let ctrl_unverified_ch = SuperIoFanController::with_pawnio(false, Arc::clone(&verified_drv));
    assert!(ctrl_unverified_ch.can_write_verified());
    assert!(matches!(
        ctrl_unverified_ch.apply_pwm(0, 60),
        Err(ContractError::ReadOnlyMode(_))
    ));

    // 4. Verified channel 0, but dry_run=true -> ReadOnlyMode.
    verified_drv
        .lock()
        .unwrap()
        .set_verified_channels([true, false, false, false, false, false, false, false]);
    let ctrl_dry = SuperIoFanController::with_pawnio(true, Arc::clone(&verified_drv));
    assert!(!ctrl_dry.can_write_verified());
    assert!(matches!(
        ctrl_dry.apply_pwm(0, 60),
        Err(ContractError::ReadOnlyMode(_))
    ));

    // 5. CompositeSensorBackend with unverified PawnIO degrades gracefully without panic.
    let unverified_sensor_drv = Arc::new(Mutex::new(Nct6687dDriver::new_for_unit_test(
        wrong_dmi,
        NCT6687D_CHIP_ID,
        0x290,
    )));
    let mut sensor = CompositeSensorBackend::with_shared_pawnio(unverified_sensor_drv);
    let sample = sensor
        .read_sensors()
        .expect("unverified/non-admin PawnIO must degrade smoothly");
    assert!(matches!(
        sensor.backend_kind(),
        BackendKind::SharedMemory | BackendKind::WmiLhm | BackendKind::Hybrid
    ));
    assert!(sample.status_note.is_some());
}

#[test]
fn conflicting_fan_writers_matcher_detects_known_processes_case_insensitively() {
    let running = [
        "System",
        "explorer.exe",
        "MSI_Central_Service.exe",
        "CC_Engine_x64.exe",
        "FanControl.exe",
        "LibreHardwareMonitor.exe",
        "msi_lite.exe",
    ];
    let conflicts = filter_conflicting_process_names(running);
    assert_eq!(
        conflicts,
        vec![
            "cc_engine_x64.exe",
            "fancontrol.exe",
            "librehardwaremonitor.exe",
            "msi_central_service.exe",
        ]
    );
    assert!(filter_conflicting_process_names(["explorer.exe", "msi_lite.exe"]).is_empty());
}
