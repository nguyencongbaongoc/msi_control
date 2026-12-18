use crate::error::UiError;
use crate::icons::{
    draw_board_icon, draw_cpu_icon, draw_fan_icon, draw_gpu_icon, draw_lock_icon,
    draw_power_icon, draw_ram_icon, draw_settings_icon, draw_shield_icon, draw_theme_icon,
    draw_thermometer_icon, paint_icon,
};
use crate::ipc::{IpcClientMessage, IpcServerMessage, read_ipc_line, write_ipc_line};
use crate::theme::{
    CONTROL_RADIUS, PILL_RADIUS, ThemePalette, apply_theme, configure_fonts, safety_color,
    temp_color,
};
use crate::widgets::{
    SparklineRingBuffer, SparklineSample, SparklineSeries, ToastState, card_frame,
    draw_dual_sparkline, draw_radial_gauge, draw_smooth_progress_bar, draw_toast,
    segmented_profile_bar, smooth_exp, status_pill,
};
use eframe::egui::{self, Color32, CornerRadius, FontId, Pos2, Rect, Sense, Stroke, Vec2};
use msi_contracts::{
    BackendKind, CurveConfig, FanCurvePoint, FanProfile, FanReading, FanSource, GpuMetrics,
    PollingConfig, PowerPlanInfo, SafetyState, TelemetrySnapshot, ThemeMode, UiCommand, UiSettings,
    UiStateInit,
};
use std::io::{BufReader, BufWriter};
use std::net::{Shutdown, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

const MIN_SAFETY_FLOOR_PCT: u8 = 25;
const CURVE_TEMP_MIN: f32 = 20.0;
const CURVE_TEMP_MAX: f32 = 100.0;
const THERMAL_OVERRIDE_TEMP_C: f32 = 88.0;
const DEFAULT_UI_POLL_MS: u64 = 1000;
const WINDOW_DEFAULT_SIZE: [f32; 2] = [980.0, 640.0];
const WINDOW_MIN_SIZE: [f32; 2] = [820.0, 540.0];
const NAV_RAIL_WIDTH: f32 = 176.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveTab {
    Overview,
    Fans,
    PowerGpu,
    Settings,
}

impl ActiveTab {
    const ALL: [Self; 4] = [Self::Overview, Self::Fans, Self::PowerGpu, Self::Settings];

    fn index(self) -> usize {
        match self {
            Self::Overview => 0,
            Self::Fans => 1,
            Self::PowerGpu => 2,
            Self::Settings => 3,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Overview => "Tổng quan",
            Self::Fans => "Quạt & Curve",
            Self::PowerGpu => "Nguồn & GPU",
            Self::Settings => "Cài đặt",
        }
    }

    fn slug(self) -> &'static str {
        match self {
            Self::Overview => "overview",
            Self::Fans => "fans",
            Self::PowerGpu => "power",
            Self::Settings => "settings",
        }
    }
}

/// Launches the lazy `--ui-window` dashboard over an authenticated local TCP IPC socket.
///
/// Clicking the window close button (`X`) or `Thu gọn Tray` sends
/// [`UiCommand::SetUiVisible(false)`], closes the IPC socket, and lets
/// `eframe::run_native` return so GPU/OpenGL resources are completely released.
pub fn run_egui_window(ipc_addr: &str, ipc_token: &str) -> Result<(), UiError> {
    let mut stream = TcpStream::connect(ipc_addr)?;
    let _ = stream.set_nodelay(true);

    write_ipc_line(
        &mut stream,
        &IpcClientMessage::Auth {
            token: ipc_token.to_string(),
        },
    )?;

    let reader_stream = stream.try_clone()?;
    let (msg_tx, msg_rx) = mpsc::channel::<IpcServerMessage>();
    let ctx_slot: Arc<Mutex<Option<egui::Context>>> = Arc::new(Mutex::new(None));
    let ctx_for_reader = Arc::clone(&ctx_slot);

    thread::Builder::new()
        .name("msi-ui-ipc-reader".to_string())
        .spawn(move || {
            let mut reader = BufReader::new(reader_stream);
            loop {
                match read_ipc_line::<_, IpcServerMessage>(&mut reader) {
                    Ok(Some(msg)) => {
                        let is_shutdown = matches!(msg, IpcServerMessage::Shutdown);
                        if msg_tx.send(msg).is_err() {
                            break;
                        }
                        if let Ok(guard) = ctx_for_reader.lock() {
                            if let Some(ctx) = guard.as_ref() {
                                ctx.request_repaint();
                            }
                        }
                        if is_shutdown {
                            break;
                        }
                    }
                    Ok(None) => {
                        let _ = msg_tx.send(IpcServerMessage::Shutdown);
                        if let Ok(guard) = ctx_for_reader.lock() {
                            if let Some(ctx) = guard.as_ref() {
                                ctx.request_repaint();
                            }
                        }
                        break;
                    }
                    Err(err) => {
                        let _ = msg_tx.send(IpcServerMessage::Error {
                            message: format!("IPC connection lost: {err}"),
                        });
                        if let Ok(guard) = ctx_for_reader.lock() {
                            if let Some(ctx) = guard.as_ref() {
                                ctx.request_repaint();
                            }
                        }
                        break;
                    }
                }
            }
        })?;

    let writer_stream = Arc::new(Mutex::new(Some(stream)));
    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("msi_lite — Telemetry & Fan Control")
            .with_inner_size(WINDOW_DEFAULT_SIZE)
            .with_min_inner_size(WINDOW_MIN_SIZE),
        renderer: eframe::Renderer::Glow,
        centered: true,
        persist_window: false,
        ..Default::default()
    };

    let ctx_slot_for_app = Arc::clone(&ctx_slot);
    eframe::run_native(
        "msi_lite",
        native_options,
        Box::new(move |cc| {
            configure_fonts(&cc.egui_ctx);
            apply_theme(&cc.egui_ctx, ThemeMode::Dark, false);
            if let Ok(mut guard) = ctx_slot_for_app.lock() {
                *guard = Some(cc.egui_ctx.clone());
            }
            Ok(Box::new(MsiLiteWindowApp::new(msg_rx, writer_stream)))
        }),
    )
    .map_err(|err| UiError::Window(err.to_string()))
}

#[derive(Debug, Clone, Copy)]
struct CaptureStep {
    theme: ThemeMode,
    width: f32,
    height: f32,
    tab: ActiveTab,
}

impl CaptureStep {
    fn filename(self) -> String {
        let theme_slug = match self.theme {
            ThemeMode::Dark => "dark",
            ThemeMode::Light => "light",
            ThemeMode::System => "system",
        };
        format!(
            "{theme_slug}_{}x{}_{}.png",
            self.width as u32,
            self.height as u32,
            self.tab.slug()
        )
    }
}

struct CaptureController {
    out_dir: PathBuf,
    steps: Vec<CaptureStep>,
    cursor: usize,
    settle_frames: u8,
    requested_current: bool,
    screenshot_rx: Option<Receiver<Arc<egui::ColorImage>>>,
    error_slot: Arc<Mutex<Option<String>>>,
}

impl CaptureController {
    fn new(out_dir: PathBuf, error_slot: Arc<Mutex<Option<String>>>) -> Self {
        let mut steps = Vec::with_capacity(16);
        for (w, h) in [(980.0_f32, 640.0_f32), (820.0_f32, 540.0_f32)] {
            for theme in [ThemeMode::Dark, ThemeMode::Light] {
                for tab in ActiveTab::ALL {
                    steps.push(CaptureStep {
                        theme,
                        width: w,
                        height: h,
                        tab,
                    });
                }
            }
        }
        Self {
            out_dir,
            steps,
            cursor: 0,
            settle_frames: 0,
            requested_current: false,
            screenshot_rx: None,
            error_slot,
        }
    }

    fn set_error(&self, msg: String) {
        if let Ok(mut guard) = self.error_slot.lock() {
            if guard.is_none() {
                *guard = Some(msg);
            }
        }
    }
}

