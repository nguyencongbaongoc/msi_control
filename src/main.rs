#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod cli;
mod ipc_server;

use cli::{help_text, parse_args, CliOptions, RunMode};
use ipc_server::{default_log_dir, IpcServerHandle, SharedRuntimeState};
use msi_contracts::{FanBackend, PowerBackend, PowerEvent, UiCommand};
use msi_core::{
    collect_once, default_config_path, import_legacy_config, AppConfig, SchedulerConfig,
    TelemetryScheduler,
};
use msi_gpu::{NvmlGpuBackend, SystemMonitor};
use msi_hw::{
    detect_conflicting_fan_writers, dump_raw_hwinfo, is_current_process_admin,
    probe_pawnio_availability, run_pawnio_read_stability, run_pwm_channel_probe,
    CompositeSensorBackend, FanSafetyGuard, Nct6687dDriver, PowerBroadcastListener,
    SuperIoFanController, WinPowerPlan,
};
use msi_ui::{run_egui_capture, run_egui_window, run_tray_loop, tray_channel};
use std::io::{BufRead, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::EnvFilter;

const IPC_ADDR_ENV: &str = "MSI_LITE_IPC_ADDR";
const IPC_TOKEN_ENV: &str = "MSI_LITE_IPC_TOKEN";

#[cfg(windows)]
struct SingleInstanceMutex {
    handle: windows::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
impl SingleInstanceMutex {
    fn acquire_once() -> Result<Option<Self>, String> {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
        use windows::Win32::System::Threading::CreateMutexW;

        let name: Vec<u16> = OsStr::new("Local\\MsiLiteSingleInstance")
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        // SAFETY: `name` is null-terminated UTF-16 and lives across `CreateMutexW`.
        let handle = unsafe {
            CreateMutexW(None, false, PCWSTR(name.as_ptr()))
                .map_err(|e| format!("CreateMutexW failed: {e}"))?
        };

        // SAFETY: Reads the thread-local Win32 error set immediately by `CreateMutexW`.
        let err = unsafe { GetLastError() };
        if err == ERROR_ALREADY_EXISTS {
            // SAFETY: Releases duplicate handle returned by CreateMutexW before exiting.
            unsafe {
                let _ = CloseHandle(handle);
            }
            return Ok(None);
        }

        Ok(Some(Self { handle }))
    }

    fn acquire_with_retry(max_wait: Duration) -> Result<Option<Self>, String> {
        let deadline = std::time::Instant::now() + max_wait;
        loop {
            match Self::acquire_once()? {
                Some(m) => return Ok(Some(m)),
                None => {
                    if std::time::Instant::now() >= deadline {
                        return Ok(None);
                    }
                    std::thread::sleep(Duration::from_millis(150));
                }
            }
        }
    }
}

#[cfg(windows)]
impl Drop for SingleInstanceMutex {
    fn drop(&mut self) {
        // SAFETY: `self.handle` is a valid mutex handle owned by this guard.
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.handle);
        }
    }
}

#[cfg(windows)]
fn attach_parent_console_if_needed() {
    use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
    // SAFETY: Attaches to parent console when invoked from pwsh/cmd under `windows_subsystem = "windows"`.
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

#[cfg(not(windows))]
fn attach_parent_console_if_needed() {}

fn init_logging() -> Option<WorkerGuard> {
    let log_dir = default_log_dir();
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));

    if std::fs::create_dir_all(&log_dir).is_ok() {
        let file_appender = tracing_appender::rolling::daily(&log_dir, "msi_lite.log");
        let (non_blocking, guard) = tracing_appender::non_blocking(file_appender);
        let _ = tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_writer(non_blocking)
            .with_ansi(false)
            .try_init();
        Some(guard)
    } else {
        let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
        None
    }
}

fn load_config_with_override(opts: &CliOptions) -> (AppConfig, std::path::PathBuf) {
    let cfg_path = default_config_path();
    let mut cfg = AppConfig::load_or_default(&cfg_path).unwrap_or_else(|err| {
        tracing::warn!(%err, "Failed to load config.toml; falling back to defaults");
        AppConfig::default()
    });
    if let Some(profile) = opts.profile_override {
        cfg.active_profile = profile;
    }
    (cfg, cfg_path)
}

