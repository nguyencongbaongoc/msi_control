use crate::config::{import_legacy_config, preset_curve, AppConfig};
use crate::curve::FanCurve;
use crate::safety::SafetyPolicy;
use crossbeam_channel::{bounded, never, select, unbounded, Receiver, SendError, Sender, TrySendError};
use msi_contracts::{
    CurveConfig, FanBackend, FanProfile, GpuBackend, PowerBackend, PowerEvent, PowerPlanInfo,
    SafetyState, SensorBackend, SensorSample, TelemetrySnapshot, UiCommand,
};
use std::path::{Path, PathBuf};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const SNAPSHOT_CHANNEL_CAP: usize = 4;
const MIN_POLL_INTERVAL_MS: u64 = 10;

/// Host CPU/RAM metrics sampled alongside hardware/GPU telemetry.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SystemMetrics {
    pub cpu_usage_pct: f32,
    pub ram_used_mb: u64,
    pub ram_total_mb: u64,
}

/// Abstracts host CPU/RAM sampling so `msi-core` remains decoupled from `msi-gpu`.
pub trait SystemSampler: Send {
    fn sample_system(&mut self) -> SystemMetrics;
}

impl<F> SystemSampler for F
where
    F: FnMut() -> (f32, u64, u64) + Send,
{
    fn sample_system(&mut self) -> SystemMetrics {
        let (cpu_usage_pct, ram_used_mb, ram_total_mb) = (self)();
        SystemMetrics {
            cpu_usage_pct,
            ram_used_mb,
            ram_total_mb,
        }
    }
}

/// Hardware backends and configuration handed to [`TelemetryScheduler::spawn`].
pub struct SchedulerConfig {
    pub sensor: Box<dyn SensorBackend>,
    pub gpu: Box<dyn GpuBackend>,
    pub fan: Box<dyn FanBackend>,
    pub power: Box<dyn PowerBackend>,
    pub system: Box<dyn SystemSampler>,
    pub app_config: AppConfig,
    pub config_path: Option<PathBuf>,
    pub initial_ui_visible: bool,
    pub on_snapshot: Option<Box<dyn Fn() + Send>>,
}

/// Handle to control a running [`TelemetryScheduler`] background thread.
pub struct SchedulerHandle {
    pub cmd_tx: Sender<UiCommand>,
    pub power_tx: Sender<PowerEvent>,
    pub snapshot_rx: Receiver<TelemetrySnapshot>,
    join_handle: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for SchedulerHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SchedulerHandle")
            .field("running", &self.join_handle.is_some())
            .finish()
    }
}

impl SchedulerHandle {
    /// Sends a [`UiCommand`] to the scheduler thread.
    pub fn send_command(&self, cmd: UiCommand) -> Result<(), SendError<UiCommand>> {
        self.cmd_tx.send(cmd)
    }

    /// Sends a [`PowerEvent`] (`Suspend` / `Resume`) to the scheduler thread.
    pub fn send_power_event(&self, event: PowerEvent) -> Result<(), SendError<PowerEvent>> {
        self.power_tx.send(event)
    }