/// Automated Visual QA capture runner using `eframe::run_native` with realistic mock
/// live telemetry across all 4 tabs × Dark & Light × `980×640` & `820×540` (16 PNGs).
pub fn run_egui_capture(out_dir: &Path) -> Result<(), UiError> {
    std::fs::create_dir_all(out_dir)?;

    let (_dummy_tx, dummy_rx) = mpsc::channel::<IpcServerMessage>();
    let writer_stream = Arc::new(Mutex::new(None));
    let error_slot: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let error_slot_c = Arc::clone(&error_slot);
    let out_dir_buf = out_dir.to_path_buf();

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("msi_lite — Visual QA Capture")
            .with_inner_size(WINDOW_DEFAULT_SIZE)
            .with_min_inner_size(WINDOW_MIN_SIZE),
        renderer: eframe::Renderer::Glow,
        centered: true,
        persist_window: false,
        ..Default::default()
    };

    eframe::run_native(
        "msi_lite_qa_capture",
        native_options,
        Box::new(move |cc| {
            configure_fonts(&cc.egui_ctx);
            apply_theme(&cc.egui_ctx, ThemeMode::Dark, true);
            let mut app = MsiLiteWindowApp::new(dummy_rx, writer_stream);
            app.seed_mock_capture_state();
            app.capture = Some(CaptureController::new(out_dir_buf, error_slot_c));
            Ok(Box::new(app))
        }),
    )
    .map_err(|err| UiError::Window(err.to_string()))?;

    if let Ok(mut guard) = error_slot.lock() {
        if let Some(msg) = guard.take() {
            return Err(UiError::Window(msg));
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct MotionState {
    nav_pill_y: Option<f32>,
    profile_pill: Option<(f32, f32)>,
    cpu_arc: f32,
    gpu_arc: f32,
    ram_arc: f32,
    duty_arc: f32,
    vram_bar: f32,
    op_dot_temp: f32,
    op_dot_duty: f32,
    fan_angles: [f32; 8],
    pulse_phase: f32,
}

impl Default for MotionState {
    fn default() -> Self {
        Self {
            nav_pill_y: None,
            profile_pill: None,
            cpu_arc: 0.0,
            gpu_arc: 0.0,
            ram_arc: 0.0,
            duty_arc: 0.0,
            vram_bar: 0.0,
            op_dot_temp: 50.0,
            op_dot_duty: 45.0,
            fan_angles: [0.35, 1.15, 2.05, 0.75, 1.65, 2.45, 0.15, 1.35],
            pulse_phase: 0.0,
        }
    }
}

struct MsiLiteWindowApp {
    rx: Receiver<IpcServerMessage>,
    ipc_writer: Arc<Mutex<Option<TcpStream>>>,
    tab: ActiveTab,
    state_init: Option<UiStateInit>,
    latest_snapshot: Option<TelemetrySnapshot>,
    draft_curve: CurveConfig,
    draft_polling: PollingConfig,
    ui_settings: UiSettings,
    selected_power_plan_guid: String,
    import_path_input: String,
    sparkline: SparklineRingBuffer,
    motion: MotionState,
    toast: ToastState,
    last_error: Option<String>,
    dragged_point_idx: Option<usize>,
    canvas_hovered: bool,
    sent_close_cmd: bool,
    remote_shutdown: bool,
    capture: Option<CaptureController>,
}

impl MsiLiteWindowApp {
    fn new(rx: Receiver<IpcServerMessage>, ipc_writer: Arc<Mutex<Option<TcpStream>>>) -> Self {
        Self {
            rx,
            ipc_writer,
            tab: ActiveTab::Overview,
            state_init: None,
            latest_snapshot: None,
            draft_curve: CurveConfig::default(),
            draft_polling: PollingConfig::default(),
            ui_settings: UiSettings::default(),
            selected_power_plan_guid: String::new(),
            import_path_input: String::new(),
            sparkline: SparklineRingBuffer::new(),
            motion: MotionState::default(),
            toast: ToastState::default(),
            last_error: None,
            dragged_point_idx: None,
            canvas_hovered: false,
            sent_close_cmd: false,
            remote_shutdown: false,
            capture: None,
        }
    }

    fn seed_mock_capture_state(&mut self) {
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
            PowerPlanInfo {
                guid: "e9a42b02-d5df-448d-aa00-03f14749eb61".to_string(),
                name: "Ultimate Performance".to_string(),
                active: false,
            },
            PowerPlanInfo {
                guid: "99999999-1111-2222-3333-444444444444".to_string(),
                name: "MSI Silent Workstation".to_string(),
                active: false,
            },
        ];

        for i in 0..40 {
            let phase = i as f32 * 0.25;
            let cpu_t = 57.5 + phase.sin() * 4.5 + (i as f32) * 0.14;
            let gpu_t = 51.0 + (phase * 0.8).cos() * 3.2 + (i as f32) * 0.12;
            let gpu_w = 24.0 + (phase * 1.1).sin().abs() * 34.0;
            let gpu_clk = 1350.0 + (phase * 0.9).sin() * 280.0;
            self.sparkline.push(SparklineSample {
                cpu_temp_c: Some(cpu_t),
                gpu_temp_c: Some(gpu_t),
                gpu_power_w: Some(gpu_w),
                gpu_clock_mhz: Some(gpu_clk),
            });
        }

        let snap = TelemetrySnapshot {
            timestamp_unix_ms: 1_760_000_000_000,
            cpu_temp_c: Some(64.0),
            mobo_temp_c: Some(39.0),
            cpu_usage_pct: 31.4,
            ram_used_mb: 7840,
            ram_total_mb: 16260,
            fan_rpm: vec![
                FanReading {
                    channel: 0,
                    label: "CPU_FAN1".to_string(),
                    rpm: 2450,
                    duty_pct: Some(62),
                    source: FanSource::Motherboard,
                    verified_pwm: true,
                },
                FanReading {
                    channel: 1,
                    label: "SYS_FAN1".to_string(),
                    rpm: 1180,
                    duty_pct: Some(48),
                    source: FanSource::Motherboard,
                    verified_pwm: true,
                },
                FanReading {
                    channel: 2,
                    label: "SYS_FAN2".to_string(),
                    rpm: 940,
                    duty_pct: None,
                    source: FanSource::Motherboard,
                    verified_pwm: false,
                },
            ],
            gpu: Some(GpuMetrics {
                name: "NVIDIA GeForce GTX 1660 Ti".to_string(),
                temp_c: Some(57.0),
                utilization_pct: Some(22),
                vram_used_mb: Some(1920),
                vram_total_mb: Some(6144),
                clock_mhz: Some(1530),
                power_w: Some(38.4),
                fan_pct: Some(0),
                fan_rpm: Some(0),
            }),
            active_power_plan: Some(plans[0].clone()),
            backend_kind: BackendKind::Hybrid,
            stale_ticks: 0,
            safety_state: SafetyState::Normal,
            active_profile: FanProfile::Balanced,
            target_duty_pct: Some(62),
            fan_write_enabled: true,
            board_verified: true,
            super_io_chip: Some("Nuvoton NCT6687D".to_string()),
            conflict_apps: vec![],
            pawnio_ready: true,
            is_admin: true,
            status_note: Some("Active PWM control verified on MS-7D20".to_string()),
        };

        let init = UiStateInit {
            active_profile: FanProfile::Balanced,
            curve: CurveConfig::default(),
            polling: PollingConfig::default(),
            power_plans: plans.clone(),
            fan_write_enabled: true,
            board_verified: true,
            super_io_chip: Some("Nuvoton NCT6687D".to_string()),
            ui_settings: UiSettings {
                theme: ThemeMode::Dark,
                reduced_motion: true,
                autostart_enabled: false,
            },
            log_path: r"C:\Users\demo\AppData\Roaming\msi_lite\logs".to_string(),
            config_path: r"C:\Users\demo\AppData\Roaming\msi_lite\config.toml".to_string(),
            usb_hid_notes:
                "0 MSI Mystic Light USB HID devices (VID_1462 / VID_0DB0) detected; RGB out of scope."
                    .to_string(),
            latest_snapshot: Some(snap.clone()),
        };

        self.selected_power_plan_guid = plans[0].guid.clone();
        self.draft_curve = normalize_curve(init.curve.clone());
        self.draft_polling = init.polling;
        self.ui_settings = init.ui_settings;
        self.state_init = Some(init);
        self.latest_snapshot = Some(snap);
        self.snap_motion_targets();
    }

    fn snap_motion_targets(&mut self) {
        if let Some(snap) = &self.latest_snapshot {
            self.motion.cpu_arc = snap
                .cpu_temp_c
                .map(|t| ((t - 20.0) / 80.0).clamp(0.0, 1.0))
                .unwrap_or(0.0);
            self.motion.gpu_arc = snap
                .gpu
                .as_ref()
                .and_then(|g| g.temp_c)
                .map(|t| ((t - 20.0) / 80.0).clamp(0.0, 1.0))
                .unwrap_or(0.0);
            self.motion.ram_arc = if snap.ram_total_mb > 0 {
                (snap.ram_used_mb as f32 / snap.ram_total_mb as f32).clamp(0.0, 1.0)
            } else {
                0.0
            };
            self.motion.duty_arc = snap
                .target_duty_pct
                .map(|d| (d as f32 / 100.0).clamp(0.0, 1.0))
                .unwrap_or(0.45);
            self.motion.vram_bar = snap
                .gpu
                .as_ref()
                .and_then(|g| match (g.vram_used_mb, g.vram_total_mb) {
                    (Some(u), Some(t)) if t > 0 => Some((u as f32 / t as f32).clamp(0.0, 1.0)),
                    _ => None,
                })
                .unwrap_or(0.0);
            self.motion.op_dot_temp = snap.cpu_temp_c.unwrap_or(50.0);
            self.motion.op_dot_duty = snap
                .target_duty_pct
                .map(|d| d as f32)
                .unwrap_or_else(|| interpolate_curve(&self.draft_curve.points, self.motion.op_dot_temp));
        }
        self.motion.nav_pill_y = None;
        self.motion.profile_pill = None;
    }

    fn polling_ui_ms(&self) -> u64 {
        self.state_init
            .as_ref()
            .map(|s| s.polling.ui_open_ms)
            .unwrap_or(DEFAULT_UI_POLL_MS)
            .clamp(250, 10_000)
    }

    fn fan_write_enabled(&self) -> bool {
        self.latest_snapshot
            .as_ref()
            .map(|s| s.fan_write_enabled)
            .or_else(|| self.state_init.as_ref().map(|s| s.fan_write_enabled))
            .unwrap_or(false)
    }

    fn active_profile(&self) -> FanProfile {
        self.latest_snapshot
            .as_ref()
            .map(|s| s.active_profile)
            .or_else(|| self.state_init.as_ref().map(|s| s.active_profile))
            .unwrap_or(FanProfile::Balanced)
    }

    fn board_verified(&self) -> bool {
        self.latest_snapshot
            .as_ref()
            .map(|s| s.board_verified)
            .or_else(|| self.state_init.as_ref().map(|s| s.board_verified))
            .unwrap_or(false)
    }

    fn super_io_chip(&self) -> &str {
        self.latest_snapshot
            .as_ref()
            .and_then(|s| s.super_io_chip.as_deref())
            .or_else(|| {
                self.state_init
                    .as_ref()
                    .and_then(|s| s.super_io_chip.as_deref())
            })
            .unwrap_or("Detecting")
    }

    fn send_command(&mut self, cmd: UiCommand) {
        let mut guard = match self.ipc_writer.lock() {
            Ok(g) => g,
            Err(_) => {
                self.last_error = Some("IPC writer lock poisoned".to_string());
                return;
            }
        };
        if let Some(stream) = guard.as_mut() {
            if let Err(err) = write_ipc_line(stream, &IpcClientMessage::Command(cmd)) {
                self.last_error = Some(format!("Failed to send IPC command: {err}"));
            } else {
                self.last_error = None;
            }
        }
    }

    fn notify_window_closing(&mut self) {
        if self.capture.is_some() {
            return;
        }
        if !self.sent_close_cmd && !self.remote_shutdown {
            self.sent_close_cmd = true;
            self.send_command(UiCommand::SetUiVisible(false));
        }
        if let Ok(mut guard) = self.ipc_writer.lock() {
            if let Some(stream) = guard.take() {
                let _ = stream.shutdown(Shutdown::Both);
            }
        }
    }

    fn push_snapshot_to_ring(&mut self, snap: &TelemetrySnapshot) {
        self.sparkline.push(SparklineSample {
            cpu_temp_c: snap.cpu_temp_c,
            gpu_temp_c: snap.gpu.as_ref().and_then(|g| g.temp_c),
            gpu_power_w: snap.gpu.as_ref().and_then(|g| g.power_w),
            gpu_clock_mhz: snap.gpu.as_ref().and_then(|g| g.clock_mhz.map(|c| c as f32)),
        });
    }

    fn drain_ipc_messages(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                IpcServerMessage::StateInit(init) => {
                    self.draft_curve = normalize_curve(init.curve.clone());
                    self.draft_polling = init.polling;
                    self.ui_settings = init.ui_settings;
                    if let Some(snap) = init.latest_snapshot.clone() {
                        self.push_snapshot_to_ring(&snap);
                        self.latest_snapshot = Some(snap);
                    }
                    if let Some(plan) = self
                        .latest_snapshot
                        .as_ref()
                        .and_then(|s| s.active_power_plan.as_ref())
                        .or_else(|| init.power_plans.iter().find(|p| p.active))
                    {
                        self.selected_power_plan_guid = plan.guid.clone();
                    }
                    self.state_init = Some(init);
                    self.last_error = None;
                }
                IpcServerMessage::Snapshot(snapshot) => {
                    if let Some(plan) = snapshot.active_power_plan.as_ref() {
                        self.selected_power_plan_guid = plan.guid.clone();
                    }
                    self.push_snapshot_to_ring(&snapshot);
                    self.latest_snapshot = Some(snapshot);
                }
                IpcServerMessage::Error { message } => {
                    self.last_error = Some(message.clone());
                    self.toast.show(message, true);
                }
                IpcServerMessage::Shutdown => {
                    self.remote_shutdown = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
    }

    fn update_motion(&mut self, dt: f32) {
        let rm = self.ui_settings.reduced_motion;
        if !rm {
            self.motion.pulse_phase = (self.motion.pulse_phase + dt * 3.0) % std::f32::consts::TAU;
        }

        if let Some(snap) = &self.latest_snapshot {
            let cpu_target = snap
                .cpu_temp_c
                .map(|t| ((t - 20.0) / 80.0).clamp(0.0, 1.0))
                .unwrap_or(0.0);
            let gpu_target = snap
                .gpu
                .as_ref()
                .and_then(|g| g.temp_c)
                .map(|t| ((t - 20.0) / 80.0).clamp(0.0, 1.0))
                .unwrap_or(0.0);
            let ram_target = if snap.ram_total_mb > 0 {
                (snap.ram_used_mb as f32 / snap.ram_total_mb as f32).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let duty_target = snap
                .target_duty_pct
                .map(|d| (d as f32 / 100.0).clamp(0.0, 1.0))
                .unwrap_or(0.0);
            let vram_target = snap
                .gpu
                .as_ref()
                .and_then(|g| match (g.vram_used_mb, g.vram_total_mb) {
                    (Some(u), Some(t)) if t > 0 => Some((u as f32 / t as f32).clamp(0.0, 1.0)),
                    _ => None,
                })
                .unwrap_or(0.0);

            self.motion.cpu_arc = smooth_exp(self.motion.cpu_arc, cpu_target, 9.0, dt, rm);
            self.motion.gpu_arc = smooth_exp(self.motion.gpu_arc, gpu_target, 9.0, dt, rm);
            self.motion.ram_arc = smooth_exp(self.motion.ram_arc, ram_target, 9.0, dt, rm);
            self.motion.duty_arc = smooth_exp(self.motion.duty_arc, duty_target, 9.0, dt, rm);
            self.motion.vram_bar = smooth_exp(self.motion.vram_bar, vram_target, 9.0, dt, rm);

            let op_t = snap.cpu_temp_c.unwrap_or(50.0);
            let op_d = snap
                .target_duty_pct
                .map(|d| d as f32)
                .unwrap_or_else(|| interpolate_curve(&self.draft_curve.points, op_t));
            self.motion.op_dot_temp = smooth_exp(self.motion.op_dot_temp, op_t, 10.0, dt, rm);
            self.motion.op_dot_duty = smooth_exp(self.motion.op_dot_duty, op_d, 10.0, dt, rm);

            if !rm {
                let mobo_fans = snap
                    .fan_rpm
                    .iter()
                    .filter(|f| f.source == FanSource::Motherboard);
                for (idx, fan) in mobo_fans.take(7).enumerate() {
                    if fan.rpm > 0 {
                        let speed = (fan.rpm as f32 / 400.0).clamp(1.2, 12.0);
                        self.motion.fan_angles[idx] =
                            (self.motion.fan_angles[idx] + dt * speed) % std::f32::consts::TAU;
                    }
                }
                let gpu_rpm = snap
                    .gpu
                    .as_ref()
                    .and_then(|g| g.fan_rpm)
                    .unwrap_or(0);
                if gpu_rpm > 0 {
                    let speed = (gpu_rpm as f32 / 400.0).clamp(1.2, 12.0);
                    self.motion.fan_angles[7] =
                        (self.motion.fan_angles[7] + dt * speed) % std::f32::consts::TAU;
                }
            }
        }
    }

    fn is_animating(&self) -> bool {
        if self.ui_settings.reduced_motion {
            return self.toast.is_active();
        }
        self.dragged_point_idx.is_some() || self.canvas_hovered || self.toast.is_active()
    }

    fn schedule_adaptive_repaint(&self, ctx: &egui::Context) {
        if self.capture.is_some() {
            ctx.request_repaint();
            return;
        }
        let minimized = ctx.input(|i| i.viewport().minimized);
        if minimized == Some(true) {
            ctx.request_repaint_after(Duration::from_millis(1000));
            return;
        }
        if self.is_animating() {
            ctx.request_repaint_after(Duration::from_millis(16));
            return;
        }
        if self.ui_settings.reduced_motion {
            ctx.request_repaint_after(Duration::from_millis(self.polling_ui_ms()));
            return;
        }
        match self.tab {
            ActiveTab::Overview | ActiveTab::Fans | ActiveTab::PowerGpu => {
                ctx.request_repaint_after(Duration::from_millis(40));
            }
            ActiveTab::Settings => {
                ctx.request_repaint_after(Duration::from_millis(self.polling_ui_ms()));
            }
        }
    }

    fn step_capture(&mut self, ctx: &egui::Context) {
        let Some(mut ctrl) = self.capture.take() else {
            return;
        };

        if let Some(rx) = &ctrl.screenshot_rx {
            if let Ok(image) = rx.try_recv() {
                let step = ctrl.steps[ctrl.cursor];
                let path = ctrl.out_dir.join(step.filename());
                if let Err(err) = save_color_image_png(&path, &image) {
                    ctrl.set_error(format!("failed to save {}: {err}", path.display()));
                }
                ctrl.screenshot_rx = None;
                ctrl.requested_current = false;
                ctrl.cursor += 1;
                ctrl.settle_frames = 0;
                if ctrl.cursor >= ctrl.steps.len() {
                    self.capture = Some(ctrl);
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    return;
                }
            }
            self.capture = Some(ctrl);
            return;
        }

        if ctrl.cursor >= ctrl.steps.len() {
            self.capture = Some(ctrl);
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }

        let step = ctrl.steps[ctrl.cursor];
        if ctrl.settle_frames == 0 {
            self.tab = step.tab;
            self.ui_settings.theme = step.theme;
            self.ui_settings.reduced_motion = true;
            self.snap_motion_targets();
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(Vec2::new(
                step.width,
                step.height,
            )));
        }

        ctrl.settle_frames = ctrl.settle_frames.saturating_add(1);
        let cur_size = ctx.content_rect().size();
        let size_ok = (cur_size.x - step.width).abs() <= 4.0
            && (cur_size.y - step.height).abs() <= 4.0;

        if ((ctrl.settle_frames >= 3 && size_ok) || ctrl.settle_frames >= 10)
            && !ctrl.requested_current
        {
            let (tx, rx) = mpsc::channel();
            ctrl.screenshot_rx = Some(rx);
            ctrl.requested_current = true;
            ctx.request_screenshot(move |img| {
                let _ = tx.send(img);
            });
        }

        self.capture = Some(ctrl);
    }

    fn header_status(&self, palette: &ThemePalette) -> (&'static str, Color32) {
        let safety = self
            .latest_snapshot
            .as_ref()
            .map(|s| s.safety_state)
            .unwrap_or(SafetyState::ReadOnly);

        if safety == SafetyState::ThermalOverride {
            ("THERMAL OVERRIDE", palette.hot)
        } else if safety == SafetyState::WakeGrace {
            ("WAKE GRACE", palette.calm)
        } else if self.active_profile() == FanProfile::BiosAuto {
            ("BIOS AUTO", palette.readonly)
        } else if self.fan_write_enabled() && safety == SafetyState::Normal {
            ("ACTIVE PWM", palette.safe)
        } else {
            ("READ-ONLY", palette.warm)
        }
    }

    fn render_top_header(&mut self, ctx: &egui::Context, ui: &mut egui::Ui, palette: &ThemePalette) {
        egui::Frame::new()
            .fill(palette.bg_surface)
            .stroke(Stroke::new(1.0, palette.border_subtle))
            .inner_margin(egui::Margin::symmetric(14, 10))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    paint_icon(ui, 22.0, |p, r| {
                        draw_shield_icon(p, r, palette.accent, self.board_verified());
                    });

                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        ui.horizontal(|ui| {
                            ui.label(
                                egui::RichText::new("msi_lite")
                                    .size(16.0)
                                    .strong()
                                    .color(palette.text_primary),
                            );
                            ui.label(
                                egui::RichText::new(format!(
                                    "MS-7D20 • {}",
                                    self.super_io_chip()
                                ))
                                .size(12.0)
                                .color(palette.text_muted),
                            );
                        });
                    });

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Thu gọn Tray").clicked() {
                            self.notify_window_closing();
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }

                        // Quick Theme cycle button
                        let theme_label = match self.ui_settings.theme {
                            ThemeMode::Dark => "Dark",
                            ThemeMode::Light => "Light",
                            ThemeMode::System => "System",
                        };
                        let theme_btn = ui
                            .horizontal(|ui| {
                                let resp = ui.button(format!("     {theme_label}"));
                                let icon_rect = Rect::from_min_size(
                                    Pos2::new(resp.rect.min.x + 8.0, resp.rect.center().y - 6.0),
                                    Vec2::splat(12.0),
                                );
                                draw_theme_icon(
                                    ui.painter(),
                                    icon_rect,
                                    palette.text_secondary,
                                    self.ui_settings.theme,
                                );
                                resp
                            })
                            .inner;
                        if theme_btn.clicked() {
                            self.ui_settings.theme = match self.ui_settings.theme {
                                ThemeMode::Dark => ThemeMode::Light,
                                ThemeMode::Light => ThemeMode::System,
                                ThemeMode::System => ThemeMode::Dark,
                            };
                            self.send_command(UiCommand::UpdateUiSettings(self.ui_settings));
                            self.toast.show(
                                format!("Giao diện: {:?}", self.ui_settings.theme),
                                false,
                            );
                        }

                        if ui.button("BIOS Auto").clicked() {
                            self.send_command(UiCommand::RestoreBiosAuto);
                            self.toast.show("Đã chuyển quạt về BIOS Auto", false);
                        }

                        let (status_text, status_col) = self.header_status(palette);
                        let pulse = if self.ui_settings.reduced_motion {
                            None
                        } else {
                            Some(self.motion.pulse_phase)
                        };
                        status_pill(ui, status_col, status_text, pulse);
                    });
                });
            });
    }

    fn render_nav_rail(&mut self, ui: &mut egui::Ui, palette: &ThemePalette, dt: f32) {
        let rail_rect = ui.available_rect_before_wrap();
        let painter = ui.painter_at(rail_rect);
        painter.rect_filled(rail_rect, CornerRadius::ZERO, palette.bg_surface);
        painter.line_segment(
            [
                Pos2::new(rail_rect.max.x, rail_rect.min.y),
                Pos2::new(rail_rect.max.x, rail_rect.max.y),
            ],
            Stroke::new(1.0, palette.border_subtle),
        );

        ui.add_space(10.0);

        let mut item_rects = [Rect::NOTHING; 4];
        let mut clicked_tab = None;

        // First allocate button slots so we can paint sliding indicator pill behind active item
        let start_y = ui.cursor().min.y;
        let item_h = 38.0;
        let gap = 6.0;
        let pad_x = 10.0;
        let item_w = (NAV_RAIL_WIDTH - pad_x * 2.0).max(120.0);

        for (idx, _tab) in ActiveTab::ALL.iter().enumerate() {
            let y = start_y + idx as f32 * (item_h + gap);
            item_rects[idx] = Rect::from_min_size(
                Pos2::new(rail_rect.min.x + pad_x, y),
                Vec2::new(item_w, item_h),
            );
        }

        let target_y = item_rects[self.tab.index()].min.y;
        let cur_y = match self.motion.nav_pill_y {
            Some(y) => smooth_exp(y, target_y, 18.0, dt, self.ui_settings.reduced_motion),
            None => target_y,
        };
        self.motion.nav_pill_y = Some(cur_y);

        let active_pill_rect = Rect::from_min_size(
            Pos2::new(rail_rect.min.x + pad_x, cur_y),
            Vec2::new(item_w, item_h),
        );
        ui.painter().rect_filled(
            active_pill_rect,
            CornerRadius::same(CONTROL_RADIUS),
            palette.accent_soft,
        );
        ui.painter().rect_stroke(
            active_pill_rect,
            CornerRadius::same(CONTROL_RADIUS),
            Stroke::new(1.0, palette.accent),
            egui::StrokeKind::Inside,
        );

        // Left vertical accent indicator bar
        let bar_rect = Rect::from_min_size(
            Pos2::new(active_pill_rect.min.x + 3.0, active_pill_rect.min.y + 8.0),
            Vec2::new(3.0, item_h - 16.0),
        );
        ui.painter()
            .rect_filled(bar_rect, CornerRadius::same(2), palette.accent);

        for (idx, tab) in ActiveTab::ALL.iter().enumerate() {
            let rect = item_rects[idx];
            let resp = ui.allocate_rect(rect, Sense::click());
            let active = *tab == self.tab;
            if resp.hovered() && !active {
                ui.painter().rect_filled(
                    rect,
                    CornerRadius::same(CONTROL_RADIUS),
                    palette.bg_elevated,
                );
            }
            let fg = if active {
                palette.text_primary
            } else if resp.hovered() {
                palette.text_secondary
            } else {
                palette.text_muted
            };

            let icon_rect = Rect::from_min_size(
                Pos2::new(rect.min.x + 12.0, rect.center().y - 8.0),
                Vec2::splat(16.0),
            );
            match tab {
                ActiveTab::Overview => draw_board_icon(ui.painter(), icon_rect, fg),
                ActiveTab::Fans => {
                    draw_fan_icon(ui.painter(), icon_rect, fg, self.motion.fan_angles[0])
                }
                ActiveTab::PowerGpu => draw_power_icon(ui.painter(), icon_rect, fg),
                ActiveTab::Settings => draw_settings_icon(ui.painter(), icon_rect, fg),
            }

            ui.painter().text(
                Pos2::new(icon_rect.max.x + 10.0, rect.center().y),
                egui::Align2::LEFT_CENTER,
                tab.label(),
                FontId::proportional(13.5),
                fg,
            );

            if resp.clicked() {
                clicked_tab = Some(*tab);
            }
        }

        if let Some(next) = clicked_tab {
            self.tab = next;
        }

        // Bottom diagnostics summary anchored at bottom of rail
        let footer_rect = Rect::from_min_max(
            Pos2::new(rail_rect.min.x + 10.0, rail_rect.max.y - 86.0),
            Pos2::new(rail_rect.max.x - 10.0, rail_rect.max.y - 10.0),
        );
        if footer_rect.min.y > item_rects[3].max.y + 12.0 {
            let p = ui.painter_at(footer_rect);
            p.rect_filled(
                footer_rect,
                CornerRadius::same(PILL_RADIUS),
                palette.bg_elevated,
            );
            p.rect_stroke(
                footer_rect,
                CornerRadius::same(PILL_RADIUS),
                Stroke::new(1.0, palette.border_subtle),
                egui::StrokeKind::Inside,
            );
            let backend = self
                .latest_snapshot
                .as_ref()
                .map(|s| s.backend_kind.to_string())
                .unwrap_or_else(|| "Hybrid".to_string());
            let pawnio = self
                .latest_snapshot
                .as_ref()
                .map(|s| s.pawnio_ready)
                .unwrap_or(false);
            let admin = self
                .latest_snapshot
                .as_ref()
                .map(|s| s.is_admin)
                .unwrap_or(false);

            p.text(
                Pos2::new(footer_rect.min.x + 10.0, footer_rect.min.y + 14.0),
                egui::Align2::LEFT_CENTER,
                format!("Backend: {backend}"),
                FontId::monospace(11.0),
                palette.text_secondary,
            );
            p.text(
                Pos2::new(footer_rect.min.x + 10.0, footer_rect.min.y + 34.0),
                egui::Align2::LEFT_CENTER,
                if pawnio {
                    "PawnIO: Ready"
                } else {
                    "PawnIO: Standby"
                },
                FontId::monospace(11.0),
                if pawnio { palette.safe } else { palette.readonly },
            );
            p.text(
                Pos2::new(footer_rect.min.x + 10.0, footer_rect.min.y + 54.0),
                egui::Align2::LEFT_CENTER,
                if admin { "Quyền: Admin" } else { "Quyền: User" },
                FontId::monospace(11.0),
                if admin { palette.calm } else { palette.text_muted },
            );
        }
    }

    fn render_banners(&mut self, ui: &mut egui::Ui, palette: &ThemePalette) {
        if let Some(snap) = &self.latest_snapshot {
            if !snap.conflict_apps.is_empty() {
                egui::Frame::new()
                    .fill(palette.warning_bg)
                    .stroke(Stroke::new(1.0, palette.warm))
                    .corner_radius(CornerRadius::same(PILL_RADIUS))
                    .inner_margin(egui::Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        ui.label(
                            egui::RichText::new(format!(
                                "Cảnh báo xung đột phần mềm quạt: {} đang chạy. Khuyến nghị tắt để tránh tranh chấp Super I/O.",
                                snap.conflict_apps.join(", ")
                            ))
                            .size(12.0)
                            .color(palette.text_primary),
                        );
                    });
                ui.add_space(6.0);
            }
        }

        if let Some(err) = self.last_error.clone() {
            egui::Frame::new()
                .fill(palette.error_bg)
                .stroke(Stroke::new(1.0, palette.hot))
                .corner_radius(CornerRadius::same(PILL_RADIUS))
                .inner_margin(egui::Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(err)
                                .size(12.0)
                                .color(palette.text_primary),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Đóng").clicked() {
                                self.last_error = None;
                            }
                        });
                    });
                });
            ui.add_space(6.0);
        }
    }

    fn render_overview_tab(&mut self, ui: &mut egui::Ui, palette: &ThemePalette, dt: f32) {
        let snap = self.latest_snapshot.clone();
        let avail_w = ui.available_width();
        let cols = if avail_w >= 680.0 { 4 } else { 2 };

        // 4 KPI Cards with smooth radial arc gauges
        let gap = 8.0;
        let card_w = ((avail_w - gap * (cols as f32 - 1.0)) / cols as f32).max(150.0);

        let cpu_temp = snap.as_ref().and_then(|s| s.cpu_temp_c);
        let cpu_usage = snap.as_ref().map(|s| s.cpu_usage_pct).unwrap_or(0.0);
        let gpu_ref = snap.as_ref().and_then(|s| s.gpu.as_ref());
        let gpu_temp = gpu_ref.and_then(|g| g.temp_c);
        let gpu_util = gpu_ref.and_then(|g| g.utilization_pct);
        let ram_used = snap.as_ref().map(|s| s.ram_used_mb).unwrap_or(0);
        let ram_total = snap.as_ref().map(|s| s.ram_total_mb).unwrap_or(0);
        let mobo_temp = snap.as_ref().and_then(|s| s.mobo_temp_c);
        let target_duty = snap.as_ref().and_then(|s| s.target_duty_pct);

        let render_kpi = |ui: &mut egui::Ui,
                          title: &str,
                          sub: String,
                          gauge_frac: f32,
                          gauge_val: String,
                          gauge_unit: &str,
                          accent: Color32,
                          icon_fn: &dyn Fn(&egui::Painter, Rect)| {
            ui.allocate_ui_with_layout(
                Vec2::new(card_w, 134.0),
                egui::Layout::top_down(egui::Align::Center),
                |ui| {
                    card_frame(ui, palette, |ui| {
                        ui.set_min_width(card_w - 26.0);
                        ui.horizontal(|ui| {
                            paint_icon(ui, 16.0, icon_fn);
                            ui.label(
                                egui::RichText::new(title)
                                    .size(12.5)
                                    .strong()
                                    .color(palette.text_secondary),
                            );
                        });
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            draw_radial_gauge(
                                ui,
                                palette,
                                68.0,
                                gauge_frac,
                                accent,
                                &gauge_val,
                                gauge_unit,
                            );
                            ui.add_space(4.0);
                            ui.vertical(|ui| {
                                ui.add_space(10.0);
                                ui.label(
                                    egui::RichText::new(sub)
                                        .font(FontId::monospace(11.5))
                                        .color(palette.text_secondary),
                                );
                            });
                        });
                    });
                },
            );
        };

        let cpu_col = temp_color(palette, cpu_temp);
        let gpu_col = temp_color(palette, gpu_temp);
        let ram_col = if self.motion.ram_arc > 0.85 {
            palette.warm
        } else {
            palette.calm
        };
        let sys_col = safety_color(
            palette,
            snap.as_ref()
                .map(|s| s.safety_state)
                .unwrap_or(SafetyState::ReadOnly),
        );

        let draw_cards_row = |ui: &mut egui::Ui, start: usize, end: usize| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for idx in start..end {
                    match idx {
                        0 => render_kpi(
                            ui,
                            "CPU i5-11400F",
                            format!("Tải: {cpu_usage:.0}%\n{}", self.super_io_chip()),
                            self.motion.cpu_arc,
                            fmt_temp_short(cpu_temp),
                            "°C",
                            cpu_col,
                            &|p, r| draw_cpu_icon(p, r, cpu_col),
                        ),
                        1 => render_kpi(
                            ui,
                            "GPU GTX 1660 Ti",
                            format!(
                                "Tải: {}\n{} MHz",
                                gpu_util.map(|u| format!("{u}%")).unwrap_or_else(|| "N/A".into()),
                                gpu_ref
                                    .and_then(|g| g.clock_mhz)
                                    .map(|c| c.to_string())
                                    .unwrap_or_else(|| "--".into())
                            ),
                            self.motion.gpu_arc,
                            fmt_temp_short(gpu_temp),
                            "°C",
                            gpu_col,
                            &|p, r| draw_gpu_icon(p, r, gpu_col),
                        ),
                        2 => render_kpi(
                            ui,
                            "RAM 16 GB",
                            format!(
                                "{:.1}/{:.1} GB\n{} MB",
                                ram_used as f32 / 1024.0,
                                ram_total as f32 / 1024.0,
                                ram_used
                            ),
                            self.motion.ram_arc,
                            format!("{:.0}", self.motion.ram_arc * 100.0),
                            "%",
                            ram_col,
                            &|p, r| draw_ram_icon(p, r, ram_col),
                        ),
                        _ => render_kpi(
                            ui,
                            "Bo mạch & Hệ thống",
                            format!(
                                "Board: {}\nDuty: {}",
                                fmt_temp(mobo_temp),
                                target_duty
                                    .map(|d| format!("{d}%"))
                                    .unwrap_or_else(|| "BIOS".into())
                            ),
                            self.motion.duty_arc,
                            target_duty
                                .map(|d| format!("{d}"))
                                .unwrap_or_else(|| "AUTO".into()),
                            if target_duty.is_some() { "% PWM" } else { "BIOS" },
                            sys_col,
                            &|p, r| draw_board_icon(p, r, sys_col),
                        ),
                    }
                }
            });
        };

        if cols == 4 {
            draw_cards_row(ui, 0, 4);
        } else {
            draw_cards_row(ui, 0, 2);
            ui.add_space(6.0);
            draw_cards_row(ui, 2, 4);
        }

        ui.add_space(8.0);

        // Quick Profile Segmented Control
        card_frame(ui, palette, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Chế độ Quạt nhanh")
                        .size(13.0)
                        .strong()
                        .color(palette.text_primary),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        egui::RichText::new(if self.fan_write_enabled() {
                            "PWM Active"
                        } else {
                            "Mô phỏng an toàn (Read-Only)"
                        })
                        .size(11.5)
                        .color(palette.text_muted),
                    );
                });
            });
            ui.add_space(6.0);
            let active_profile = self.active_profile();
            if let Some(chosen) = segmented_profile_bar(
                ui,
                palette,
                active_profile,
                &mut self.motion.profile_pill,
                dt,
                self.ui_settings.reduced_motion,
            ) {
                self.send_command(UiCommand::SetProfile(chosen));
                self.toast.show(format!("Đã chọn cấu hình {chosen}"), false);
            }
        });

        ui.add_space(8.0);

        // Live Dual Sparkline (CPU°C + GPU°C)
        card_frame(ui, palette, |ui| {
            ui.horizontal(|ui| {
                paint_icon(ui, 15.0, |p, r| {
                    draw_thermometer_icon(p, r, palette.calm, self.motion.cpu_arc);
                });
                ui.label(
                    egui::RichText::new("Biểu đồ nhiệt độ trực tiếp (90 mẫu)")
                        .size(13.0)
                        .strong(),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        egui::RichText::new(format!("■ GPU {}", fmt_temp(gpu_temp)))
                            .font(FontId::monospace(11.5))
                            .color(palette.safe),
                    );
                    ui.add_space(8.0);
                    ui.label(
                        egui::RichText::new(format!("■ CPU {}", fmt_temp(cpu_temp)))
                            .font(FontId::monospace(11.5))
                            .color(palette.calm),
                    );
                });
            });
            ui.add_space(6.0);
            draw_dual_sparkline(
                ui,
                palette,
                &self.sparkline,
                112.0,
                SparklineSeries {
                    label: "CPU",
                    unit: "°C",
                    color: palette.calm,
                    min_y: 25.0,
                    max_y: 95.0,
                    value_fn: |s| s.cpu_temp_c,
                },
                Some(SparklineSeries {
                    label: "GPU",
                    unit: "°C",
                    color: palette.safe,
                    min_y: 25.0,
                    max_y: 95.0,
                    value_fn: |s| s.gpu_temp_c,
                }),
            );
        });

        ui.add_space(8.0);

        // Fan Cards row: Quạt Mainboard vs GPU Fan1
        card_frame(ui, palette, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Tốc độ Quạt — Mainboard vs GPU Fan1")
                        .size(13.0)
                        .strong(),
                );
            });
            ui.add_space(6.0);

            let mobo_fans: Vec<FanReading> = snap
                .as_ref()
                .map(|s| {
                    s.fan_rpm
                        .iter()
                        .filter(|f| f.source == FanSource::Motherboard)
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();

            let gpu_fan_rpm = gpu_ref.and_then(|g| g.fan_rpm);
            let gpu_fan_pct = gpu_ref.and_then(|g| g.fan_pct);

            let mut fan_cards: Vec<FanCardSpec> = Vec::new();
            if mobo_fans.is_empty() {
                fan_cards.push(FanCardSpec {
                    title: "Quạt Mainboard".to_string(),
                    rpm: None,
                    duty_pct: None,
                    angle_rad: self.motion.fan_angles[0],
                    editable: false,
                    badge_text: "Chờ Super I/O",
                });
            } else {
                for (idx, fan) in mobo_fans.iter().enumerate() {
                    let editable = self.fan_write_enabled() && fan.verified_pwm;
                    let badge_label = if editable {
                        "Verified PWM"
                    } else {
                        "Read-Only"
                    };
                    fan_cards.push(FanCardSpec {
                        title: format!("{} (CH{})", fan.label, fan.channel),
                        rpm: Some(fan.rpm),
                        duty_pct: fan.duty_pct,
                        angle_rad: self.motion.fan_angles[idx.min(6)],
                        editable,
                        badge_text: badge_label,
                    });
                }
            }
            let gpu_badge = if gpu_fan_rpm == Some(0) {
                "Zero-RPM • NVML"
            } else {
                "NVML Read-Only"
            };
            fan_cards.push(FanCardSpec {
                title: "GPU Fan1 (GTX 1660 Ti)".to_string(),
                rpm: gpu_fan_rpm,
                duty_pct: gpu_fan_pct.map(|p| p.min(100) as u8),
                angle_rad: self.motion.fan_angles[7],
                editable: false,
                badge_text: gpu_badge,
            });
            render_fan_cards_grid(ui, palette, &fan_cards);
        });
    }

    fn render_fans_tab(&mut self, ui: &mut egui::Ui, palette: &ThemePalette) {
        let safety_floor = self.draft_curve.safety_floor_pct.max(MIN_SAFETY_FLOOR_PCT);
        self.draft_curve.safety_floor_pct = safety_floor;
        enforce_curve_floor(&mut self.draft_curve.points, safety_floor);

        let snap = self.latest_snapshot.clone();
        let mobo_fans: Vec<FanReading> = snap
            .as_ref()
            .map(|s| {
                s.fan_rpm
                    .iter()
                    .filter(|f| f.source == FanSource::Motherboard)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let gpu_ref = snap.as_ref().and_then(|s| s.gpu.as_ref());

        // Channel list card (Mainboard vs GPU Fan1)
        card_frame(ui, palette, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Kênh Quạt Mainboard & GPU Telemetry")
                        .size(13.0)
                        .strong(),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        egui::RichText::new("Kênh chưa xác thực PWM hoặc 0 RPM bị khóa Read-Only")
                            .size(11.5)
                            .color(palette.text_muted),
                    );
                });
            });
            ui.add_space(6.0);

            let mut fan_cards: Vec<FanCardSpec> = Vec::new();
            for (idx, fan) in mobo_fans.iter().enumerate() {
                let active_editable =
                    self.fan_write_enabled() && fan.verified_pwm && fan.rpm > 0;
                let badge_text = if active_editable {
                    "Editable PWM"
                } else {
                    "Locked Read-Only"
                };
                fan_cards.push(FanCardSpec {
                    title: format!("{} • Mainboard", fan.label),
                    rpm: Some(fan.rpm),
                    duty_pct: fan.duty_pct,
                    angle_rad: self.motion.fan_angles[idx.min(6)],
                    editable: active_editable,
                    badge_text,
                });
            }
            fan_cards.push(FanCardSpec {
                title: "GPU Fan1 • NVML".to_string(),
                rpm: gpu_ref.and_then(|g| g.fan_rpm),
                duty_pct: gpu_ref.and_then(|g| g.fan_pct.map(|p| p.min(100) as u8)),
                angle_rad: self.motion.fan_angles[7],
                editable: false,
                badge_text: "Read-Only Telemetry",
            });
            render_fan_cards_grid(ui, palette, &fan_cards);
        });

        ui.add_space(8.0);

        // Interactive Painter Fan Curve Editor
        card_frame(ui, palette, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Đồ thị Fan Curve tương tác")
                        .size(13.0)
                        .strong(),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("+ Thêm điểm").clicked() && self.draft_curve.points.len() < 10 {
                        let new_point = suggest_next_point(&self.draft_curve.points, safety_floor);
                        self.draft_curve.points.push(new_point);
                        sort_curve_points(&mut self.draft_curve.points);
                    }
                    ui.label(
                        egui::RichText::new(format!(
                            "{:.0}°C → {:.0}% | Ramp-down: {}s",
                            self.motion.op_dot_temp,
                            self.motion.op_dot_duty,
                            self.draft_curve.ramp_down_delay_secs
                        ))
                        .font(FontId::monospace(11.5))
                        .color(palette.text_secondary),
                    );
                });
            });
            ui.add_space(6.0);
            self.render_curve_canvas(ui, palette, safety_floor);
        });

        ui.add_space(8.0);

        // Points + Sliders
        ui.columns(2, |cols| {
            card_frame(&mut cols[0], palette, |ui| {
                ui.label(
                    egui::RichText::new("Điểm điều khiển (Control Points)")
                        .size(13.0)
                        .strong(),
                );
                ui.add_space(4.0);
                let mut remove_idx: Option<usize> = None;
                let count = self.draft_curve.points.len();
                for (idx, pt) in self.draft_curve.points.iter_mut().enumerate().take(count) {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(format!("#{}", idx + 1))
                                .font(FontId::monospace(12.0))
                                .color(palette.text_muted),
                        );
                        let mut temp = pt.temp_c;
                        let mut duty = pt.duty_pct as f32;
                        if ui
                            .add(
                                egui::DragValue::new(&mut temp)
                                    .range(CURVE_TEMP_MIN..=CURVE_TEMP_MAX)
                                    .speed(0.5)
                                    .suffix(" °C"),
                            )
                            .changed()
                        {
                            pt.temp_c = temp.round();
                        }
                        if ui
                            .add(
                                egui::DragValue::new(&mut duty)
                                    .range(safety_floor as f32..=100.0)
                                    .speed(1.0)
                                    .suffix(" %"),
                            )
                            .changed()
                        {
                            pt.duty_pct = (duty.round() as u8).clamp(safety_floor, 100);
                        }
                        if count > 2 && ui.small_button("✕").clicked() {
                            remove_idx = Some(idx);
                        }
                    });
                }
                if let Some(idx) = remove_idx {
                    self.draft_curve.points.remove(idx);
                }
                sort_curve_points(&mut self.draft_curve.points);
            });

            card_frame(&mut cols[1], palette, |ui| {
                ui.label(
                    egui::RichText::new("Tham số an toàn & Trễ hạ tốc")
                        .size(13.0)
                        .strong(),
                );
                ui.add_space(4.0);
                ui.add(
                    egui::Slider::new(&mut self.draft_curve.hysteresis_c, 0.0..=15.0)
                        .step_by(0.5)
                        .text("Hysteresis (°C)"),
                );
                ui.add(
                    egui::Slider::new(&mut self.draft_curve.ramp_down_delay_secs, 0..=60)
                        .text("Ramp-down delay (s)"),
                );
                ui.add(
                    egui::Slider::new(
                        &mut self.draft_curve.safety_floor_pct,
                        MIN_SAFETY_FLOOR_PCT..=80,
                    )
                    .text("Safety floor (%)"),
                );
                ui.add(
                    egui::Slider::new(&mut self.draft_polling.wake_grace_secs, 0..=30)
                        .text("Wake grace (s)"),
                );
            });
        });

        ui.add_space(8.0);

        ui.horizontal(|ui| {
            if ui
                .button(egui::RichText::new("Lưu & Áp dụng").strong())
                .clicked()
            {
                let mut curve = self.draft_curve.clone();
                curve.safety_floor_pct = curve.safety_floor_pct.max(MIN_SAFETY_FLOOR_PCT);
                enforce_curve_floor(&mut curve.points, curve.safety_floor_pct);
                sort_curve_points(&mut curve.points);
                self.draft_curve = curve.clone();

                self.send_command(UiCommand::UpdateCurve(curve));
                self.send_command(UiCommand::UpdatePolling(self.draft_polling));
                self.toast.show("Đã lưu & áp dụng Fan Curve", false);
            }

            if ui.button("Hoàn tác").clicked() {
                if let Some(init) = &self.state_init {
                    self.draft_curve = normalize_curve(init.curve.clone());
                    self.draft_polling = init.polling;
                    self.toast.show("Đã hoàn tác về cấu hình đã lưu", false);
                }
            }

            if ui.button("BIOS Auto").clicked() {
                self.send_command(UiCommand::RestoreBiosAuto);
                self.toast.show("Đã gửi lệnh trả quạt về BIOS Auto", false);
            }
        });
    }

    fn render_curve_canvas(
        &mut self,
        ui: &mut egui::Ui,
        palette: &ThemePalette,
        safety_floor: u8,
    ) {
        let desired_size = Vec2::new(ui.available_width().max(320.0), 220.0);
        let (outer_rect, response) = ui.allocate_exact_size(desired_size, Sense::click_and_drag());
        self.canvas_hovered = response.hovered();
        let painter = ui.painter_at(outer_rect);

        painter.rect_filled(outer_rect, CornerRadius::same(PILL_RADIUS), palette.bg_base);
        painter.rect_stroke(
            outer_rect,
            CornerRadius::same(PILL_RADIUS),
            Stroke::new(1.0, palette.border_subtle),
            egui::StrokeKind::Inside,
        );

        let pad_left = 42.0;
        let pad_right = 16.0;
        let pad_top = 14.0;
        let pad_bottom = 26.0;
        let plot_rect = Rect::from_min_max(
            Pos2::new(outer_rect.min.x + pad_left, outer_rect.min.y + pad_top),
            Pos2::new(outer_rect.max.x - pad_right, outer_rect.max.y - pad_bottom),
        );

        let to_screen = |temp_c: f32, duty_pct: f32| -> Pos2 {
            let tx = ((temp_c - CURVE_TEMP_MIN) / (CURVE_TEMP_MAX - CURVE_TEMP_MIN)).clamp(0.0, 1.0);
            let ty = (duty_pct / 100.0).clamp(0.0, 1.0);
            Pos2::new(
                plot_rect.min.x + tx * plot_rect.width(),
                plot_rect.max.y - ty * plot_rect.height(),
            )
        };

        let from_screen = |pos: Pos2| -> (f32, u8) {
            let tx = ((pos.x - plot_rect.min.x) / plot_rect.width()).clamp(0.0, 1.0);
            let ty = ((plot_rect.max.y - pos.y) / plot_rect.height()).clamp(0.0, 1.0);
            let temp_c = (CURVE_TEMP_MIN + tx * (CURVE_TEMP_MAX - CURVE_TEMP_MIN)).round();
            let duty_pct = ((ty * 100.0).round() as u8).clamp(safety_floor, 100);
            (temp_c, duty_pct)
        };

        // Calm (<60°C), Warm (60-79°C), Hot (>=80°C) background bands
        let x60 = to_screen(60.0, 0.0).x;
        let x80 = to_screen(80.0, 0.0).x;
        let x88 = to_screen(THERMAL_OVERRIDE_TEMP_C, 0.0).x;

        painter.rect_filled(
            Rect::from_min_max(plot_rect.min, Pos2::new(x60, plot_rect.max.y)),
            CornerRadius::ZERO,
            Color32::from_rgba_unmultiplied(
                palette.calm.r(),
                palette.calm.g(),
                palette.calm.b(),
                if palette.is_dark { 26 } else { 18 },
            ),
        );
        painter.rect_filled(
            Rect::from_min_max(Pos2::new(x60, plot_rect.min.y), Pos2::new(x80, plot_rect.max.y)),
            CornerRadius::ZERO,
            Color32::from_rgba_unmultiplied(
                palette.warm.r(),
                palette.warm.g(),
                palette.warm.b(),
                if palette.is_dark { 20 } else { 16 },
            ),
        );
        painter.rect_filled(
            Rect::from_min_max(Pos2::new(x80, plot_rect.min.y), plot_rect.max),
            CornerRadius::ZERO,
            Color32::from_rgba_unmultiplied(
                palette.hot.r(),
                palette.hot.g(),
                palette.hot.b(),
                if palette.is_dark { 20 } else { 18 },
            ),
        );

        // Gridlines & axis labels (drawn BEFORE overlay labels so lines never cut across text)
        let grid_stroke = Stroke::new(1.0, palette.grid_line);
        let font = FontId::monospace(10.5);

        for duty in (0..=100).step_by(20) {
            let y = to_screen(CURVE_TEMP_MIN, duty as f32).y;
            painter.line_segment(
                [Pos2::new(plot_rect.min.x, y), Pos2::new(plot_rect.max.x, y)],
                grid_stroke,
            );
            painter.text(
                Pos2::new(outer_rect.min.x + 6.0, y),
                egui::Align2::LEFT_CENTER,
                format!("{duty}%"),
                font.clone(),
                palette.text_muted,
            );
        }
        for temp in (20..=100).step_by(10) {
            let x = to_screen(temp as f32, 0.0).x;
            painter.line_segment(
                [Pos2::new(x, plot_rect.min.y), Pos2::new(x, plot_rect.max.y)],
                grid_stroke,
            );
            painter.text(
                Pos2::new(x, outer_rect.max.y - 6.0),
                egui::Align2::CENTER_BOTTOM,
                format!("{temp}°"),
                font.clone(),
                palette.text_muted,
            );
        }

        // >= 88°C 100% thermal override marker (placed inside >=88°C red zone at 52% duty with opaque pill)
        painter.rect_filled(
            Rect::from_min_max(Pos2::new(x88, plot_rect.min.y), plot_rect.max),
            CornerRadius::ZERO,
            Color32::from_rgba_unmultiplied(palette.hot.r(), palette.hot.g(), palette.hot.b(), 26),
        );
        painter.line_segment(
            [Pos2::new(x88, plot_rect.min.y), Pos2::new(x88, plot_rect.max.y)],
            Stroke::new(1.4, palette.hot),
        );
        let override_pill = Rect::from_min_size(
            Pos2::new(
                (x88 + 4.0).min(plot_rect.max.x - 84.0),
                to_screen(88.0, 52.0).y - 11.0,
            ),
            Vec2::new(78.0, 22.0),
        );
        painter.rect_filled(
            override_pill,
            CornerRadius::same(6),
            Color32::from_rgba_unmultiplied(
                palette.bg_surface.r(),
                palette.bg_surface.g(),
                palette.bg_surface.b(),
                235,
            ),
        );
        painter.rect_stroke(
            override_pill,
            CornerRadius::same(6),
            Stroke::new(1.0, palette.hot),
            egui::StrokeKind::Inside,
        );
        painter.text(
            override_pill.center(),
            egui::Align2::CENTER_CENTER,
            "≥88° → 100%",
            FontId::monospace(10.0),
            palette.hot,
        );

        // Safety floor band + clear label
        let floor_y = to_screen(CURVE_TEMP_MIN, safety_floor as f32).y;
        painter.rect_filled(
            Rect::from_min_max(Pos2::new(plot_rect.min.x, floor_y), plot_rect.max),
            CornerRadius::ZERO,
            Color32::from_rgba_unmultiplied(palette.warm.r(), palette.warm.g(), palette.warm.b(), 22),
        );
        painter.line_segment(
            [Pos2::new(plot_rect.min.x, floor_y), Pos2::new(plot_rect.max.x, floor_y)],
            Stroke::new(1.2, palette.warm),
        );
        painter.text(
            Pos2::new(plot_rect.min.x + 8.0, floor_y - 4.0),
            egui::Align2::LEFT_BOTTOM,
            format!("Floor ≥ {safety_floor}%"),
            FontId::monospace(10.0),
            palette.warm,
        );

        // Compact legend pill in top-left corner of plot
        let legend_rect = Rect::from_min_size(
            Pos2::new(plot_rect.min.x + 8.0, plot_rect.min.y + 6.0),
            Vec2::new(340.0_f32.min(plot_rect.width() - 120.0), 20.0),
        );
        painter.rect_filled(
            legend_rect,
            CornerRadius::same(6),
            Color32::from_rgba_unmultiplied(
                palette.bg_surface.r(),
                palette.bg_surface.g(),
                palette.bg_surface.b(),
                215,
            ),
        );
        painter.text(
            Pos2::new(legend_rect.min.x + 8.0, legend_rect.center().y),
            egui::Align2::LEFT_CENTER,
            format!("Calm <60° • Warm 60–79° • Hot ≥80° | Dải mờ: ±{:.0}°C Hyst", self.draft_curve.hysteresis_c),
            FontId::proportional(10.0),
            palette.text_secondary,
        );

        // Pointer drag interaction (non-crossing strictly increasing temp_c)
        if response.drag_started() {
            if let Some(pointer) = response.interact_pointer_pos() {
                let mut closest: Option<(usize, f32)> = None;
                for (i, pt) in self.draft_curve.points.iter().enumerate() {
                    let screen_pt = to_screen(pt.temp_c, pt.duty_pct as f32);
                    let dist = screen_pt.distance(pointer);
                    if dist <= 16.0 && closest.is_none_or(|(_, best)| dist < best) {
                        closest = Some((i, dist));
                    }
                }
                self.dragged_point_idx = closest.map(|(i, _)| i);
            }
        }
        if response.drag_stopped() {
            self.dragged_point_idx = None;
        }
        if response.dragged() {
            if let (Some(idx), Some(pointer)) =
                (self.dragged_point_idx, response.interact_pointer_pos())
            {
                if idx < self.draft_curve.points.len() {
                    let (mut new_temp, new_duty) = from_screen(pointer);
                    let min_temp = if idx > 0 {
                        self.draft_curve.points[idx - 1].temp_c + 1.0
                    } else {
                        CURVE_TEMP_MIN
                    };
                    let max_temp = if idx + 1 < self.draft_curve.points.len() {
                        self.draft_curve.points[idx + 1].temp_c - 1.0
                    } else {
                        CURVE_TEMP_MAX
                    };
                    new_temp = new_temp.clamp(min_temp, max_temp.max(min_temp));
                    self.draft_curve.points[idx] = FanCurvePoint {
                        temp_c: new_temp,
                        duty_pct: new_duty,
                    };
                }
            }
        }

        // Shaded hysteresis band around curve
        let hyst = self.draft_curve.hysteresis_c.max(0.0);
        if hyst > 0.1 && self.draft_curve.points.len() >= 2 {
            let mut mesh = egui::Mesh::default();
            let band_col = Color32::from_rgba_unmultiplied(
                palette.accent.r(),
                palette.accent.g(),
                palette.accent.b(),
                30,
            );
            const STEPS: usize = 32;
            for i in 0..=STEPS {
                let t = CURVE_TEMP_MIN
                    + (i as f32 / STEPS as f32) * (CURVE_TEMP_MAX - CURVE_TEMP_MIN);
                let d_upper = interpolate_curve(&self.draft_curve.points, t + hyst)
                    .max(safety_floor as f32);
                let d_lower = interpolate_curve(&self.draft_curve.points, t - hyst)
                    .max(safety_floor as f32);
                mesh.colored_vertex(to_screen(t, d_upper), band_col);
                mesh.colored_vertex(to_screen(t, d_lower), band_col);
            }
            for i in 0..STEPS {
                let base = (i * 2) as u32;
                mesh.add_triangle(base, base + 1, base + 2);
                mesh.add_triangle(base + 1, base + 3, base + 2);
            }
            painter.add(egui::Shape::mesh(mesh));
        }

        // Curve polyline
        let screen_points: Vec<Pos2> = self
            .draft_curve
            .points
            .iter()
            .map(|p| to_screen(p.temp_c, p.duty_pct as f32))
            .collect();
        if screen_points.len() >= 2 {
            painter.add(egui::Shape::line(
                screen_points.clone(),
                Stroke::new(2.4, palette.accent),
            ));
        }

        // Smooth animated operating-point dot tracking (cpu_temp_c, active/target duty)
        let op_pos = to_screen(self.motion.op_dot_temp, self.motion.op_dot_duty);
        painter.line_segment(
            [
                Pos2::new(op_pos.x, plot_rect.min.y),
                Pos2::new(op_pos.x, plot_rect.max.y),
            ],
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(palette.safe.r(), palette.safe.g(), palette.safe.b(), 140)),
        );
        painter.circle_filled(
            op_pos,
            10.0,
            Color32::from_rgba_unmultiplied(palette.safe.r(), palette.safe.g(), palette.safe.b(), 52),
        );
        painter.circle_filled(op_pos, 5.2, palette.safe);
        painter.circle_stroke(op_pos, 5.2, Stroke::new(1.5, palette.bg_base));

        // Rounded draggable control nodes
        for (idx, pt) in self.draft_curve.points.iter().enumerate() {
            let pos = screen_points[idx];
            let active = self.dragged_point_idx == Some(idx);
            let radius = if active { 7.5 } else { 6.0 };
            painter.circle_filled(pos, radius, palette.accent);
            painter.circle_stroke(pos, radius, Stroke::new(1.8, palette.bg_base));
            painter.text(
                Pos2::new(pos.x, pos.y - 11.0),
                egui::Align2::CENTER_BOTTOM,
                format!("{:.0}°/{}%", pt.temp_c, pt.duty_pct),
                font.clone(),
                palette.text_primary,
            );
        }
    }

    fn render_power_gpu_tab(&mut self, ui: &mut egui::Ui, palette: &ThemePalette) {
        let snap = self.latest_snapshot.clone();
        let plans = self
            .state_init
            .as_ref()
            .map(|s| s.power_plans.clone())
            .unwrap_or_default();

        // Windows Power Plan selector cards
        card_frame(ui, palette, |ui| {
            ui.horizontal(|ui| {
                paint_icon(ui, 16.0, |p, r| draw_power_icon(p, r, palette.warm));
                ui.label(
                    egui::RichText::new("Windows Power Plan (Chuyển đổi tức thì)")
                        .size(13.0)
                        .strong(),
                );
            });
            ui.add_space(6.0);

            if plans.is_empty() {
                ui.label(
                    egui::RichText::new("Đang tải danh sách Windows Power Plan...")
                        .color(palette.text_muted),
                );
            } else {
                let avail = ui.available_width();
                let cols = if avail >= 640.0 { 3 } else { 2 };
                let gap = 8.0;
                let card_w = ((avail - gap * (cols as f32 - 1.0)) / cols as f32).max(160.0);
                let mut chosen: Option<(String, String)> = None;
                for row in plans.chunks(cols) {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        for plan in row {
                            let is_active = plan.guid == self.selected_power_plan_guid
                                || (self.selected_power_plan_guid.is_empty() && plan.active);
                            let bg = if is_active {
                                palette.accent_soft
                            } else {
                                palette.bg_elevated
                            };
                            let stroke = if is_active {
                                Stroke::new(1.2, palette.accent)
                            } else {
                                Stroke::new(1.0, palette.border_subtle)
                            };
                            let resp = egui::Frame::new()
                                .fill(bg)
                                .stroke(stroke)
                                .corner_radius(CornerRadius::same(CONTROL_RADIUS))
                                .inner_margin(egui::Margin::same(10))
                                .show(ui, |ui| {
                                    ui.vertical(|ui| {
                                        ui.set_width((card_w - 22.0).max(140.0));
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                egui::RichText::new(&plan.name)
                                                    .size(12.5)
                                                    .strong()
                                                    .color(palette.text_primary),
                                            );
                                            if is_active {
                                                ui.with_layout(
                                                    egui::Layout::right_to_left(egui::Align::Center),
                                                    |ui| {
                                                        status_pill(ui, palette.safe, "Active", None);
                                                    },
                                                );
                                            }
                                        });
                                        ui.add_space(2.0);
                                        ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(power_plan_subtitle(&plan.name))
                                                    .size(11.0)
                                                    .color(palette.text_muted),
                                            )
                                            .wrap(),
                                        );
                                    });
                                })
                                .response
                                .interact(Sense::click());
                            if resp.clicked() {
                                chosen = Some((plan.guid.clone(), plan.name.clone()));
                            }
                        }
                    });
                    ui.add_space(4.0);
                }
                if let Some((guid, name)) = chosen {
                    self.selected_power_plan_guid = guid.clone();
                    self.send_command(UiCommand::SetPowerPlan(guid));
                    self.toast.show(format!("Đã kích hoạt Power Plan: {name}"), false);
                }
            }
        });

        ui.add_space(8.0);

        // Detailed GTX 1660 Ti (NVML) + Backend Diagnostics
        ui.columns(2, |cols| {
            card_frame(&mut cols[0], palette, |ui| {
                ui.horizontal(|ui| {
                    paint_icon(ui, 16.0, |p, r| draw_gpu_icon(p, r, palette.safe));
                    ui.label(
                        egui::RichText::new("GTX 1660 Ti (NVML Telemetry)")
                            .size(13.0)
                            .strong(),
                    );
                });
                ui.add_space(6.0);

                if let Some(gpu) = snap.as_ref().and_then(|s| s.gpu.as_ref()) {
                    metric_row(ui, palette, "Adapter", &gpu.name);
                    metric_row(ui, palette, "Nhiệt độ GPU", &fmt_temp(gpu.temp_c));
                    metric_row(
                        ui,
                        palette,
                        "GPU Utilization",
                        &gpu.utilization_pct
                            .map(|u| format!("{u}%"))
                            .unwrap_or_else(|| "N/A".into()),
                    );
                    metric_row(
                        ui,
                        palette,
                        "Core Clock",
                        &gpu.clock_mhz
                            .map(|c| format!("{c} MHz"))
                            .unwrap_or_else(|| "N/A".into()),
                    );
                    metric_row(
                        ui,
                        palette,
                        "Power Draw",
                        &gpu.power_w
                            .map(|p| format!("{p:.1} W"))
                            .unwrap_or_else(|| "N/A".into()),
                    );
                    metric_row(
                        ui,
                        palette,
                        "GPU Fan1",
                        &format!(
                            "{} / {}",
                            gpu.fan_rpm
                                .map(|r| format!("{r} RPM"))
                                .unwrap_or_else(|| "N/A".into()),
                            gpu.fan_pct
                                .map(|f| format!("{f}%"))
                                .unwrap_or_else(|| "N/A".into()),
                        ),
                    );
                    ui.add_space(4.0);
                    let vram_label = match (gpu.vram_used_mb, gpu.vram_total_mb) {
                        (Some(u), Some(t)) => format!("VRAM: {u} / {t} MB"),
                        _ => "VRAM: N/A".to_string(),
                    };
                    ui.label(
                        egui::RichText::new(vram_label)
                            .font(FontId::monospace(11.5))
                            .color(palette.text_secondary),
                    );
                    draw_smooth_progress_bar(
                        ui,
                        palette,
                        self.motion.vram_bar,
                        palette.calm,
                        8.0,
                    );
                } else {
                    ui.label(
                        egui::RichText::new("Không phát hiện GPU NVML")
                            .color(palette.text_muted),
                    );
                }
            });

            card_frame(&mut cols[1], palette, |ui| {
                ui.horizontal(|ui| {
                    paint_icon(ui, 16.0, |p, r| {
                        draw_shield_icon(p, r, palette.calm, self.board_verified());
                    });
                    ui.label(
                        egui::RichText::new("Backend & Bảo vệ phần cứng")
                            .size(13.0)
                            .strong(),
                    );
                });
                ui.add_space(6.0);

                let backend = snap
                    .as_ref()
                    .map(|s| s.backend_kind.to_string())
                    .unwrap_or_else(|| "Hybrid".to_string());
                let pawnio_ready = snap.as_ref().map(|s| s.pawnio_ready).unwrap_or(false);
                let is_admin = snap.as_ref().map(|s| s.is_admin).unwrap_or(false);
                let has_nvml = snap.as_ref().and_then(|s| s.gpu.as_ref()).is_some();
                let conflicts = snap
                    .as_ref()
                    .map(|s| {
                        if s.conflict_apps.is_empty() {
                            "Không phát hiện".to_string()
                        } else {
                            s.conflict_apps.join(", ")
                        }
                    })
                    .unwrap_or_else(|| "Không phát hiện".to_string());

                metric_row(
                    ui,
                    palette,
                    "PawnIO",
                    if pawnio_ready { "Ready" } else { "Not Ready" },
                );
                metric_row(ui, palette, "Sensor Backend", &backend);
                metric_row(
                    ui,
                    palette,
                    "NVML GPU",
                    if has_nvml { "Active" } else { "Unavailable" },
                );
                metric_row(ui, palette, "WM_POWERBROADCAST", "Armed (Sleep/Resume)");
                metric_row(
                    ui,
                    palette,
                    "is_admin",
                    if is_admin { "true (Admin)" } else { "false (Standard)" },
                );
                metric_row(
                    ui,
                    palette,
                    "board_verified",
                    if self.board_verified() {
                        "true (MS-7D20)"
                    } else {
                        "false (Read-Only)"
                    },
                );
                metric_row(ui, palette, "conflict_apps", &conflicts);
            });
        });

        ui.add_space(8.0);

        // GPU Power & Clock Sparkline
        card_frame(ui, palette, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Biểu đồ GPU Power (W) & Core Clock (MHz)")
                        .size(13.0)
                        .strong(),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        egui::RichText::new("■ Clock (MHz)")
                            .font(FontId::monospace(11.5))
                            .color(palette.calm),
                    );
                    ui.add_space(8.0);
                    ui.label(
                        egui::RichText::new("■ Power (W)")
                            .font(FontId::monospace(11.5))
                            .color(palette.warm),
                    );
                });
            });
            ui.add_space(6.0);
            draw_dual_sparkline(
                ui,
                palette,
                &self.sparkline,
                96.0,
                SparklineSeries {
                    label: "Power",
                    unit: " W",
                    color: palette.warm,
                    min_y: 0.0,
                    max_y: 130.0,
                    value_fn: |s| s.gpu_power_w,
                },
                Some(SparklineSeries {
                    label: "Clock",
                    unit: " MHz",
                    color: palette.calm,
                    min_y: 200.0,
                    max_y: 2100.0,
                    value_fn: |s| s.gpu_clock_mhz,
                }),
            );
        });
    }

    fn render_settings_tab(&mut self, ui: &mut egui::Ui, palette: &ThemePalette) {
        // Appearance & Motion
        card_frame(ui, palette, |ui| {
            ui.label(
                egui::RichText::new("Giao diện & Chuyển động")
                    .size(13.0)
                    .strong(),
            );
            ui.add_space(6.0);
            let mut changed = false;

            ui.horizontal(|ui| {
                ui.label("Chủ đề màu (Theme):");
                for (mode, label) in [
                    (ThemeMode::Dark, "Dark"),
                    (ThemeMode::Light, "Light"),
                    (ThemeMode::System, "System"),
                ] {
                    if ui
                        .selectable_label(self.ui_settings.theme == mode, label)
                        .clicked()
                    {
                        self.ui_settings.theme = mode;
                        changed = true;
                    }
                }
            });

            if ui
                .checkbox(
                    &mut self.ui_settings.reduced_motion,
                    "Reduced Motion (giảm chuyển động mượt & giới hạn repaint theo chu kỳ polling)",
                )
                .changed()
            {
                changed = true;
            }

            if ui
                .checkbox(
                    &mut self.ui_settings.autostart_enabled,
                    "Khởi động cùng Windows (mặc định TẮT)",
                )
                .changed()
            {
                changed = true;
            }
            ui.label(
                egui::RichText::new(
                    "Lưu ý: Registry/Task Scheduler autostart không bị sửa đổi tự động khi chưa có xác nhận người dùng (Wave 5).",
                )
                .size(11.5)
                .color(palette.text_muted),
            );

            if changed {
                self.send_command(UiCommand::UpdateUiSettings(self.ui_settings));
                self.toast.show("Đã lưu tùy chọn giao diện", false);
            }
        });

        ui.add_space(8.0);

        // Adaptive Polling + Legacy Import side by side
        ui.columns(2, |cols| {
            card_frame(&mut cols[0], palette, |ui| {
                ui.label(
                    egui::RichText::new("Chu kỳ lấy mẫu (Adaptive Polling)")
                        .size(13.0)
                        .strong(),
                );
                ui.add_space(6.0);
                egui::Grid::new("polling_grid")
                    .num_columns(2)
                    .spacing([14.0, 8.0])
                    .show(ui, |ui| {
                        ui.label("Tray polling (tray_ms):");
                        ui.add(
                            egui::DragValue::new(&mut self.draft_polling.tray_ms)
                                .range(250..=60_000)
                                .speed(100)
                                .suffix(" ms"),
                        );
                        ui.end_row();

                        ui.label("UI open polling (ui_open_ms):");
                        ui.add(
                            egui::DragValue::new(&mut self.draft_polling.ui_open_ms)
                                .range(250..=10_000)
                                .speed(50)
                                .suffix(" ms"),
                        );
                        ui.end_row();

                        ui.label("Wake grace (s):");
                        ui.add(
                            egui::DragValue::new(&mut self.draft_polling.wake_grace_secs)
                                .range(0..=30)
                                .speed(1)
                                .suffix(" s"),
                        );
                        ui.end_row();
                    });
                ui.add_space(6.0);
                if ui.button("Lưu Polling").clicked() {
                    self.send_command(UiCommand::UpdatePolling(self.draft_polling));
                    self.toast.show("Đã cập nhật cấu hình polling", false);
                }
            });

            card_frame(&mut cols[1], palette, |ui| {
                ui.label(
                    egui::RichText::new("Import Profile cũ")
                        .size(13.0)
                        .strong(),
                );
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new("Hỗ trợ MSI Center / MSI Afterburner / JSON")
                        .size(11.5)
                        .color(palette.text_muted),
                );
                ui.add_space(4.0);
                ui.add(
                    egui::TextEdit::singleline(&mut self.import_path_input)
                        .desired_width(ui.available_width())
                        .hint_text("Đường dẫn file (.cfg / .config / .json)..."),
                );
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    if ui.small_button("MSI Center").clicked() {
                        self.import_path_input =
                            r"C:\ProgramData\MSI\MSI Center\DCv2\user.config".to_string();
                    }
                    if ui.small_button("Afterburner").clicked() {
                        self.import_path_input =
                            r"C:\Program Files (x86)\MSI Afterburner\Profiles".to_string();
                    }
                    if ui.small_button("JSON").clicked() {
                        self.import_path_input = "fan_profile.json".to_string();
                    }
                });
                ui.add_space(4.0);
                let has_path = !self.import_path_input.trim().is_empty();
                let import_btn = egui::Button::new(
                    egui::RichText::new("Import Profile cũ").color(if has_path {
                        palette.text_primary
                    } else {
                        palette.text_secondary
                    }),
                )
                .fill(palette.bg_elevated)
                .stroke(Stroke::new(1.0, palette.border_strong));
                if ui.add(import_btn).clicked() {
                    if has_path {
                        let path = self.import_path_input.trim().to_string();
                        self.send_command(UiCommand::ImportConfigPath(path));
                        self.toast.show("Đã gửi yêu cầu Import Profile cũ", false);
                    } else {
                        self.toast.show("Hãy nhập hoặc chọn preset đường dẫn trước khi Import", true);
                    }
                }
            });
        });

        ui.add_space(8.0);

        // Diagnostics export + read-only paths
        card_frame(ui, palette, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Chẩn đoán & Đường dẫn hệ thống")
                        .size(13.0)
                        .strong(),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Xuất chẩn đoán đã ẩn PII").clicked() {
                        match self.export_redacted_diagnostics() {
                            Ok(path) => {
                                self.toast.show(
                                    format!("Đã xuất chẩn đoán: {}", path.display()),
                                    false,
                                );
                            }
                            Err(err) => {
                                self.toast.show(format!("Lỗi xuất chẩn đoán: {err}"), true);
                            }
                        }
                    }
                });
            });
            ui.add_space(6.0);

            let log_path = self
                .state_init
                .as_ref()
                .map(|s| s.log_path.as_str())
                .unwrap_or("(pending IPC init)");
            let config_path = self
                .state_init
                .as_ref()
                .map(|s| s.config_path.as_str())
                .unwrap_or("(pending IPC init)");
            let usb_notes = self
                .state_init
                .as_ref()
                .map(|s| s.usb_hid_notes.as_str())
                .unwrap_or("0 MSI Mystic Light USB HID devices detected.");

            readonly_field(ui, palette, "config_path", config_path);
            readonly_field(ui, palette, "log_path", log_path);
            readonly_field(ui, palette, "usb_hid_notes", usb_notes);
        });
    }

    fn export_redacted_diagnostics(&self) -> Result<PathBuf, UiError> {
        let out_path = std::env::temp_dir().join("msi_lite_diag.json");
        let payload = build_redacted_diagnostics_json(
            self.state_init.as_ref(),
            self.latest_snapshot.as_ref(),
            &self.draft_curve,
            &self.draft_polling,
            &self.ui_settings,
        );
        let serialized = serde_json::to_string_pretty(&payload)?;
        std::fs::write(&out_path, serialized)?;
        Ok(out_path)
    }
}

