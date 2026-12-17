//! Mock hardware backend for deterministic safety, scheduler, and UI testing.

use msi_contracts::{
    BackendKind, ContractError, FanBackend, FanReading, FanSource, PowerBackend, PowerPlanInfo,
    SensorBackend, SensorSample,
};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// Controllable scenario for `MockBackend`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MockScenario {
    /// Normal desktop idle/load temperatures (~52°C CPU, ~38°C mobo) and fan RPMs.
    Normal,
    /// Over-temperature condition (>= 88°C CPU) to exercise thermal override.
    ThermalOverride,
    /// Returns a sample with `cpu_temp_c: None` (stale/absent reading).
    StaleSensor,
    /// Returns `ContractError::SensorUnavailable` (hardware/driver read error).
    FailingSensor,
    /// Emulates Suspend/Resume cycle; fails reads while suspended until `reconnect()`.
    SuspendResume,
}

#[derive(Debug)]
struct MockState {
    scenario: MockScenario,
    custom_sample: Option<SensorSample>,
    apply_pwm_calls: Vec<(u8, u8)>,
    plans: Vec<PowerPlanInfo>,
    active_guid: String,
}

#[derive(Debug)]
struct MockInner {
    state: Mutex<MockState>,
    dry_run: AtomicBool,
    verified_board: AtomicBool,
    suspended: AtomicBool,
    restore_bios_auto_count: AtomicUsize,
}

/// Thread-safe, cloneable mock implementing `SensorBackend`, `FanBackend`, and `PowerBackend`.
#[derive(Debug, Clone)]
pub struct MockBackend {
    inner: Arc<MockInner>,
}

impl Default for MockBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl MockBackend {
    /// Creates a `MockBackend` in `MockScenario::Normal` with fan writes permitted.
    pub fn new() -> Self {
        Self::with_scenario(MockScenario::Normal)
    }

    /// Creates a `MockBackend` configured for a specific `MockScenario`.
    pub fn with_scenario(scenario: MockScenario) -> Self {
        let plans = vec![
            PowerPlanInfo {
                guid: "381b4222-f694-41f0-9685-ff5bb260df2e".to_string(),
                name: "Balanced".to_string(),
                active: true,
            },
            PowerPlanInfo {
                guid: "8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c".to_string(),
                name: "High performance".to_string(),
                active: false,
            },
            PowerPlanInfo {
                guid: "a1841308-3541-4fab-bc81-f71556f20b4a".to_string(),
                name: "Power saver".to_string(),
                active: false,
            },
        ];
        Self {
            inner: Arc::new(MockInner {
                state: Mutex::new(MockState {
                    scenario,
                    custom_sample: None,
                    apply_pwm_calls: Vec::new(),
                    plans,
                    active_guid: "381b4222-f694-41f0-9685-ff5bb260df2e".to_string(),
                }),
                dry_run: AtomicBool::new(false),
                verified_board: AtomicBool::new(true),
                suspended: AtomicBool::new(false),
                restore_bios_auto_count: AtomicUsize::new(0),
            }),
        }
    }

    pub fn set_scenario(&self, scenario: MockScenario) {
        if let Ok(mut guard) = self.inner.state.lock() {
            guard.scenario = scenario;
        }
    }

    pub fn scenario(&self) -> MockScenario {
        self.inner
            .state
            .lock()
            .map(|g| g.scenario)
            .unwrap_or(MockScenario::Normal)
    }

    pub fn set_custom_sample(&self, sample: Option<SensorSample>) {
        if let Ok(mut guard) = self.inner.state.lock() {
            guard.custom_sample = sample;
        }
    }

    pub fn set_suspended(&self, suspended: bool) {
        self.inner.suspended.store(suspended, Ordering::SeqCst);
    }

    pub fn is_suspended(&self) -> bool {
        self.inner.suspended.load(Ordering::SeqCst)
    }

    pub fn set_dry_run(&self, dry_run: bool) {
        self.inner.dry_run.store(dry_run, Ordering::SeqCst);
    }

    pub fn set_verified_board(&self, verified: bool) {
        self.inner.verified_board.store(verified, Ordering::SeqCst);
    }

    /// Number of times `restore_bios_auto` has been invoked on this backend.
    pub fn restore_bios_auto_count(&self) -> usize {
        self.inner.restore_bios_auto_count.load(Ordering::SeqCst)
    }

    /// Recorded `(channel, duty_pct)` calls accepted by `apply_pwm`.
    pub fn apply_pwm_calls(&self) -> Vec<(u8, u8)> {
        self.inner
            .state
            .lock()
            .map(|g| g.apply_pwm_calls.clone())
            .unwrap_or_default()
    }

    pub fn active_plan_guid(&self) -> Option<String> {
        self.inner
            .state
            .lock()
            .ok()
            .map(|g| g.active_guid.clone())
    }
}

impl SensorBackend for MockBackend {
    fn backend_kind(&self) -> BackendKind {
        BackendKind::Mock
    }