    /// Requests clean shutdown (which restores BIOS auto fan control) and joins the thread.
    pub fn shutdown(mut self) {
        let _ = self.cmd_tx.send(UiCommand::Shutdown);
        if let Some(handle) = self.join_handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for SchedulerHandle {
    fn drop(&mut self) {
        if let Some(handle) = self.join_handle.take() {
            let _ = self.cmd_tx.send(UiCommand::Shutdown);
            let _ = handle.join();
        }
    }
}

/// Background telemetry and fan-control scheduler.
///
/// Uses `crossbeam_channel` timeouts (zero busy-wait), adapts polling cadence
/// between `polling.tray_ms` and `polling.ui_open_ms`, and publishes bounded
/// snapshots (`cap = 4`, dropping oldest when full) so the UI never blocks polling.
pub struct TelemetryScheduler;

impl TelemetryScheduler {
    /// Spawns the scheduler on a dedicated background thread and returns its [`SchedulerHandle`].
    pub fn spawn(mut cfg: SchedulerConfig) -> SchedulerHandle {
        let (cmd_tx, cmd_rx) = unbounded::<UiCommand>();
        let (power_tx, power_rx) = unbounded::<PowerEvent>();
        let (snapshot_tx, snapshot_rx) = bounded::<TelemetrySnapshot>(SNAPSHOT_CHANNEL_CAP);
        let eviction_rx = snapshot_rx.clone();

        let join_handle = thread::Builder::new()
            .name("msi-scheduler".to_string())
            .spawn(move || {
                Self::run_loop(
                    &mut cfg,
                    cmd_rx,
                    power_rx,
                    snapshot_tx,
                    eviction_rx,
                );
            })
            .expect("failed to spawn msi-scheduler thread");

        SchedulerHandle {
            cmd_tx,
            power_tx,
            snapshot_rx,
            join_handle: Some(join_handle),
        }
    }

    fn run_loop(
        cfg: &mut SchedulerConfig,
        cmd_rx: Receiver<UiCommand>,
        power_rx: Receiver<PowerEvent>,
        snapshot_tx: Sender<TelemetrySnapshot>,
        eviction_rx: Receiver<TelemetrySnapshot>,
    ) {
        let mut curve = FanCurve::new(cfg.app_config.curve.clone())
            .unwrap_or_else(|_| FanCurve::new(CurveConfig::default()).expect("default curve valid"));
        let mut safety = SafetyPolicy::new(cfg.app_config.polling.wake_grace_secs);
        let mut ui_visible = cfg.initial_ui_visible;
        let mut suspended = false;
        let mut power_channel_open = true;
        let never_power: Receiver<PowerEvent> = never();

        // Collect an immediate initial snapshot so Tray/UI have data right away.
        let initial_snap = Self::tick(cfg, &mut curve, &mut safety, None);
        Self::publish_snapshot(&snapshot_tx, &eviction_rx, &mut cfg.on_snapshot, initial_snap);
        let mut next_tick = Instant::now() + Self::current_interval(&cfg.app_config, ui_visible);

        loop {
            if suspended {
                let p_rx = if power_channel_open {
                    &power_rx
                } else {
                    &never_power
                };
                select! {
                    recv(cmd_rx) -> msg => match msg {
                        Ok(cmd) => {
                            let (should_exit, note, immediate_tick) =
                                Self::handle_command(cmd, cfg, &mut curve, &mut safety, &mut ui_visible);
                            if should_exit {
                                break;
                            }
                            if immediate_tick && !suspended {
                                let snap = Self::tick(cfg, &mut curve, &mut safety, note);
                                Self::publish_snapshot(&snapshot_tx, &eviction_rx, &mut cfg.on_snapshot, snap);
                                next_tick = Instant::now() + Self::current_interval(&cfg.app_config, ui_visible);
                            }
                        }
                        Err(_) => {
                            let _ = cfg.fan.restore_bios_auto();
                            break;
                        }
                    },
                    recv(p_rx) -> ev => match ev {
                        Ok(event) => {
                            let resumed = Self::handle_power_event(event, cfg, &mut safety, &mut suspended);
                            if resumed {
                                let snap = Self::tick(cfg, &mut curve, &mut safety, Some("System resumed".to_string()));
                                Self::publish_snapshot(&snapshot_tx, &eviction_rx, &mut cfg.on_snapshot, snap);
                                next_tick = Instant::now() + Self::current_interval(&cfg.app_config, ui_visible);
                            }
                        }
                        Err(_) => {
                            power_channel_open = false;
                        }
                    }
                }
                continue;
            }

            let timeout = next_tick.saturating_duration_since(Instant::now());
            let p_rx = if power_channel_open {
                &power_rx
            } else {
                &never_power
            };

            select! {
                recv(cmd_rx) -> msg => match msg {
                    Ok(cmd) => {
                        let (should_exit, note, immediate_tick) =
                            Self::handle_command(cmd, cfg, &mut curve, &mut safety, &mut ui_visible);
                        if should_exit {
                            break;
                        }
                        if immediate_tick && !suspended {
                            let snap = Self::tick(cfg, &mut curve, &mut safety, note);
                            Self::publish_snapshot(&snapshot_tx, &eviction_rx, &mut cfg.on_snapshot, snap);
                            next_tick = Instant::now() + Self::current_interval(&cfg.app_config, ui_visible);
                        }
                    }
                    Err(_) => {
                        let _ = cfg.fan.restore_bios_auto();
                        break;
                    }
                },
                recv(p_rx) -> ev => match ev {
                    Ok(event) => {
                        let resumed = Self::handle_power_event(event, cfg, &mut safety, &mut suspended);
                        if resumed {
                            let snap = Self::tick(cfg, &mut curve, &mut safety, Some("System resumed".to_string()));
                            Self::publish_snapshot(&snapshot_tx, &eviction_rx, &mut cfg.on_snapshot, snap);
                            next_tick = Instant::now() + Self::current_interval(&cfg.app_config, ui_visible);
                        }
                    }
                    Err(_) => {
                        power_channel_open = false;
                    }
                },
                default(timeout) => {
                    let snap = Self::tick(cfg, &mut curve, &mut safety, None);
                    Self::publish_snapshot(&snapshot_tx, &eviction_rx, &mut cfg.on_snapshot, snap);
                    next_tick = Instant::now() + Self::current_interval(&cfg.app_config, ui_visible);
                }
            }
        }
    }

    fn current_interval(app_config: &AppConfig, ui_visible: bool) -> Duration {
        let ms = if ui_visible {
            app_config.polling.ui_open_ms
        } else {
            app_config.polling.tray_ms
        };
        Duration::from_millis(ms.max(MIN_POLL_INTERVAL_MS))
    }

    fn publish_snapshot(
        tx: &Sender<TelemetrySnapshot>,
        eviction_rx: &Receiver<TelemetrySnapshot>,
        on_snapshot: &mut Option<Box<dyn Fn() + Send>>,
        snapshot: TelemetrySnapshot,
    ) {
        if let Err(TrySendError::Full(snap)) = tx.try_send(snapshot) {
            let _ = eviction_rx.try_recv();
            let _ = tx.try_send(snap);
        }
        if let Some(cb) = on_snapshot.as_mut() {
            cb();
        }
    }

    fn handle_power_event(
        event: PowerEvent,
        cfg: &mut SchedulerConfig,
        safety: &mut SafetyPolicy,
        suspended: &mut bool,
    ) -> bool {
        let now = Instant::now();
        match event {
            PowerEvent::Suspend => {
                *suspended = true;
                safety.on_power_event(PowerEvent::Suspend, now);
                if let Err(err) = cfg.fan.restore_bios_auto() {
                    tracing::warn!("restore_bios_auto on suspend failed: {err}");
                }
                tracing::info!("Scheduler paused polling on system suspend");
                false
            }
            PowerEvent::Resume => {
                *suspended = false;
                safety.on_power_event(PowerEvent::Resume, now);
                if let Err(err) = cfg.sensor.reconnect() {
                    tracing::warn!("sensor reconnect on resume failed: {err}");
                }
                if let Err(err) = cfg.gpu.reconnect() {
                    tracing::warn!("gpu reconnect on resume failed: {err}");
                }
                tracing::info!("Scheduler resumed polling after system resume");
                true
            }
        }
    }

    fn handle_command(
        cmd: UiCommand,
        cfg: &mut SchedulerConfig,
        curve: &mut FanCurve,
        safety: &mut SafetyPolicy,
        ui_visible: &mut bool,
    ) -> (bool, Option<String>, bool) {
        match cmd {
            UiCommand::SetProfile(profile) => {
                cfg.app_config.active_profile = profile;
                if profile == FanProfile::BiosAuto {
                    curve.reset();
                    if let Err(err) = cfg.fan.restore_bios_auto() {
                        tracing::warn!("restore_bios_auto on SetProfile(BiosAuto) failed: {err}");
                    }
                } else if profile != FanProfile::Custom {
                    let preset = preset_curve(profile);
                    if curve.update_config(preset.clone()).is_ok() {
                        cfg.app_config.curve = preset;
                    }
                }
                Self::persist_config(cfg);
                (false, Some(format!("Profile set to {profile}")), true)
            }
            UiCommand::UpdateCurve(new_curve) => match curve.update_config(new_curve.clone()) {
                Ok(()) => {
                    cfg.app_config.curve = new_curve;
                    cfg.app_config.active_profile = FanProfile::Custom;
                    Self::persist_config(cfg);
                    (false, Some("Curve updated".to_string()), true)
                }
                Err(err) => {
                    tracing::warn!("Rejected invalid curve update: {err}");
                    (false, Some(format!("Invalid curve: {err}")), true)
                }
            },
            UiCommand::UpdatePolling(mut polling) => {
                polling.tray_ms = polling.tray_ms.max(MIN_POLL_INTERVAL_MS);
                polling.ui_open_ms = polling.ui_open_ms.max(MIN_POLL_INTERVAL_MS);
                cfg.app_config.polling = polling;
                safety.set_wake_grace_secs(polling.wake_grace_secs);
                Self::persist_config(cfg);
                (false, Some("Polling config updated".to_string()), true)
            }
            UiCommand::UpdateUiSettings(ui_settings) => {
                cfg.app_config.ui = ui_settings;
                Self::persist_config(cfg);
                (false, Some("UI settings updated".to_string()), true)
            }
            UiCommand::SetPowerPlan(guid) => {
                let note = match cfg.power.set_active_plan(&guid) {
                    Ok(()) => {
                        cfg.app_config.active_power_plan_guid = Some(guid);
                        Self::persist_config(cfg);
                        Some("Power plan updated".to_string())
                    }
                    Err(err) => {
                        tracing::warn!("Failed to set power plan {guid}: {err}");
                        Some(format!("Power plan error: {err}"))
                    }
                };
                (false, note, true)
            }
            UiCommand::RestoreBiosAuto => {
                cfg.app_config.active_profile = FanProfile::BiosAuto;
                curve.reset();
                let note = match cfg.fan.restore_bios_auto() {
                    Ok(()) => Some("Restored BIOS Auto fan control".to_string()),
                    Err(err) => {
                        tracing::warn!("restore_bios_auto failed: {err}");
                        Some(format!("BIOS Auto restore error: {err}"))
                    }
                };
                Self::persist_config(cfg);
                (false, note, true)
            }
            UiCommand::ImportConfigPath(path_str) => {
                let note = match import_legacy_config(Path::new(&path_str)) {
                    Ok(imported) => {
                        if let Err(err) = curve.update_config(imported.clone()) {
                            Some(format!("Imported curve invalid: {err}"))
                        } else {
                            cfg.app_config.curve = imported;
                            cfg.app_config.active_profile = FanProfile::Custom;
                            Self::persist_config(cfg);
                            Some("Imported legacy curve".to_string())
                        }
                    }
                    Err(err) => {
                        tracing::warn!("Legacy config import failed for {path_str}: {err}");
                        Some(format!("Import failed: {err}"))
                    }
                };
                (false, note, true)
            }
            UiCommand::SetUiVisible(visible) => {
                *ui_visible = visible;
                (false, None, visible)
            }
            UiCommand::Shutdown => {
                if let Err(err) = cfg.fan.restore_bios_auto() {
                    tracing::warn!("restore_bios_auto on shutdown failed: {err}");
                }
                Self::persist_config(cfg);
                (true, None, false)
            }
        }
    }

    fn persist_config(cfg: &SchedulerConfig) {
        if let Some(path) = cfg.config_path.as_deref() {
            if let Err(err) = cfg.app_config.save_to_path(path) {
                tracing::warn!("Failed to save config to {}: {err}", path.display());
            }
        }
    }

    fn tick(
        cfg: &mut SchedulerConfig,
        curve: &mut FanCurve,
        safety: &mut SafetyPolicy,
        override_note: Option<String>,
    ) -> TelemetrySnapshot {
        let now = Instant::now();
        let (sample, sensor_err_note) = match cfg.sensor.read_sensors() {
            Ok(sample) => (sample, None),
            Err(err) => {
                tracing::debug!("Sensor read unavailable: {err}");
                (SensorSample::default(), Some(err.to_string()))
            }
        };

        let mut gpu = cfg.gpu.read_gpu();
        if let (Some(ref mut gpu_metrics), Some(rpm)) = (&mut gpu, sample.gpu_fan_rpm) {
            if gpu_metrics.fan_rpm.is_none() {
                gpu_metrics.fan_rpm = Some(rpm);
            }
        }
        let sys = cfg.system.sample_system();
        let active_power_plan = cfg.power.active_plan().ok().flatten();
        let fan_write_enabled = !cfg.fan.is_dry_run() && cfg.fan.can_write_verified();
        let board_verified = cfg.fan.can_write_verified();

        let requested_duty = match cfg.app_config.active_profile {
            FanProfile::BiosAuto => None,
            _ => sample
                .cpu_temp_c
                .filter(|t| t.is_finite())
                .map(|temp| curve.evaluate(temp, now)),
        };

        let decision = safety.evaluate(
            sample.cpu_temp_c,
            requested_duty,
            cfg.app_config.curve.safety_floor_pct,
            fan_write_enabled,
            now,
        );

        let mut fan_err_note = None;
        if fan_write_enabled {
            let should_write = cfg.app_config.active_profile != FanProfile::BiosAuto
                || matches!(
                    decision.state,
                    SafetyState::ThermalOverride | SafetyState::StaleFallback
                );
            if should_write {
                if let Some(duty) = decision.target_duty_pct {
                    if let Err(err) = cfg.fan.apply_pwm(cfg.app_config.fan_channel, duty) {
                        tracing::warn!("Fan apply_pwm failed: {err}");
                        fan_err_note = Some(err.to_string());
                    }
                }
            }
        }

        let status_note = override_note
            .or(fan_err_note)
            .or(sample.status_note)
            .or(sensor_err_note);

        TelemetrySnapshot {
            timestamp_unix_ms: unix_timestamp_ms(),
            cpu_temp_c: sample.cpu_temp_c,
            mobo_temp_c: sample.mobo_temp_c,
            cpu_usage_pct: sys.cpu_usage_pct,
            ram_used_mb: sys.ram_used_mb,
            ram_total_mb: sys.ram_total_mb,
            fan_rpm: sample.fan_rpm,
            gpu,
            active_power_plan,
            backend_kind: cfg.sensor.backend_kind(),
            stale_ticks: decision.stale_ticks,
            safety_state: decision.state,
            active_profile: cfg.app_config.active_profile,
            target_duty_pct: decision.target_duty_pct,
            fan_write_enabled,
            board_verified,
            super_io_chip: sample.super_io_chip,
            conflict_apps: Vec::new(),
            pawnio_ready: false,
            is_admin: false,
            status_note,
        }
    }
}

/// Collects a single [`TelemetrySnapshot`] synchronously without spawning a thread
/// or writing fan PWM (ideal for `--dump-sensors` CLI output).
pub fn collect_once(
    sensor: &mut dyn SensorBackend,
    gpu: &mut dyn GpuBackend,
    power: &dyn PowerBackend,
    fan: &dyn FanBackend,
    system: &mut dyn SystemSampler,
    config: &AppConfig,
) -> TelemetrySnapshot {
    let now = Instant::now();
    let (sample, sensor_err_note) = match sensor.read_sensors() {
        Ok(s) => (s, None),
        Err(err) => (SensorSample::default(), Some(err.to_string())),
    };

    let mut gpu_metrics = gpu.read_gpu();
    if let (Some(ref mut g), Some(rpm)) = (&mut gpu_metrics, sample.gpu_fan_rpm) {
        if g.fan_rpm.is_none() {
            g.fan_rpm = Some(rpm);
        }
    }
    let sys = system.sample_system();
    let active_power_plan: Option<PowerPlanInfo> = power.active_plan().ok().flatten();
    let fan_write_enabled = !fan.is_dry_run() && fan.can_write_verified();
    let board_verified = fan.can_write_verified();

    let requested_duty = match config.active_profile {
        FanProfile::BiosAuto => None,
        _ => sample.cpu_temp_c.filter(|t| t.is_finite()).map(|temp| {
            FanCurve::new(config.curve.clone())
                .map(|c| c.interpolate(temp))
                .unwrap_or(100)
        }),
    };

    let mut safety = SafetyPolicy::new(config.polling.wake_grace_secs);
    let decision = safety.evaluate(
        sample.cpu_temp_c,
        requested_duty,
        config.curve.safety_floor_pct,
        fan_write_enabled,
        now,
    );

    TelemetrySnapshot {
        timestamp_unix_ms: unix_timestamp_ms(),
        cpu_temp_c: sample.cpu_temp_c,
        mobo_temp_c: sample.mobo_temp_c,
        cpu_usage_pct: sys.cpu_usage_pct,
        ram_used_mb: sys.ram_used_mb,
        ram_total_mb: sys.ram_total_mb,
        fan_rpm: sample.fan_rpm,
        gpu: gpu_metrics,
        active_power_plan,
        backend_kind: sensor.backend_kind(),
        stale_ticks: decision.stale_ticks,
        safety_state: decision.state,
        active_profile: config.active_profile,
        target_duty_pct: decision.target_duty_pct,
        fan_write_enabled,
        board_verified,
        super_io_chip: sample.super_io_chip,
        conflict_apps: Vec::new(),
        pawnio_ready: false,
        is_admin: false,
        status_note: sample.status_note.or(sensor_err_note),
    }
}

fn unix_timestamp_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