impl eframe::App for MsiLiteWindowApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.drain_ipc_messages(&ctx);

        if self.capture.is_some() {
            self.step_capture(&ctx);
        }

        if ctx.input(|i| i.viewport().close_requested()) {
            self.notify_window_closing();
        }

        let dt = ctx.input(|i| i.unstable_dt).clamp(0.0, 0.05);
        self.update_motion(dt);
        let palette = apply_theme(&ctx, self.ui_settings.theme, self.ui_settings.reduced_motion);

        egui::Panel::top("msi_lite_header")
            .show_separator_line(false)
            .frame(egui::Frame::NONE)
            .show(ui, |ui| {
                self.render_top_header(&ctx, ui, &palette);
            });

        egui::Panel::left("msi_lite_nav_rail")
            .exact_size(NAV_RAIL_WIDTH)
            .resizable(false)
            .show_separator_line(false)
            .frame(egui::Frame::NONE)
            .show(ui, |ui| {
                self.render_nav_rail(ui, &palette, dt);
            });

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(palette.bg_base)
                    .inner_margin(egui::Margin::same(12)),
            )
            .show(ui, |ui| {
                let content_w = (ui.available_width() - 10.0).max(300.0);
                self.render_banners(ui, &palette);
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.set_max_width(content_w);
                        match self.tab {
                            ActiveTab::Overview => self.render_overview_tab(ui, &palette, dt),
                            ActiveTab::Fans => self.render_fans_tab(ui, &palette),
                            ActiveTab::PowerGpu => self.render_power_gpu_tab(ui, &palette),
                            ActiveTab::Settings => self.render_settings_tab(ui, &palette),
                        }
                    });
            });

        draw_toast(
            &ctx,
            &palette,
            &mut self.toast,
            dt,
            self.ui_settings.reduced_motion,
        );
        self.schedule_adaptive_repaint(&ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.notify_window_closing();
    }
}