/// Verified active motherboard fan channels on MSI B560M-A PRO (MS-7D20 rev 1.0, NCT6687D):
/// ch0 (`CPU_FAN1`) passed monotonic 45/65/80% + BIOS Auto restore verification; ch1..ch7 stay Read-Only.
const MS7D20_VERIFIED_CHANNELS: [bool; 8] = [true, false, false, false, false, false, false, false];

fn build_backends(opts: &CliOptions) -> (CompositeSensorBackend, Arc<SuperIoFanController>) {
    let sensor = CompositeSensorBackend::new();
    let conflicts = detect_conflicting_fan_writers();
    let fan = match sensor.pawnio_driver() {
        Some(drv) => {
            let mut board_ok = false;
            if let Ok(mut guard) = drv.lock() {
                if guard.is_verified() {
                    guard.set_verified_channels(MS7D20_VERIFIED_CHANNELS);
                    board_ok = true;
                }
            }
            let verified_board = board_ok && conflicts.is_empty();
            if opts.enable_fan_write && !conflicts.is_empty() {
                tracing::warn!(
                    conflicts = ?conflicts,
                    "Requested --enable-fan-write, but conflicting fan writers are active; staying safely in Read-Only mode"
                );
            }
            Arc::new(SuperIoFanController::with_pawnio_verified(
                opts.dry_run,
                verified_board,
                Arc::clone(drv),
            ))
        }
        None => Arc::new(SuperIoFanController::new(opts.dry_run, false)),
    };
    if opts.enable_fan_write && !fan.can_write_verified() {
        tracing::warn!(
            "Requested --enable-fan-write, but verified PawnIO NCT6687D backend is unavailable; staying safely in Read-Only mode"
        );
    }
    (sensor, fan)
}

fn enrich_snapshot_host_flags(snap: &mut msi_contracts::TelemetrySnapshot, check_conflicts: bool) {
    snap.is_admin = is_current_process_admin();
    snap.pawnio_ready = probe_pawnio_availability().device_accessible;
    if check_conflicts {
        snap.conflict_apps = detect_conflicting_fan_writers();
    }
}

fn run_dump_sensors(opts: &CliOptions) -> i32 {
    let (cfg, _) = load_config_with_override(opts);
    let (mut sensor, fan) = build_backends(opts);
    let mut gpu = NvmlGpuBackend::new();
    let power = WinPowerPlan::new();
    let mut sys = SystemMonitor::new();
    let mut sampler = move || sys.sample();

    let mut snapshot = collect_once(&mut sensor, &mut gpu, &power, fan.as_ref(), &mut sampler, &cfg);
    enrich_snapshot_host_flags(&mut snapshot, true);
    match serde_json::to_string_pretty(&snapshot) {
        Ok(json) => {
            println!("{json}");
            let _ = std::io::stdout().flush();
            0
        }
        Err(err) => {
            eprintln!("Failed to serialize telemetry snapshot: {err}");
            1
        }
    }
}

fn run_pawnio_read_test_cmd(secs: u64) -> i32 {
    match run_pawnio_read_stability(secs) {
        Ok(summary) => {
            println!("{summary}");
            let _ = std::io::stdout().flush();
            0
        }
        Err(err) => {
            eprintln!("PawnIO read stability test failed: {err}");
            1
        }
    }
}

fn run_pwm_channel_probe_cmd() -> i32 {
    let conflicts = detect_conflicting_fan_writers();
    if !conflicts.is_empty() {
        eprintln!(
            "Refusing --pwm-channel-probe while conflicting fan controllers are running: {}",
            conflicts.join(", ")
        );
        return 1;
    }

    let mut drv = match Nct6687dDriver::open() {
        Ok(d) => d,
        Err(err) => {
            eprintln!("Failed to open Nct6687dDriver via PawnIO: {err}");
            return 1;
        }
    };

    match run_pwm_channel_probe(&mut drv) {
        Ok(report) => {
            println!("{report}");
            let _ = std::io::stdout().flush();
            0
        }
        Err(err) => {
            eprintln!("PWM channel probe failed (BIOS Auto restore attempted): {err}");
            1
        }
    }
}