    fn read_sensors(&mut self) -> Result<SensorSample, ContractError> {
        if self.inner.suspended.load(Ordering::SeqCst) {
            return Err(ContractError::SensorUnavailable(
                "mock system is suspended".to_string(),
            ));
        }

        let guard = self
            .inner
            .state
            .lock()
            .map_err(|_| ContractError::Backend("mock mutex poisoned".to_string()))?;

        if let Some(custom) = &guard.custom_sample {
            return Ok(custom.clone());
        }

        match guard.scenario {
            MockScenario::Normal | MockScenario::SuspendResume => Ok(SensorSample {
                cpu_temp_c: Some(52.0),
                mobo_temp_c: Some(38.0),
                fan_rpm: vec![
                    FanReading {
                        channel: 1,
                        label: "CPU_FAN1".to_string(),
                        rpm: 1180,
                        duty_pct: Some(45),
                        source: FanSource::Motherboard,
                        verified_pwm: false,
                    },
                    FanReading {
                        channel: 4,
                        label: "SYS_FAN1".to_string(),
                        rpm: 940,
                        duty_pct: Some(40),
                        source: FanSource::Motherboard,
                        verified_pwm: false,
                    },
                ],
                gpu_fan_rpm: None,
                super_io_chip: Some("Mock Super I/O".to_string()),
                status_note: Some("mock normal".to_string()),
            }),
            MockScenario::ThermalOverride => Ok(SensorSample {
                cpu_temp_c: Some(90.0),
                mobo_temp_c: Some(54.0),
                fan_rpm: vec![
                    FanReading {
                        channel: 1,
                        label: "CPU_FAN1".to_string(),
                        rpm: 2100,
                        duty_pct: Some(100),
                        source: FanSource::Motherboard,
                        verified_pwm: false,
                    },
                ],
                gpu_fan_rpm: None,
                super_io_chip: Some("Mock Super I/O".to_string()),
                status_note: Some("mock thermal >= 88C".to_string()),
            }),
            MockScenario::StaleSensor => Ok(SensorSample {
                cpu_temp_c: None,
                mobo_temp_c: Some(38.0),
                fan_rpm: Vec::new(),
                gpu_fan_rpm: None,
                super_io_chip: None,
                status_note: Some("mock stale CPU sensor".to_string()),
            }),
            MockScenario::FailingSensor => Err(ContractError::SensorUnavailable(
                "mock failing sensor".to_string(),
            )),
        }
    }

    fn reconnect(&mut self) -> Result<(), ContractError> {
        self.inner.suspended.store(false, Ordering::SeqCst);
        Ok(())
    }
}

impl FanBackend for MockBackend {
    fn is_dry_run(&self) -> bool {
        self.inner.dry_run.load(Ordering::SeqCst)
    }

    fn can_write_verified(&self) -> bool {
        !self.is_dry_run() && self.inner.verified_board.load(Ordering::SeqCst)
    }

    fn apply_pwm(&self, channel: u8, duty_pct: u8) -> Result<(), ContractError> {
        if duty_pct > 100 {
            return Err(ContractError::InvalidConfig(format!(
                "duty_pct {duty_pct} exceeds 100%"
            )));
        }
        if !self.can_write_verified() {
            return Err(ContractError::ReadOnlyMode(
                "mock fan backend is read-only/dry-run".to_string(),
            ));
        }
        let mut guard = self
            .inner
            .state
            .lock()
            .map_err(|_| ContractError::Backend("mock mutex poisoned".to_string()))?;
        guard.apply_pwm_calls.push((channel, duty_pct));
        Ok(())
    }

    fn restore_bios_auto(&self) -> Result<(), ContractError> {
        self.inner
            .restore_bios_auto_count
            .fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

impl PowerBackend for MockBackend {
    fn list_plans(&self) -> Result<Vec<PowerPlanInfo>, ContractError> {
        let guard = self
            .inner
            .state
            .lock()
            .map_err(|_| ContractError::Backend("mock mutex poisoned".to_string()))?;
        Ok(guard.plans.clone())
    }

    fn active_plan(&self) -> Result<Option<PowerPlanInfo>, ContractError> {
        let guard = self
            .inner
            .state
            .lock()
            .map_err(|_| ContractError::Backend("mock mutex poisoned".to_string()))?;
        Ok(guard.plans.iter().find(|p| p.active).cloned())
    }

    fn set_active_plan(&self, guid: &str) -> Result<(), ContractError> {
        let mut guard = self
            .inner
            .state
            .lock()
            .map_err(|_| ContractError::Backend("mock mutex poisoned".to_string()))?;
        let target = guid.trim().to_ascii_lowercase();
        if !guard
            .plans
            .iter()
            .any(|p| p.guid.to_ascii_lowercase() == target)
        {
            return Err(ContractError::InvalidConfig(format!(
                "unknown power plan guid: {guid}"
            )));
        }
        for p in &mut guard.plans {
            p.active = p.guid.to_ascii_lowercase() == target;
        }
        guard.active_guid = target;
        Ok(())
    }
}