struct FanCardSpec {
    title: String,
    rpm: Option<u32>,
    duty_pct: Option<u8>,
    angle_rad: f32,
    editable: bool,
    badge_text: &'static str,
}

fn render_fan_cards_grid(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    cards: &[FanCardSpec],
) {
    let avail = ui.available_width();
    let cols = if avail >= 720.0 {
        4
    } else if avail >= 440.0 {
        2
    } else {
        1
    };
    let gap = 8.0;
    let card_w = ((avail - gap * (cols as f32 - 1.0)) / cols as f32).max(150.0);

    for row in cards.chunks(cols) {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for card in row {
                fan_mini_card(ui, palette, card_w, card);
            }
        });
        ui.add_space(4.0);
    }
}

fn fan_mini_card(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    card_w: f32,
    card: &FanCardSpec,
) {
    let badge_col = if card.editable {
        palette.safe
    } else {
        palette.readonly
    };
    egui::Frame::new()
        .fill(palette.bg_elevated)
        .stroke(Stroke::new(1.0, palette.border_subtle))
        .corner_radius(CornerRadius::same(CONTROL_RADIUS))
        .inner_margin(egui::Margin::same(10))
        .show(ui, |ui| {
            let inner_w = (card_w - 22.0).max(120.0);
            ui.set_min_size(Vec2::new(inner_w, 54.0));
            ui.set_max_width(inner_w);
            ui.horizontal(|ui| {
                paint_icon(ui, 24.0, |p, r| {
                    draw_fan_icon(
                        p,
                        r,
                        if card.rpm.unwrap_or(0) > 0 {
                            palette.calm
                        } else {
                            palette.readonly
                        },
                        card.angle_rad,
                    );
                });
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(&card.title)
                                .size(11.5)
                                .strong()
                                .color(palette.text_primary),
                        )
                        .truncate(),
                    );
                    let rpm_str = card
                        .rpm
                        .map(|r| format!("{r} RPM"))
                        .unwrap_or_else(|| "N/A RPM".to_string());
                    let duty_str = card
                        .duty_pct
                        .map(|d| format!("{d}%"))
                        .unwrap_or_else(|| "--%".to_string());
                    ui.label(
                        egui::RichText::new(format!("{rpm_str} • {duty_str}"))
                            .font(FontId::monospace(11.5))
                            .color(palette.text_secondary),
                    );
                    ui.horizontal(|ui| {
                        paint_icon(ui, 12.0, |p, r| {
                            draw_lock_icon(p, r, badge_col, !card.editable);
                        });
                        ui.label(
                            egui::RichText::new(card.badge_text)
                                .size(11.0)
                                .color(badge_col),
                        );
                    });
                });
            });
        });
}