fn run_pwm_failsafe_probe_cmd() -> i32 {
    let conflicts = detect_conflicting_fan_writers();
    if !conflicts.is_empty() {
        eprintln!(
            "Refusing --pwm-failsafe-probe while conflicting fan controllers are running: {}",
            conflicts.join(", ")
        );
        return 1;
    }

    let drv = match Nct6687dDriver::open() {
        Ok(mut d) => {
            d.set_verified_channels(MS7D20_VERIFIED_CHANNELS);
            Arc::new(Mutex::new(d))
        }
        Err(err) => {
            eprintln!("Failed to open Nct6687dDriver via PawnIO: {err}");
            return 1;
        }
    };

    let fan = Arc::new(SuperIoFanController::with_pawnio_verified(
        false,
        true,
        Arc::clone(&drv),
    ));
    let fan_dyn: Arc<dyn FanBackend> = fan.clone();
    let guard = FanSafetyGuard::new(fan_dyn);

    let before = drv
        .lock()
        .ok()
        .and_then(|mut d| d.read_sensors().ok())
        .and_then(|s| s.fan_rpm.into_iter().next());

    if let Err(err) = fan.apply_pwm(0, 75) {
        eprintln!("Failed to apply 75% manual PWM on ch0: {err}");
        return 1;
    }
    std::thread::sleep(Duration::from_secs(5));

    let at_75 = drv
        .lock()
        .ok()
        .and_then(|mut d| d.read_sensors().ok())
        .and_then(|s| s.fan_rpm.into_iter().next());
    let mode_at_75 = drv
        .lock()
        .ok()
        .and_then(|mut d| d.read_ec_byte(0xA00).ok())
        .unwrap_or(0xFF);

    // Exercise FanSafetyGuard Drop + reconnect() path cleanly.
    drop(guard);
    std::thread::sleep(Duration::from_secs(5));

    let after_restore = drv
        .lock()
        .ok()
        .and_then(|mut d| d.read_sensors().ok())
        .and_then(|s| s.fan_rpm.into_iter().next());
    let mode_restored = drv
        .lock()
        .ok()
        .and_then(|mut d| d.read_ec_byte(0xA00).ok())
        .unwrap_or(0xFF);
    let reconnect_ok = drv
        .lock()
        .map(|mut d| d.reconnect().is_ok())
        .unwrap_or(false);

    println!(
        "Fail-Safe & Reconnect Probe (ch0 CPU_FAN1):\n  baseline: {:?}\n  manual 75%: {:?} (0xA00=0x{mode_at_75:02X})\n  after FanSafetyGuard Drop restore: {:?} (0xA00=0x{mode_restored:02X})\n  PawnIO reconnect() check: {}",
        before.map(|f| (f.rpm, f.duty_pct)),
        at_75.map(|f| (f.rpm, f.duty_pct)),
        after_restore.map(|f| (f.rpm, f.duty_pct)),
        reconnect_ok
    );
    let _ = std::io::stdout().flush();
    if (mode_restored & 0x01) == 0 && reconnect_ok {
        0
    } else {
        1
    }
}

fn run_ui_capture_cmd(dir: &Path) -> i32 {
    match run_egui_capture(dir) {
        Ok(()) => {
            println!("UI screenshots saved to {}", dir.display());
            let _ = std::io::stdout().flush();
            0
        }
        Err(err) => {
            eprintln!("UI capture failed: {err}");
            1
        }
    }
}

fn run_dump_raw_hwinfo(out_path: &Path) -> i32 {
    match dump_raw_hwinfo(out_path) {
        Ok(summary) => {
            println!("{summary}");
            let _ = std::io::stdout().flush();
            0
        }
        Err(err) => {
            eprintln!("Failed to dump raw HWiNFO SHM: {err}");
            1
        }
    }
}

fn run_import_config(source_path: &Path) -> i32 {
    let dest_path = default_config_path();
    let mut cfg = AppConfig::load_or_default(&dest_path).unwrap_or_default();
    match import_legacy_config(source_path) {
        Ok(imported_curve) => {
            cfg.curve = imported_curve;
            cfg.active_profile = msi_contracts::FanProfile::Custom;
            match cfg.save_to_path(&dest_path) {
                Ok(()) => {
                    println!(
                        "Imported legacy fan curve into {}",
                        dest_path.display()
                    );
                    0
                }
                Err(err) => {
                    eprintln!("Failed to save config to {}: {err}", dest_path.display());
                    1
                }
            }
        }
        Err(err) => {
            eprintln!("Failed to import {}: {err}", source_path.display());
            1
        }
    }
}

