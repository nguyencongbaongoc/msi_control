//! Safety, lifecycle, read-only enforcement, and hardware backend smoke tests for `msi-hw`.

use msi_contracts::{
    BackendKind, ContractError, FanBackend, PowerBackend, PowerEvent, SensorBackend,
};
use msi_hw::{
    CompositeSensorBackend, FanSafetyGuard, MockBackend, MockScenario, PowerBroadcastListener,
    SuperIoFanController, WinPowerPlan, PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND,
    PBT_APMSUSPEND,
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