fn metric_row(ui: &mut egui::Ui, palette: &ThemePalette, label: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new(format!("{label}:"))
                .size(12.0)
                .color(palette.text_muted),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(
                egui::RichText::new(value)
                    .font(FontId::monospace(12.0))
                    .strong()
                    .color(palette.text_primary),
            );
        });
    });
}

fn readonly_field(ui: &mut egui::Ui, palette: &ThemePalette, label: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new(format!("{label}:"))
                .font(FontId::monospace(12.0))
                .color(palette.text_muted),
        );
        let mut owned = value.to_string();
        ui.add(
            egui::TextEdit::singleline(&mut owned)
                .interactive(false)
                .desired_width(ui.available_width()),
        );
    });
}

fn power_plan_subtitle(name: &str) -> &'static str {
    let lower = name.to_ascii_lowercase();
    if lower.contains("ultimate") {
        "Tối đa hiệu năng, độ trễ thấp"
    } else if lower.contains("high") {
        "Ưu tiên xung nhịp CPU cao"
    } else if lower.contains("saver") {
        "Tiết kiệm điện năng & mát máy"
    } else {
        "Cân bằng hiệu năng và nhiệt độ"
    }
}

fn fmt_temp(temp: Option<f32>) -> String {
    match temp {
        Some(t) if t.is_finite() => format!("{t:.1}°C"),
        _ => "N/A".to_string(),
    }
}