fn run_ui_window_mode() -> i32 {
    let Ok(addr) = std::env::var(IPC_ADDR_ENV) else {
        eprintln!("Missing {IPC_ADDR_ENV} environment variable for --ui-window");
        return 1;
    };

    // Read ephemeral session token from piped stdin first so it never appears in process args or env.
    let mut stdin_token = String::new();
    let _ = std::io::BufReader::new(std::io::stdin()).read_line(&mut stdin_token);
    let token = stdin_token.trim().to_string();
    let token = if !token.is_empty() {
        token
    } else if let Ok(env_tok) = std::env::var(IPC_TOKEN_ENV) {
        std::env::remove_var(IPC_TOKEN_ENV);
        env_tok
    } else {
        eprintln!("Missing IPC token via stdin or {IPC_TOKEN_ENV} for --ui-window");
        return 1;
    };

    if let Err(err) = run_egui_window(&addr, &token) {
        tracing::error!(%err, "UI window exited with error");
        eprintln!("UI window error: {err}");
        return 1;
    }
    0
}

fn run_background_service(opts: &CliOptions, headless_bench: bool) -> i32 {
    #[cfg(windows)]
    let wait_for_mutex = if opts.replace_existing {
        Duration::from_secs(6)
    } else {
        Duration::ZERO
    };
    #[cfg(windows)]
    let _mutex = match SingleInstanceMutex::acquire_with_retry(wait_for_mutex) {
        Ok(Some(m)) => m,
        Ok(None) => {
            tracing::info!("Another msi_lite instance is already running; exiting cleanly");
            return 0;
        }
        Err(err) => {
            tracing::warn!(%err, "Failed to acquire single-instance mutex; continuing");
            return 1;
        }
    };

    let (app_config, cfg_path) = load_config_with_override(opts);
    let (sensor_backend, fan) = build_backends(opts);
    let fan_dyn: Arc<dyn FanBackend> = fan.clone();
    let safety_guard = Arc::new(FanSafetyGuard::new(Arc::clone(&fan_dyn)));
    let power_backend = WinPowerPlan::new();
    let power_plans = power_backend.list_plans().unwrap_or_default();
    let fan_write_enabled = fan.can_write_verified();

    let (tray_tx, tray_rx) = tray_channel();
    let tray_tx_for_sched = tray_tx.clone();

    let mut sys = SystemMonitor::new();
    let sched_cfg = SchedulerConfig {
        sensor: Box::new(sensor_backend),
        gpu: Box::new(NvmlGpuBackend::new()),
        fan: Box::new(FanArcBridge(Arc::clone(&fan_dyn))),
        power: Box::new(WinPowerPlan::new()),
        system: Box::new(move || sys.sample()),
        app_config: app_config.clone(),
        config_path: Some(cfg_path.clone()),
        initial_ui_visible: false,
        on_snapshot: None,
    };

    let scheduler = TelemetryScheduler::spawn(sched_cfg);
    let power_tx = scheduler.power_tx.clone();
    let power_listener = PowerBroadcastListener::spawn(Some(Arc::clone(&safety_guard)), move |ev| {
        let _ = power_tx.send(ev);
        if matches!(ev, PowerEvent::Suspend) {
            tracing::info!("PowerBroadcastListener received Suspend");
        }
    })
    .ok();

    let shared_state = Arc::new(Mutex::new(SharedRuntimeState {
        fan_write_enabled,
        enable_fan_write_requested: opts.enable_fan_write,
        board_verified: fan.can_write_verified(),
        power_plans,
        latest_snapshot: None,
        config_path: cfg_path.display().to_string(),
        log_path: default_log_dir().display().to_string(),
    }));

    let ipc_server = if headless_bench {
        None
    } else {
        match IpcServerHandle::spawn(Arc::clone(&shared_state), scheduler.cmd_tx.clone()) {
            Ok(srv) => Some(srv),
            Err(err) => {
                tracing::error!(%err, "Failed to start local IPC server");
                None
            }
        }
    };

    let bridge_stop = Arc::new(AtomicBool::new(false));
    let bridge_stop_c = Arc::clone(&bridge_stop);
    let snapshot_rx = scheduler.snapshot_rx.clone();
    let shared_for_bridge = Arc::clone(&shared_state);
    let is_admin_cached = is_current_process_admin();
    let pawnio_ready_cached = probe_pawnio_availability().device_accessible;
    let mut cached_conflicts = detect_conflicting_fan_writers();
    let mut conflict_tick = 0u32;

    // Fan out snapshots from TelemetryScheduler to SharedRuntimeState, Tray tooltip, and IPC clients.
    let (ipc_forward_tx, ipc_forward_rx) = msi_core::crossbeam_channel::bounded::<msi_contracts::TelemetrySnapshot>(4);
    let bridge_thread = std::thread::Builder::new()
        .name("msi-snapshot-bridge".to_string())
        .spawn(move || {
            while !bridge_stop_c.load(Ordering::Acquire) {
                match snapshot_rx.recv_timeout(Duration::from_millis(500)) {
                    Ok(mut snap) => {
                        if conflict_tick.is_multiple_of(4) {
                            cached_conflicts = detect_conflicting_fan_writers();
                        }
                        conflict_tick = conflict_tick.wrapping_add(1);
                        snap.is_admin = is_admin_cached;
                        snap.pawnio_ready = pawnio_ready_cached;
                        snap.conflict_apps = cached_conflicts.clone();
                        if let Ok(mut guard) = shared_for_bridge.lock() {
                            guard.latest_snapshot = Some(snap.clone());
                        }
                        if !headless_bench {
                            tray_tx_for_sched.send_snapshot(snap.clone());
                            let _ = ipc_forward_tx.try_send(snap);
                        }
                    }
                    Err(msi_core::crossbeam_channel::RecvTimeoutError::Timeout) => {}
                    Err(msi_core::crossbeam_channel::RecvTimeoutError::Disconnected) => {
                        if !headless_bench {
                            tray_tx_for_sched.request_quit();
                        }
                        break;
                    }
                }
            }
        })
        .ok();

    let mut exit_code = 0;
    if headless_bench {
        // Sleep without busy-wait; benchmark script terminates cleanly via WM_CLOSE or Stop-Process.
        while !bridge_stop.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(500));
            let _ = &ipc_forward_rx;
        }
    } else {
        let ipc_addr_token = ipc_server
            .as_ref()
            .map(|s| (s.addr.clone(), s.token.clone()));

        // Forward snapshots from `ipc_forward_rx` to `ipc_server` without borrowing across closures.
        let ipc_forward_stop = Arc::new(AtomicBool::new(false));
        let ipc_forward_stop_c = Arc::clone(&ipc_forward_stop);
        let cmd_tx_for_tray = scheduler.cmd_tx.clone();
        let tray_tx_quit = tray_tx.clone();

        // Spawn IPC window launcher callback (spawns same binary with `--ui-window`).
        let cmd_tx_for_open = scheduler.cmd_tx.clone();
        let ui_child: Arc<Mutex<Option<std::process::Child>>> = Arc::new(Mutex::new(None));
        let ui_child_for_open = Arc::clone(&ui_child);

        let on_open_dashboard = Box::new(move || {
            if let Ok(mut guard) = ui_child_for_open.lock() {
                if let Some(child) = guard.as_mut() {
                    if let Ok(None) = child.try_wait() {
                        return;
                    }
                }
                if let Some((ref addr, ref token)) = ipc_addr_token {
                    if let Ok(exe) = std::env::current_exe() {
                        match Command::new(exe)
                            .arg("--ui-window")
                            .env(IPC_ADDR_ENV, addr)
                            .stdin(Stdio::piped())
                            .spawn()
                        {
                            Ok(mut child) => {
                                if let Some(mut stdin) = child.stdin.take() {
                                    let _ = writeln!(stdin, "{token}");
                                }
                                *guard = Some(child);
                                let _ = cmd_tx_for_open.send(UiCommand::SetUiVisible(true));
                            }
                            Err(err) => {
                                tracing::error!(%err, "Failed to spawn --ui-window");
                            }
                        }
                    }
                }
            }
        });

        if opts.open_ui_on_start {
            on_open_dashboard();
        }

        let on_command = Box::new(move |cmd: UiCommand| {
            let is_shutdown = matches!(cmd, UiCommand::Shutdown);
            let _ = cmd_tx_for_tray.send(cmd);
            if is_shutdown {
                tray_tx_quit.request_quit();
            }
        });

        // Bridge `ipc_forward_rx` into `ipc_server` in a dedicated lightweight thread.
        let ipc_srv_arc = ipc_server.map(Arc::new);
        let ipc_srv_for_fwd = ipc_srv_arc.as_ref().map(Arc::clone);
        let fwd_thread = std::thread::Builder::new()
            .name("msi-ipc-fwd".to_string())
            .spawn(move || {
                while !ipc_forward_stop_c.load(Ordering::Acquire) {
                    match ipc_forward_rx.recv_timeout(Duration::from_millis(500)) {
                        Ok(snap) => {
                            if let Some(ref srv) = ipc_srv_for_fwd {
                                srv.broadcast_snapshot(snap);
                            }
                        }
                        Err(msi_core::crossbeam_channel::RecvTimeoutError::Timeout) => {}
                        Err(msi_core::crossbeam_channel::RecvTimeoutError::Disconnected) => break,
                    }
                }
            })
            .ok();

        #[cfg(windows)]
        {
            if let Err(err) = run_tray_loop(
                app_config.active_profile,
                fan_write_enabled,
                tray_rx,
                on_open_dashboard,
                on_command,
            ) {
                tracing::error!(%err, "Tray loop terminated with error");
                exit_code = 1;
            }
        }
        #[cfg(not(windows))]
        {
            let _ = (tray_rx, on_open_dashboard, on_command);
        }

        ipc_forward_stop.store(true, Ordering::Release);
        if let Some(handle) = fwd_thread {
            let _ = handle.join();
        }
        if let Some(srv_arc) = ipc_srv_arc {
            if let Ok(srv) = Arc::try_unwrap(srv_arc) {
                srv.shutdown();
            }
        }
        let pending_child = ui_child.lock().ok().and_then(|mut guard| guard.take());
        if let Some(mut child) = pending_child {
            let _ = child.wait();
        }
    }

    bridge_stop.store(true, Ordering::Release);
    if let Some(mut listener) = power_listener {
        listener.shutdown();
    }
    scheduler.shutdown();
    if let Some(handle) = bridge_thread {
        let _ = handle.join();
    }
    let _ = safety_guard.trigger_suspend_restore();
    exit_code
}