fn fmt_temp_short(temp: Option<f32>) -> String {
    match temp {
        Some(t) if t.is_finite() => format!("{t:.0}"),
        _ => "--".to_string(),
    }
}

fn enforce_curve_floor(points: &mut [FanCurvePoint], safety_floor: u8) {
    let floor = safety_floor.max(MIN_SAFETY_FLOOR_PCT);
    for pt in points.iter_mut() {
        pt.temp_c = pt.temp_c.clamp(CURVE_TEMP_MIN, CURVE_TEMP_MAX);
        pt.duty_pct = pt.duty_pct.clamp(floor, 100);
    }
}

fn sort_curve_points(points: &mut [FanCurvePoint]) {
    points.sort_by(|a, b| {
        a.temp_c
            .partial_cmp(&b.temp_c)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
}

fn normalize_curve(mut curve: CurveConfig) -> CurveConfig {
    curve.safety_floor_pct = curve.safety_floor_pct.max(MIN_SAFETY_FLOOR_PCT);
    if curve.points.len() < 2 {
        curve.points = CurveConfig::default().points;
    }
    enforce_curve_floor(&mut curve.points, curve.safety_floor_pct);
    sort_curve_points(&mut curve.points);
    curve
}

fn suggest_next_point(points: &[FanCurvePoint], safety_floor: u8) -> FanCurvePoint {
    if points.is_empty() {
        return FanCurvePoint {
            temp_c: 50.0,
            duty_pct: safety_floor.max(40),
        };
    }
    let last = points[points.len() - 1];
    let temp = (last.temp_c + 5.0).clamp(CURVE_TEMP_MIN, CURVE_TEMP_MAX);
    let duty = last.duty_pct.saturating_add(10).clamp(safety_floor, 100);
    FanCurvePoint {
        temp_c: temp,
        duty_pct: duty,
    }
}

fn interpolate_curve(points: &[FanCurvePoint], temp_c: f32) -> f32 {
    if points.is_empty() {
        return 40.0;
    }
    if temp_c <= points[0].temp_c {
        return points[0].duty_pct as f32;
    }
    for win in points.windows(2) {
        let a = win[0];
        let b = win[1];
        if temp_c <= b.temp_c {
            let span = (b.temp_c - a.temp_c).max(0.001);
            let t = ((temp_c - a.temp_c) / span).clamp(0.0, 1.0);
            return a.duty_pct as f32 + (b.duty_pct as f32 - a.duty_pct as f32) * t;
        }
    }
    points[points.len() - 1].duty_pct as f32
}

/// Redacts Windows/Unix user profile directory names from diagnostic paths.
pub(crate) fn redact_pii_path(raw: &str) -> String {
    let mut out = raw.to_string();
    for prefix in [r"C:\Users\", r"c:\users\", "/Users/", "/home/"] {
        if let Some(pos) = out.find(prefix) {
            let after = &out[pos + prefix.len()..];
            let sep_idx = after.find(['\\', '/']).unwrap_or(after.len());
            let replaced = format!("{}{}<USER>{}", &out[..pos], prefix, &after[sep_idx..]);
            out = replaced;
        }
    }
    out
}

pub(crate) fn build_redacted_diagnostics_json(
    state_init: Option<&UiStateInit>,
    snapshot: Option<&TelemetrySnapshot>,
    curve: &CurveConfig,
    polling: &PollingConfig,
    ui_settings: &UiSettings,
) -> serde_json::Value {
    serde_json::json!({
        "app": "msi_lite",
        "board": "MS-7D20",
        "board_verified": snapshot.map(|s| s.board_verified).or_else(|| state_init.map(|i| i.board_verified)).unwrap_or(false),
        "super_io_chip": snapshot.and_then(|s| s.super_io_chip.clone()).or_else(|| state_init.and_then(|i| i.super_io_chip.clone())),
        "backend_kind": snapshot.map(|s| s.backend_kind.to_string()),
        "safety_state": snapshot.map(|s| s.safety_state.to_string()),
        "pawnio_ready": snapshot.map(|s| s.pawnio_ready),
        "is_admin": snapshot.map(|s| s.is_admin),
        "fan_write_enabled": snapshot.map(|s| s.fan_write_enabled).or_else(|| state_init.map(|i| i.fan_write_enabled)),
        "conflict_apps": snapshot.map(|s| &s.conflict_apps),
        "active_profile": snapshot.map(|s| s.active_profile.to_string()),
        "cpu_temp_c": snapshot.and_then(|s| s.cpu_temp_c),
        "mobo_temp_c": snapshot.and_then(|s| s.mobo_temp_c),
        "fan_rpm": snapshot.map(|s| &s.fan_rpm),
        "gpu": snapshot.and_then(|s| s.gpu.as_ref()),
        "curve": curve,
        "polling": polling,
        "ui_settings": ui_settings,
        "config_path": state_init.map(|i| redact_pii_path(&i.config_path)),
        "log_path": state_init.map(|i| redact_pii_path(&i.log_path)),
        "usb_hid_notes": state_init.map(|i| &i.usb_hid_notes),
    })
}

fn save_color_image_png(path: &Path, image: &egui::ColorImage) -> Result<(), UiError> {
    let file = std::fs::File::create(path)?;
    let writer = BufWriter::new(file);
    let mut encoder = png::Encoder::new(writer, image.width() as u32, image.height() as u32);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut png_writer = encoder
        .write_header()
        .map_err(|e| UiError::Window(format!("png header error: {e}")))?;
    png_writer
        .write_image_data(image.as_raw())
        .map_err(|e| UiError::Window(format!("png write error: {e}")))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widgets::SPARKLINE_CAPACITY;

    #[test]
    fn curve_floor_enforces_minimum_25_percent() {
        let mut pts = vec![
            FanCurvePoint {
                temp_c: 10.0,
                duty_pct: 5,
            },
            FanCurvePoint {
                temp_c: 120.0,
                duty_pct: 100,
            },
        ];
        enforce_curve_floor(&mut pts, 10);
        assert_eq!(pts[0].temp_c, CURVE_TEMP_MIN);
        assert_eq!(pts[0].duty_pct, MIN_SAFETY_FLOOR_PCT);
        assert_eq!(pts[1].temp_c, CURVE_TEMP_MAX);
        assert_eq!(pts[1].duty_pct, 100);
    }

    #[test]
    fn sparkline_ring_buffer_wraps_cleanly_at_capacity() {
        let mut ring = SparklineRingBuffer::new();
        for i in 0..120 {
            ring.push(SparklineSample {
                cpu_temp_c: Some(i as f32),
                gpu_temp_c: None,
                gpu_power_w: None,
                gpu_clock_mhz: None,
            });
        }
        assert_eq!(ring.len(), SPARKLINE_CAPACITY);
        assert_eq!(ring.get(0).and_then(|s| s.cpu_temp_c), Some(30.0));
        assert_eq!(
            ring.get(SPARKLINE_CAPACITY - 1).and_then(|s| s.cpu_temp_c),
            Some(119.0)
        );
    }

    #[test]
    fn diagnostics_redacts_windows_username_paths() {
        let redacted = redact_pii_path(r"C:\Users\Sample User\AppData\Roaming\msi_lite\config.toml");
        assert!(!redacted.contains("Sample User"));
        assert!(redacted.contains(r"C:\Users\<USER>\AppData\Roaming\msi_lite\config.toml"));
    }
}