/// Bridges `Arc<dyn FanBackend>` into `Box<dyn FanBackend>` for `SchedulerConfig`.
struct FanArcBridge(Arc<dyn FanBackend>);

impl FanBackend for FanArcBridge {
    fn is_dry_run(&self) -> bool {
        self.0.is_dry_run()
    }

    fn can_write_verified(&self) -> bool {
        self.0.can_write_verified()
    }

    fn apply_pwm(&self, channel: u8, duty_pct: u8) -> Result<(), msi_contracts::ContractError> {
        self.0.apply_pwm(channel, duty_pct)
    }

    fn restore_bios_auto(&self) -> Result<(), msi_contracts::ContractError> {
        self.0.restore_bios_auto()
    }
}

fn main() -> std::process::ExitCode {
    let opts = match parse_args(std::env::args()) {
        Ok(o) => o,
        Err(err) => {
            attach_parent_console_if_needed();
            eprintln!("Argument error: {err}\n\n{}", help_text());
            return std::process::ExitCode::from(2);
        }
    };

    let code = match &opts.mode {
        RunMode::Help => {
            attach_parent_console_if_needed();
            print!("{}", help_text());
            let _ = std::io::stdout().flush();
            0
        }
        RunMode::DumpSensors => {
            attach_parent_console_if_needed();
            let _log_guard = init_logging();
            run_dump_sensors(&opts)
        }
        RunMode::DumpRawHwinfo(path) => {
            attach_parent_console_if_needed();
            let _log_guard = init_logging();
            run_dump_raw_hwinfo(path)
        }
        RunMode::PawnioReadTest(secs) => {
            attach_parent_console_if_needed();
            let _log_guard = init_logging();
            run_pawnio_read_test_cmd(*secs)
        }
        RunMode::PwmChannelProbe => {
            attach_parent_console_if_needed();
            let _log_guard = init_logging();
            run_pwm_channel_probe_cmd()
        }
        RunMode::PwmFailsafeProbe => {
            attach_parent_console_if_needed();
            let _log_guard = init_logging();
            run_pwm_failsafe_probe_cmd()
        }
        RunMode::UiCapture(dir) => {
            attach_parent_console_if_needed();
            let _log_guard = init_logging();
            run_ui_capture_cmd(dir)
        }
        RunMode::ImportConfig(path) => {
            attach_parent_console_if_needed();
            let _log_guard = init_logging();
            run_import_config(path)
        }
        RunMode::UiWindow => {
            let _log_guard = init_logging();
            run_ui_window_mode()
        }
        RunMode::HeadlessBench => {
            let _log_guard = init_logging();
            run_background_service(&opts, true)
        }
        RunMode::Tray => {
            let _log_guard = init_logging();
            run_background_service(&opts, false)
        }
    };

    std::process::ExitCode::from(code as u8)
}
