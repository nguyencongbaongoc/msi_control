use crate::elevate::{ElevateResult, launch_elevated_async, open_directory_in_shell};
use crate::error::UiError;
use crate::icons::{
    draw_accent_dot_icon, draw_balance_icon, draw_board_icon, draw_cpu_icon, draw_eco_icon,
    draw_fan_hub_gauge, draw_fan_icon, draw_gpu_icon, draw_lock_icon, draw_logo_badge,
    draw_power_icon, draw_ram_icon, draw_settings_icon, draw_shield_icon, draw_status_lamp,
    draw_theme_icon, draw_thermometer_icon, paint_icon,
};
use crate::ipc::{IpcClientMessage, IpcServerMessage, read_ipc_line, write_ipc_line};
use crate::theme::{
    CONTROL_RADIUS, PILL_RADIUS, ThemePalette, accent_tokens, apply_theme, configure_fonts,
    temp_color,
};
use crate::widgets::{
    GaugeStyle, SparklineRingBuffer, SparklineSample, SparklineSeries, ToastState, card_frame,
    card_frame_tight, draw_dual_sparkline, draw_multi_metric_chart, draw_radial_gauge,
    draw_smooth_progress_bar, draw_toast, segmented_profile_bar, smooth_exp, status_pill,
};
use eframe::egui::{self, Color32, CornerRadius, FontId, Pos2, Rect, Sense, Stroke, Vec2};
use msi_contracts::{
    AccentPreset, BackendKind, CurveConfig, FanCurvePoint, FanProfile, FanReading, FanSource,
    GpuMetrics, PollingConfig, PowerPlanInfo, SafetyState, TelemetrySnapshot, ThemeMode, UiCommand,
    UiSettings, UiStateInit,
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
const WINDOW_DEFAULT_SIZE: [f32; 2] = [1060.0, 680.0];
const WINDOW_MIN_SIZE: [f32; 2] = [860.0, 580.0];
const NAV_RAIL_WIDTH: f32 = 196.0;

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
            apply_theme(
                &cc.egui_ctx,
                ThemeMode::Dark,
                AccentPreset::CyanSteel,
                false,
            );
            if let Ok(mut guard) = ctx_slot_for_app.lock() {
                *guard = Some(cc.egui_ctx.clone());
            }
            Ok(Box::new(MsiLiteWindowApp::new(msg_rx, writer_stream)))
        }),
    )
    .map_err(|err| UiError::Window(err.to_string()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CaptureScenario {
    AdminPawnIo,
    UserReadOnly,
}

impl CaptureScenario {
    fn slug(self) -> &'static str {
        match self {
            Self::AdminPawnIo => "admin",
            Self::UserReadOnly => "user",
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct CaptureStep {
    scenario: CaptureScenario,
    theme: ThemeMode,
    accent: AccentPreset,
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
            "{}_{}_{}_{}x{}_{}.png",
            self.scenario.slug(),
            theme_slug,
            self.accent.slug(),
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
        let mut steps = Vec::with_capacity(18);
        for tab in ActiveTab::ALL {
            steps.push(CaptureStep {
                scenario: CaptureScenario::AdminPawnIo,
                theme: ThemeMode::Dark,
                accent: AccentPreset::CyanSteel,
                width: 1060.0,
                height: 680.0,
                tab,
            });
        }
        steps.push(CaptureStep {
            scenario: CaptureScenario::AdminPawnIo,
            theme: ThemeMode::Dark,
            accent: AccentPreset::MsiCrimson,
            width: 1060.0,
            height: 680.0,
            tab: ActiveTab::Overview,
        });
        for tab in ActiveTab::ALL {
            steps.push(CaptureStep {
                scenario: CaptureScenario::AdminPawnIo,
                theme: ThemeMode::Light,
                accent: AccentPreset::CyanSteel,
                width: 1060.0,
                height: 680.0,
                tab,
            });
        }
        for tab in ActiveTab::ALL {
            steps.push(CaptureStep {
                scenario: CaptureScenario::AdminPawnIo,
                theme: ThemeMode::Dark,
                accent: AccentPreset::CyanSteel,
                width: 860.0,
                height: 580.0,
                tab,
            });
        }
        steps.push(CaptureStep {
            scenario: CaptureScenario::AdminPawnIo,
            theme: ThemeMode::Light,
            accent: AccentPreset::CyanSteel,
            width: 860.0,
            height: 580.0,
            tab: ActiveTab::Overview,
        });
        for tab in [ActiveTab::Overview, ActiveTab::Fans] {
            steps.push(CaptureStep {
                scenario: CaptureScenario::UserReadOnly,
                theme: ThemeMode::Dark,
                accent: AccentPreset::CyanSteel,
                width: 1060.0,
                height: 680.0,
                tab,
            });
        }
        steps.push(CaptureStep {
            scenario: CaptureScenario::UserReadOnly,
            theme: ThemeMode::Dark,
            accent: AccentPreset::CyanSteel,
            width: 860.0,
            height: 580.0,
            tab: ActiveTab::Overview,
        });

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

/// Automated Visual QA capture runner across Admin/PawnIO and User/Read-Only states,
/// Dark/Light themes, Cyan Steel & MSI Crimson accents, and `1060×680` / `860×580` viewports.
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
            apply_theme(
                &cc.egui_ctx,
                ThemeMode::Dark,
                AccentPreset::CyanSteel,
                true,
            );
            let mut app = MsiLiteWindowApp::new(dummy_rx, writer_stream);
            app.seed_mock_capture_state(CaptureScenario::AdminPawnIo);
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
    cpu_load_bar: f32,
    gpu_util_bar: f32,
    vram_bar: f32,
    op_dot_temp: f32,
    op_dot_duty: f32,
    fan_angles: [f32; 8],
    fan_omega: [f32; 8],
    pulse_phase: f32,
    settling: bool,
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
            cpu_load_bar: 0.0,
            gpu_util_bar: 0.0,
            vram_bar: 0.0,
            op_dot_temp: 50.0,
            op_dot_duty: 45.0,
            fan_angles: [0.35, 1.15, 2.05, 0.75, 1.65, 2.45, 0.15, 1.35],
            fan_omega: [0.0; 8],
            pulse_phase: 0.0,
            settling: false,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ChartSeriesToggles {
    cpu_temp: bool,
    gpu_temp: bool,
    cpu_load: bool,
    fan_duty: bool,
}

impl Default for ChartSeriesToggles {
    fn default() -> Self {
        Self {
            cpu_temp: true,
            gpu_temp: true,
            cpu_load: false,
            fan_duty: false,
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
    chart_toggles: ChartSeriesToggles,
    cpu_temp_min: Option<f32>,
    cpu_temp_max: Option<f32>,
    gpu_temp_min: Option<f32>,
    gpu_temp_max: Option<f32>,
    motion: MotionState,
    toast: ToastState,
    last_error: Option<String>,
    dragged_point_idx: Option<usize>,
    canvas_hovered: bool,
    relaunch_enable_fan_write: bool,
    elevate_rx: Option<Receiver<ElevateResult>>,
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
            chart_toggles: ChartSeriesToggles::default(),
            cpu_temp_min: None,
            cpu_temp_max: None,
            gpu_temp_min: None,
            gpu_temp_max: None,
            motion: MotionState::default(),
            toast: ToastState::default(),
            last_error: None,
            dragged_point_idx: None,
            canvas_hovered: false,
            relaunch_enable_fan_write: false,
            elevate_rx: None,
            sent_close_cmd: false,
            remote_shutdown: false,
            capture: None,
        }
    }

    fn seed_mock_capture_state(&mut self, scenario: CaptureScenario) {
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

        self.sparkline = SparklineRingBuffer::new();
        self.cpu_temp_min = None;
        self.cpu_temp_max = None;
        self.gpu_temp_min = None;
        self.gpu_temp_max = None;

        let is_admin = scenario == CaptureScenario::AdminPawnIo;

        for i in 0..54 {
            let phase = i as f32 * 0.22;
            let cpu_t = if is_admin {
                Some(52.5 + phase.sin() * 4.5 + (i as f32) * 0.08)
            } else {
                None
            };
            let gpu_t = 48.0 + (phase * 0.8).cos() * 3.0 + (i as f32) * 0.11;
            let cpu_l = 16.0 + (phase * 1.3).sin().abs() * 24.0;
            let duty = if is_admin { Some(46.0 + (phase * 0.7).sin() * 6.0) } else { None };
            let gpu_w = 18.0 + (phase * 1.1).sin().abs() * 28.0;
            let gpu_clk = 1150.0 + (phase * 0.9).sin() * 320.0;
            if let Some(ct) = cpu_t {
                self.update_temp_extremes(Some(ct), Some(gpu_t));
            } else {
                self.update_temp_extremes(None, Some(gpu_t));
            }
            self.sparkline.push(SparklineSample {
                cpu_temp_c: cpu_t,
                gpu_temp_c: Some(gpu_t),
                cpu_load_pct: Some(cpu_l),
                fan_duty_pct: duty,
                gpu_power_w: Some(gpu_w),
                gpu_clock_mhz: Some(gpu_clk),
            });
        }

        let snap = if is_admin {
            TelemetrySnapshot {
                timestamp_unix_ms: 1_760_000_000_000,
                cpu_temp_c: Some(58.0),
                mobo_temp_c: Some(38.5),
                cpu_usage_pct: 24.5,
                ram_used_mb: 7840,
                ram_total_mb: 16260,
                fan_rpm: vec![
                    FanReading {
                        channel: 0,
                        label: "CPU_FAN1".to_string(),
                        rpm: 2420,
                        duty_pct: Some(48),
                        source: FanSource::Motherboard,
                        verified_pwm: true,
                    },
                    FanReading {
                        channel: 1,
                        label: "SYS_FAN1".to_string(),
                        rpm: 1120,
                        duty_pct: Some(40),
                        source: FanSource::Motherboard,
                        verified_pwm: false,
                    },
                    FanReading {
                        channel: 2,
                        label: "SYS_FAN2".to_string(),
                        rpm: 0,
                        duty_pct: None,
                        source: FanSource::Motherboard,
                        verified_pwm: false,
                    },
                ],
                gpu: Some(GpuMetrics {
                    name: "NVIDIA GeForce GTX 1660 Ti".to_string(),
                    temp_c: Some(56.0),
                    utilization_pct: Some(14),
                    vram_used_mb: Some(1920),
                    vram_total_mb: Some(6144),
                    clock_mhz: Some(1500),
                    power_w: Some(26.4),
                    fan_pct: Some(0),
                    fan_rpm: None,
                }),
                active_power_plan: Some(plans[0].clone()),
                backend_kind: BackendKind::PawnIo,
                stale_ticks: 0,
                safety_state: SafetyState::Normal,
                active_profile: FanProfile::Balanced,
                target_duty_pct: Some(48),
                fan_write_enabled: true,
                board_verified: true,
                super_io_chip: Some("Nuvoton NCT6687D".to_string()),
                conflict_apps: vec![],
                pawnio_ready: true,
                is_admin: true,
                status_note: Some("Active PWM control verified on MS-7D20 (ch0)".to_string()),
            }
        } else {
            TelemetrySnapshot {
                timestamp_unix_ms: 1_760_000_000_000,
                cpu_temp_c: None,
                mobo_temp_c: None,
                cpu_usage_pct: 18.2,
                ram_used_mb: 7520,
                ram_total_mb: 16260,
                fan_rpm: vec![],
                gpu: Some(GpuMetrics {
                    name: "NVIDIA GeForce GTX 1660 Ti".to_string(),
                    temp_c: Some(54.0),
                    utilization_pct: Some(8),
                    vram_used_mb: Some(1680),
                    vram_total_mb: Some(6144),
                    clock_mhz: Some(960),
                    power_w: Some(19.8),
                    fan_pct: Some(0),
                    fan_rpm: None,
                }),
                active_power_plan: Some(plans[0].clone()),
                backend_kind: BackendKind::Hybrid,
                stale_ticks: 4,
                safety_state: SafetyState::StaleFallback,
                active_profile: FanProfile::BiosAuto,
                target_duty_pct: Some(100),
                fan_write_enabled: false,
                board_verified: false,
                super_io_chip: Some("Nuvoton NCT6687D".to_string()),
                conflict_apps: vec![],
                pawnio_ready: false,
                is_admin: false,
                status_note: Some("Chạy quyền User — cần Admin để mở PawnIO".to_string()),
            }
        };

        let init = UiStateInit {
            active_profile: snap.active_profile,
            curve: CurveConfig::default(),
            polling: PollingConfig::default(),
            power_plans: plans.clone(),
            fan_write_enabled: snap.fan_write_enabled,
            enable_fan_write_requested: false,
            board_verified: snap.board_verified,
            super_io_chip: Some("Nuvoton NCT6687D".to_string()),
            ui_settings: UiSettings {
                theme: ThemeMode::Dark,
                accent: AccentPreset::CyanSteel,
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

    fn update_temp_extremes(&mut self, cpu: Option<f32>, gpu: Option<f32>) {
        if let Some(t) = cpu.filter(|t| t.is_finite()) {
            self.cpu_temp_min = Some(self.cpu_temp_min.map_or(t, |m| m.min(t)));
            self.cpu_temp_max = Some(self.cpu_temp_max.map_or(t, |m| m.max(t)));
        }
        if let Some(t) = gpu.filter(|t| t.is_finite()) {
            self.gpu_temp_min = Some(self.gpu_temp_min.map_or(t, |m| m.min(t)));
            self.gpu_temp_max = Some(self.gpu_temp_max.map_or(t, |m| m.max(t)));
        }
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
            self.motion.duty_arc = effective_display_duty(snap)
                .map(|d| (d as f32 / 100.0).clamp(0.0, 1.0))
                .unwrap_or(0.0);
            self.motion.cpu_load_bar = (snap.cpu_usage_pct / 100.0).clamp(0.0, 1.0);
            self.motion.gpu_util_bar = snap
                .gpu
                .as_ref()
                .and_then(|g| g.utilization_pct)
                .map(|u| (u as f32 / 100.0).clamp(0.0, 1.0))
                .unwrap_or(0.0);
            self.motion.vram_bar = snap
                .gpu
                .as_ref()
                .and_then(|g| match (g.vram_used_mb, g.vram_total_mb) {
                    (Some(u), Some(t)) if t > 0 => Some((u as f32 / t as f32).clamp(0.0, 1.0)),
                    _ => None,
                })
                .unwrap_or(0.0);
            self.motion.op_dot_temp = snap.cpu_temp_c.unwrap_or(50.0);
            self.motion.op_dot_duty = effective_display_duty(snap)
                .map(|d| d as f32)
                .unwrap_or_else(|| interpolate_curve(&self.draft_curve.points, self.motion.op_dot_temp));
        }
        self.motion.nav_pill_y = None;
        self.motion.profile_pill = None;
        self.motion.settling = false;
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

    fn is_admin(&self) -> bool {
        self.latest_snapshot.as_ref().is_some_and(|s| s.is_admin)
    }

    fn pawnio_ready(&self) -> bool {
        self.latest_snapshot.as_ref().is_some_and(|s| s.pawnio_ready)
    }

    fn needs_admin_elevation(&self) -> bool {
        self.latest_snapshot
            .as_ref()
            .is_some_and(|s| !s.is_admin && !s.pawnio_ready)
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
            .unwrap_or("NCT6687D")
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

    fn trigger_admin_relaunch(&mut self) {
        if self.elevate_rx.is_some() {
            return;
        }
        self.elevate_rx = Some(launch_elevated_async(self.relaunch_enable_fan_write));
    }

    fn poll_elevation(&mut self, ctx: &egui::Context) {
        let result = if let Some(rx) = &self.elevate_rx {
            rx.try_recv().ok()
        } else {
            None
        };
        let Some(res) = result else {
            return;
        };
        self.elevate_rx = None;
        match res {
            ElevateResult::Launched => {
                self.send_command(UiCommand::Shutdown);
                self.remote_shutdown = true;
                self.sent_close_cmd = true;
                if let Ok(mut guard) = self.ipc_writer.lock() {
                    if let Some(stream) = guard.take() {
                        let _ = stream.shutdown(Shutdown::Both);
                    }
                }
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            ElevateResult::Cancelled => {
                self.toast
                    .show("Đã hủy UAC — tiếp tục chạy ở quyền User", false);
            }
            ElevateResult::Failed(err) => {
                self.toast
                    .show(format!("Không thể nâng quyền Admin: {err}"), true);
            }
        }
    }

    fn push_snapshot_to_ring(&mut self, snap: &TelemetrySnapshot) {
        self.update_temp_extremes(
            snap.cpu_temp_c,
            snap.gpu.as_ref().and_then(|g| g.temp_c),
        );
        self.sparkline.push(SparklineSample {
            cpu_temp_c: snap.cpu_temp_c,
            gpu_temp_c: snap.gpu.as_ref().and_then(|g| g.temp_c),
            cpu_load_pct: Some(snap.cpu_usage_pct),
            fan_duty_pct: effective_display_duty(snap).map(|d| d as f32),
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
                    self.relaunch_enable_fan_write = init.enable_fan_write_requested;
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

        let mut settling = false;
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
            let duty_target = effective_display_duty(snap)
                .map(|d| (d as f32 / 100.0).clamp(0.0, 1.0))
                .unwrap_or(0.0);
            let cpu_load_target = (snap.cpu_usage_pct / 100.0).clamp(0.0, 1.0);
            let gpu_util_target = snap
                .gpu
                .as_ref()
                .and_then(|g| g.utilization_pct)
                .map(|u| (u as f32 / 100.0).clamp(0.0, 1.0))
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
            self.motion.cpu_load_bar =
                smooth_exp(self.motion.cpu_load_bar, cpu_load_target, 9.0, dt, rm);
            self.motion.gpu_util_bar =
                smooth_exp(self.motion.gpu_util_bar, gpu_util_target, 9.0, dt, rm);
            self.motion.vram_bar = smooth_exp(self.motion.vram_bar, vram_target, 9.0, dt, rm);

            if (self.motion.cpu_arc - cpu_target).abs() > 0.002
                || (self.motion.gpu_arc - gpu_target).abs() > 0.002
                || (self.motion.ram_arc - ram_target).abs() > 0.002
                || (self.motion.duty_arc - duty_target).abs() > 0.002
            {
                settling = true;
            }

            let op_t = snap.cpu_temp_c.unwrap_or(50.0);
            let op_d = effective_display_duty(snap)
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
                    let target_omega = if fan.rpm > 0 {
                        (fan.rpm as f32 / 340.0).clamp(1.4, 13.0)
                    } else {
                        0.0
                    };
                    self.motion.fan_omega[idx] =
                        smooth_exp(self.motion.fan_omega[idx], target_omega, 5.0, dt, false);
                    if self.motion.fan_omega[idx] > 0.02 {
                        self.motion.fan_angles[idx] = (self.motion.fan_angles[idx]
                            + dt * self.motion.fan_omega[idx])
                            % std::f32::consts::TAU;
                    }
                }
                let gpu_rpm = snap.gpu.as_ref().and_then(|g| g.fan_rpm).unwrap_or(0);
                let target_gpu_omega = if gpu_rpm > 0 {
                    (gpu_rpm as f32 / 340.0).clamp(1.4, 13.0)
                } else {
                    0.0
                };
                self.motion.fan_omega[7] =
                    smooth_exp(self.motion.fan_omega[7], target_gpu_omega, 5.0, dt, false);
                if self.motion.fan_omega[7] > 0.02 {
                    self.motion.fan_angles[7] = (self.motion.fan_angles[7]
                        + dt * self.motion.fan_omega[7])
                        % std::f32::consts::TAU;
                }
            }
        }
        self.motion.settling = settling;
    }

    fn is_animating_fast(&self) -> bool {
        if self.ui_settings.reduced_motion {
            return self.toast.is_active();
        }
        self.dragged_point_idx.is_some()
            || self.canvas_hovered
            || self.toast.is_active()
            || self.motion.settling
            || self.elevate_rx.is_some()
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
        if self.is_animating_fast() {
            ctx.request_repaint_after(Duration::from_millis(16));
            return;
        }
        if self.ui_settings.reduced_motion {
            ctx.request_repaint_after(Duration::from_millis(self.polling_ui_ms()));
            return;
        }
        match self.tab {
            ActiveTab::Overview | ActiveTab::Fans | ActiveTab::PowerGpu => {
                ctx.request_repaint_after(Duration::from_millis(36));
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
            self.seed_mock_capture_state(step.scenario);
            self.tab = step.tab;
            self.ui_settings.theme = step.theme;
            self.ui_settings.accent = step.accent;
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

    fn render_top_header(&mut self, ctx: &egui::Context, ui: &mut egui::Ui, palette: &ThemePalette) {
        let total_w = ui.available_width();
        egui::Frame::new()
            .fill(palette.bg_surface)
            .stroke(Stroke::new(1.0, palette.border_subtle))
            .inner_margin(egui::Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;

                    paint_icon(ui, 24.0, |p, r| draw_logo_badge(p, r, palette));

                    ui.label(
                        egui::RichText::new("msi_lite")
                            .size(15.5)
                            .strong()
                            .color(palette.text_primary),
                    );

                    let board_text = if total_w >= 960.0 {
                        "MSI B560M-A PRO · MS-7D20"
                    } else {
                        "MS-7D20"
                    };
                    ui.label(
                        egui::RichText::new(board_text)
                            .size(11.5)
                            .color(palette.text_muted),
                    );

                    // Dynamic chip / privilege status tag
                    let chip_short = self
                        .super_io_chip()
                        .strip_prefix("Nuvoton ")
                        .unwrap_or_else(|| self.super_io_chip())
                        .to_string();
                    let (chip_tag, chip_col) = if self.pawnio_ready() {
                        (chip_short.as_str(), palette.safe)
                    } else if self.needs_admin_elevation() {
                        ("Chờ Admin", palette.warm)
                    } else {
                        ("Standby", palette.readonly)
                    };
                    status_pill(ui, chip_col, chip_tag, None);

                    // Center Mini Telemetry Strip when away from Overview tab
                    if self.tab != ActiveTab::Overview && total_w >= 950.0 {
                        if let Some(snap) = &self.latest_snapshot {
                            let gpu_t = snap.gpu.as_ref().and_then(|g| g.temp_c);
                            let rpm_txt = primary_mobo_rpm(snap)
                                .map(|r| format!("{r} RPM"))
                                .unwrap_or_else(|| "-- RPM".to_string());
                            egui::Frame::new()
                                .fill(palette.bg_elevated)
                                .stroke(Stroke::new(1.0, palette.border_subtle))
                                .corner_radius(CornerRadius::same(PILL_RADIUS))
                                .inner_margin(egui::Margin::symmetric(8, 3))
                                .show(ui, |ui| {
                                    ui.label(
                                        egui::RichText::new(format!(
                                            "CPU {} · GPU {} · {}",
                                            fmt_temp_compact(snap.cpu_temp_c),
                                            fmt_temp_compact(gpu_t),
                                            rpm_txt
                                        ))
                                        .font(FontId::monospace(11.0))
                                        .color(palette.text_secondary),
                                    );
                                });
                        }
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;

                        if ui.button("Thu gọn Tray").clicked() {
                            self.notify_window_closing();
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }

                        // Compact Accent Preset icon button
                        let (acc_resp, acc_painter) =
                            ui.allocate_painter(Vec2::splat(26.0), Sense::click());
                        let acc_bg = if acc_resp.hovered() {
                            palette.bg_hover
                        } else {
                            palette.bg_elevated
                        };
                        acc_painter.rect_filled(
                            acc_resp.rect,
                            CornerRadius::same(PILL_RADIUS),
                            acc_bg,
                        );
                        acc_painter.rect_stroke(
                            acc_resp.rect,
                            CornerRadius::same(PILL_RADIUS),
                            Stroke::new(
                                1.0,
                                if acc_resp.hovered() {
                                    palette.accent
                                } else {
                                    palette.border_subtle
                                },
                            ),
                            egui::StrokeKind::Inside,
                        );
                        draw_accent_dot_icon(
                            &acc_painter,
                            acc_resp.rect.shrink(4.0),
                            palette.accent,
                            palette.text_secondary,
                        );
                        let acc_tip = format!(
                            "Accent: {} (nhấn để đổi Cyan Steel / MSI Crimson / Emerald)",
                            self.ui_settings.accent
                        );
                        if acc_resp.on_hover_text(acc_tip).clicked() {
                            self.ui_settings.accent = match self.ui_settings.accent {
                                AccentPreset::CyanSteel => AccentPreset::MsiCrimson,
                                AccentPreset::MsiCrimson => AccentPreset::Emerald,
                                AccentPreset::Emerald => AccentPreset::CyanSteel,
                            };
                            self.send_command(UiCommand::UpdateUiSettings(self.ui_settings));
                            self.toast.show(
                                format!("Accent: {}", self.ui_settings.accent),
                                false,
                            );
                        }

                        // Compact icon-only Theme cycle button (Dark / Light / System)
                        let (thm_resp, thm_painter) =
                            ui.allocate_painter(Vec2::splat(26.0), Sense::click());
                        let thm_bg = if thm_resp.hovered() {
                            palette.bg_hover
                        } else {
                            palette.bg_elevated
                        };
                        thm_painter.rect_filled(
                            thm_resp.rect,
                            CornerRadius::same(PILL_RADIUS),
                            thm_bg,
                        );
                        thm_painter.rect_stroke(
                            thm_resp.rect,
                            CornerRadius::same(PILL_RADIUS),
                            Stroke::new(
                                1.0,
                                if thm_resp.hovered() {
                                    palette.accent
                                } else {
                                    palette.border_subtle
                                },
                            ),
                            egui::StrokeKind::Inside,
                        );
                        draw_theme_icon(
                            &thm_painter,
                            thm_resp.rect.shrink(5.0),
                            palette.text_secondary,
                            self.ui_settings.theme,
                        );
                        let theme_name = match self.ui_settings.theme {
                            ThemeMode::Dark => "Dark",
                            ThemeMode::Light => "Light",
                            ThemeMode::System => "System",
                        };
                        if thm_resp
                            .on_hover_text(format!("Chủ đề: {theme_name} (Dark / Light / System)"))
                            .clicked()
                        {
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

                        // Action button: Trả BIOS Auto (highlighted when manual PWM is active)
                        let manual_active = self.fan_write_enabled()
                            && self.active_profile() != FanProfile::BiosAuto;
                        let can_restore =
                            manual_active || self.active_profile() != FanProfile::BiosAuto;
                        let bios_btn = if manual_active {
                            egui::Button::new(
                                egui::RichText::new("Trả BIOS Auto")
                                    .size(12.0)
                                    .strong()
                                    .color(palette.text_primary),
                            )
                            .fill(palette.accent_soft)
                            .stroke(Stroke::new(1.1, palette.accent))
                        } else {
                            egui::Button::new(
                                egui::RichText::new("Trả BIOS Auto")
                                    .size(11.5)
                                    .color(palette.text_muted),
                            )
                            .fill(palette.bg_surface)
                            .stroke(Stroke::new(1.0, palette.border_subtle))
                        };
                        let bios_resp = ui
                            .add_enabled(can_restore, bios_btn)
                            .on_disabled_hover_text("Quạt đang ở chế độ BIOS Auto");
                        if bios_resp.clicked() {
                            self.send_command(UiCommand::RestoreBiosAuto);
                            self.toast.show("Đã chuyển quạt về BIOS Auto", false);
                        }

                        // Live Mode Badge (distinct from action button — zero duplication)
                        let (badge_text, badge_col) = live_mode_badge(
                            self.latest_snapshot.as_ref(),
                            self.active_profile(),
                            self.fan_write_enabled(),
                            palette,
                        );
                        let pulse = if self.ui_settings.reduced_motion {
                            None
                        } else {
                            Some(self.motion.pulse_phase)
                        };
                        status_pill(ui, badge_col, badge_text, pulse);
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

        // Smooth sliding vertical accent bar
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
                FontId::proportional(13.0),
                fg,
            );

            if resp.clicked() {
                clicked_tab = Some(*tab);
            }
        }

        if let Some(next) = clicked_tab {
            self.tab = next;
        }

        // System Context Card pinned neatly at bottom of sidebar using bottom-up layout (zero clipping)
        let rem_rect = Rect::from_min_max(
            Pos2::new(rail_rect.min.x + 10.0, item_rects[3].max.y + 8.0),
            Pos2::new(rail_rect.max.x - 10.0, rail_rect.max.y - 8.0),
        );
        if rem_rect.height() >= 120.0 {
            ui.scope_builder(egui::UiBuilder::new().max_rect(rem_rect), |ui| {
                ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                    egui::Frame::new()
                        .fill(palette.bg_elevated)
                        .stroke(Stroke::new(1.0, palette.border_subtle))
                        .corner_radius(CornerRadius::same(CONTROL_RADIUS))
                        .inner_margin(egui::Margin::same(8))
                        .show(ui, |ui| {
                            ui.vertical(|ui| {
                                ui.set_min_width(rem_rect.width() - 18.0);
                                ui.spacing_mut().item_spacing.y = 2.0;
                                ui.spacing_mut().interact_size.y = 14.0;
                                ui.label(
                                    egui::RichText::new("NGỮ CẢNH HỆ THỐNG")
                                        .size(9.5)
                                        .strong()
                                        .color(palette.text_muted),
                                );
                                ui.add_space(2.0);

                                let plan_name = self
                                    .latest_snapshot
                                    .as_ref()
                                    .and_then(|s| s.active_power_plan.as_ref())
                                    .map(|p| short_plan_name(&p.name))
                                    .unwrap_or("Balanced");
                                let backend = self
                                    .latest_snapshot
                                    .as_ref()
                                    .map(|s| s.backend_kind.to_string())
                                    .unwrap_or_else(|| "Hybrid".to_string());
                                let pawnio = self.pawnio_ready();
                                let admin = self.is_admin();
                                let conflict = self
                                    .latest_snapshot
                                    .as_ref()
                                    .is_some_and(|s| !s.conflict_apps.is_empty());

                                ctx_row(ui, palette, "Power", plan_name, palette.text_primary);
                                ctx_row(ui, palette, "Backend", &backend, palette.text_secondary);
                                ctx_row(
                                    ui,
                                    palette,
                                    "PawnIO",
                                    if pawnio { "Ready" } else { "Standby" },
                                    if pawnio { palette.safe } else { palette.readonly },
                                );
                                ctx_row(
                                    ui,
                                    palette,
                                    "Quyền",
                                    if admin { "Admin" } else { "User" },
                                    if admin { palette.safe } else { palette.warm },
                                );
                                ctx_row(
                                    ui,
                                    palette,
                                    "MSI Center",
                                    if conflict { "Xung đột!" } else { "Ổn định" },
                                    if conflict { palette.hot } else { palette.text_muted },
                                );

                                if !admin {
                                    ui.add_space(4.0);
                                    let busy = self.elevate_rx.is_some();
                                    let btn_text = if busy {
                                        "Đang mở UAC..."
                                    } else {
                                        "Nâng quyền Admin"
                                    };
                                    let btn = egui::Button::new(
                                        egui::RichText::new(btn_text)
                                            .size(11.0)
                                            .strong()
                                            .color(palette.text_primary),
                                    )
                                    .fill(palette.warning_bg)
                                    .stroke(Stroke::new(1.0, palette.warm))
                                    .min_size(Vec2::new(ui.available_width(), 24.0));
                                    if ui.add_enabled(!busy, btn).clicked() {
                                        self.trigger_admin_relaunch();
                                    }
                                }
                            });
                        });
                });
            });
        }
    }

    fn render_banners(&mut self, ui: &mut egui::Ui, palette: &ThemePalette) {
        if matches!(self.tab, ActiveTab::Overview | ActiveTab::Fans)
            && self.needs_admin_elevation()
        {
            egui::Frame::new()
                .fill(palette.warning_bg)
                .stroke(Stroke::new(1.0, palette.warm))
                .corner_radius(CornerRadius::same(PILL_RADIUS))
                .inner_margin(egui::Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    let avail = ui.available_width();
                    let right_w = 236.0;
                    let left_w = (avail - right_w - 10.0).max(180.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        ui.allocate_ui_with_layout(
                            Vec2::new(left_w, 28.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                paint_icon(ui, 17.0, |p, r| {
                                    draw_shield_icon(p, r, palette.warm, false);
                                });
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(
                                            "Đang chạy quyền User — chưa đọc/ghi được chip NCT6687D (quạt & nhiệt độ CPU). Mở lại với quyền Administrator để kích hoạt PawnIO.",
                                        )
                                        .size(11.0)
                                        .color(palette.text_primary),
                                    )
                                    .wrap(),
                                );
                            },
                        );
                        ui.allocate_ui_with_layout(
                            Vec2::new(right_w, 28.0),
                            egui::Layout::right_to_left(egui::Align::Center),
                            |ui| {
                                let busy = self.elevate_rx.is_some();
                                let btn = egui::Button::new(
                                    egui::RichText::new(if busy {
                                        "Đang mở UAC..."
                                    } else {
                                        "Nâng quyền Admin"
                                    })
                                    .size(11.0)
                                    .strong()
                                    .color(palette.text_primary),
                                )
                                .fill(palette.bg_elevated)
                                .stroke(Stroke::new(1.1, palette.warm));
                                if ui.add_enabled(!busy, btn).clicked() {
                                    self.trigger_admin_relaunch();
                                }
                                ui.checkbox(&mut self.relaunch_enable_fan_write, "Bật ghi quạt")
                                    .on_hover_text(
                                        "Truyền cờ --enable-fan-write khi khởi động lại quyền Admin",
                                    );
                            },
                        );
                    });
                });
            ui.add_space(6.0);
        }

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
                            .size(11.5)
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
                                .size(11.5)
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
        let is_wide = avail_w >= 720.0;
        let cols = if is_wide { 4 } else { 2 };

        let gap = 8.0;
        let card_w = ((avail_w - gap * (cols as f32 - 1.0)) / cols as f32).max(160.0);
        let kpi_h = 122.0;

        let cpu_temp = snap.as_ref().and_then(|s| s.cpu_temp_c);
        let cpu_usage = snap.as_ref().map(|s| s.cpu_usage_pct).unwrap_or(0.0);
        let gpu_ref = snap.as_ref().and_then(|s| s.gpu.as_ref());
        let gpu_temp = gpu_ref.and_then(|g| g.temp_c);
        let gpu_util = gpu_ref.and_then(|g| g.utilization_pct);
        let gpu_power = gpu_ref.and_then(|g| g.power_w);
        let gpu_clk = gpu_ref.and_then(|g| g.clock_mhz);
        let gpu_vram_used = gpu_ref.and_then(|g| g.vram_used_mb);
        let gpu_vram_total = gpu_ref.and_then(|g| g.vram_total_mb);
        let ram_used = snap.as_ref().map(|s| s.ram_used_mb).unwrap_or(0);
        let ram_total = snap.as_ref().map(|s| s.ram_total_mb).unwrap_or(0);
        let ram_avail = ram_total.saturating_sub(ram_used);
        let mobo_temp = snap.as_ref().and_then(|s| s.mobo_temp_c);

        let real_duty = snap.as_ref().and_then(effective_display_duty);
        let mobo_status = snap
            .as_ref()
            .map(mainboard_status_label)
            .unwrap_or("Standby");
        let sys_col = snap
            .as_ref()
            .map(|s| mainboard_card_color(palette, s))
            .unwrap_or(palette.readonly);
        let cpu_source = match snap.as_ref().map(|s| s.backend_kind) {
            Some(BackendKind::PawnIo) => "Package DTS",
            Some(BackendKind::SharedMemory) => "HWiNFO SHM",
            Some(BackendKind::WmiLhm) => "WMI Sensor",
            Some(BackendKind::Mock) => "Mock Sensor",
            _ if self.needs_admin_elevation() => "Chờ PawnIO",
            _ => "Hybrid",
        };
        let cpu_minmax = match (self.cpu_temp_min, self.cpu_temp_max) {
            (Some(lo), Some(hi)) => format!("Min {lo:.0}° / Max {hi:.0}°"),
            _ => "Chưa có dữ liệu".to_string(),
        };
        let vram_str = match (gpu_vram_used, gpu_vram_total) {
            (Some(u), Some(t)) => format!("VRAM {:.1}/{:.0} GB", u as f32 / 1024.0, t as f32 / 1024.0),
            _ => "VRAM --".to_string(),
        };
        let plan_short = snap
            .as_ref()
            .and_then(|s| s.active_power_plan.as_ref())
            .map(|p| short_plan_name(&p.name))
            .unwrap_or("Balanced");

        let cpu_col = temp_color(palette, cpu_temp);
        let gpu_col = temp_color(palette, gpu_temp);
        let ram_col = if self.motion.ram_arc > 0.85 {
            palette.warm
        } else {
            palette.accent
        };

        // Row 1: 4 Hero KPI Cards
        let draw_kpi_card = |ui: &mut egui::Ui, spec: HeroKpiSpec<'_>| {
            ui.allocate_ui_with_layout(
                Vec2::new(card_w, kpi_h),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    card_frame_tight(ui, palette, |ui| {
                        ui.spacing_mut().item_spacing.y = 3.0;
                        ui.set_min_size(Vec2::new(card_w - 20.0, kpi_h - 20.0));
                        ui.set_max_width(card_w - 20.0);
                        ui.horizontal(|ui| {
                            paint_icon(ui, 15.0, spec.icon_fn);
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(spec.title)
                                        .size(12.0)
                                        .strong()
                                        .color(palette.text_secondary),
                                )
                                .truncate(),
                            );
                        });
                        ui.add_space(2.0);
                        ui.horizontal(|ui| {
                            draw_radial_gauge(
                                ui,
                                palette,
                                60.0,
                                spec.gauge_frac,
                                spec.gauge_style,
                                &spec.gauge_val,
                                spec.gauge_unit,
                            );
                            ui.add_space(4.0);
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(spec.line1)
                                            .font(FontId::monospace(11.0))
                                            .color(palette.text_primary),
                                    )
                                    .truncate(),
                                );
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(spec.line2)
                                            .font(FontId::monospace(10.5))
                                            .color(palette.text_secondary),
                                    )
                                    .truncate(),
                                );
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(spec.line3)
                                            .size(10.5)
                                            .color(palette.text_muted),
                                    )
                                    .truncate(),
                                );
                            });
                        });
                        ui.add_space(4.0);
                        draw_smooth_progress_bar(ui, palette, spec.bar_frac, spec.bar_color, 4.5);
                    });
                },
            );
        };

        let render_kpi_idx = |ui: &mut egui::Ui, idx: usize| match idx {
            0 => draw_kpi_card(
                ui,
                HeroKpiSpec {
                    title: "CPU i5-11400F",
                    gauge_frac: self.motion.cpu_arc,
                    gauge_style: GaugeStyle::ThermalGradient,
                    gauge_val: fmt_temp_short(cpu_temp),
                    gauge_unit: "°C",
                    line1: format!("Tải: {cpu_usage:.0}%"),
                    line2: cpu_minmax.clone(),
                    line3: cpu_source.to_string(),
                    bar_frac: self.motion.cpu_load_bar,
                    bar_color: cpu_col,
                    icon_fn: &|p, r| draw_cpu_icon(p, r, cpu_col),
                },
            ),
            1 => draw_kpi_card(
                ui,
                HeroKpiSpec {
                    title: "GPU GTX 1660 Ti",
                    gauge_frac: self.motion.gpu_arc,
                    gauge_style: GaugeStyle::ThermalGradient,
                    gauge_val: fmt_temp_short(gpu_temp),
                    gauge_unit: "°C",
                    line1: format!(
                        "Tải {} · {}",
                        gpu_util.map(|u| format!("{u}%")).unwrap_or_else(|| "--".into()),
                        gpu_power.map(|w| format!("{w:.0}W")).unwrap_or_else(|| "--".into())
                    ),
                    line2: vram_str.clone(),
                    line3: gpu_clk
                        .map(|c| format!("Core {c} MHz"))
                        .unwrap_or_else(|| "Core -- MHz".into()),
                    bar_frac: self.motion.vram_bar,
                    bar_color: gpu_col,
                    icon_fn: &|p, r| draw_gpu_icon(p, r, gpu_col),
                },
            ),
            2 => draw_kpi_card(
                ui,
                HeroKpiSpec {
                    title: "RAM 16 GB",
                    gauge_frac: self.motion.ram_arc,
                    gauge_style: GaugeStyle::Solid(ram_col),
                    gauge_val: format!("{:.0}", self.motion.ram_arc * 100.0),
                    gauge_unit: "%",
                    line1: format!("Dùng: {:.1} GB", ram_used as f32 / 1024.0),
                    line2: format!("Trống: {:.1} GB", ram_avail as f32 / 1024.0),
                    line3: format!("Tổng: {:.1} GB", ram_total as f32 / 1024.0),
                    bar_frac: self.motion.ram_arc,
                    bar_color: ram_col,
                    icon_fn: &|p, r| draw_ram_icon(p, r, ram_col),
                },
            ),
            _ => draw_kpi_card(
                ui,
                HeroKpiSpec {
                    title: "Bo mạch MS-7D20",
                    gauge_frac: if real_duty.is_some() {
                        self.motion.duty_arc
                    } else {
                        0.0
                    },
                    gauge_style: GaugeStyle::Solid(sys_col),
                    gauge_val: real_duty
                        .map(|d| format!("{d}"))
                        .unwrap_or_else(|| "--".into()),
                    gauge_unit: if real_duty.is_some() {
                        "PWM"
                    } else if self.needs_admin_elevation() {
                        "User"
                    } else {
                        "Auto"
                    },
                    line1: format!("System: {}", fmt_temp(mobo_temp)),
                    line2: if self.pawnio_ready() {
                        self.super_io_chip()
                            .strip_prefix("Nuvoton ")
                            .unwrap_or_else(|| self.super_io_chip())
                            .to_string()
                    } else {
                        mobo_status.to_string()
                    },
                    line3: format!("Plan: {plan_short}"),
                    bar_frac: if real_duty.is_some() {
                        self.motion.duty_arc
                    } else {
                        0.0
                    },
                    bar_color: sys_col,
                    icon_fn: &|p, r| draw_board_icon(p, r, sys_col),
                },
            ),
        };

        if cols == 4 {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for idx in 0..4 {
                    render_kpi_idx(ui, idx);
                }
            });
        } else {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                render_kpi_idx(ui, 0);
                render_kpi_idx(ui, 1);
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                render_kpi_idx(ui, 2);
                render_kpi_idx(ui, 3);
            });
        }

        ui.add_space(6.0);

        // Row 2: Bento Split (Left ~61.5% Multi-Metric Chart + Right ~38.5% Quick Profile & Dual Fan Cards)
        let rem_after_row1 = ui.available_height();
        let row2_target_h = if is_wide {
            (rem_after_row1 - 10.0).clamp(270.0, 440.0)
        } else {
            300.0
        };

        if is_wide {
            let split_gap = 10.0;
            let left_w = ((avail_w - split_gap) * 0.615).floor();
            let right_w = (avail_w - split_gap - left_w).max(260.0);

            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = split_gap;

                ui.allocate_ui_with_layout(
                    Vec2::new(left_w, row2_target_h),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        self.render_overview_chart_card(ui, palette, left_w, row2_target_h);
                    },
                );

                ui.allocate_ui_with_layout(
                    Vec2::new(right_w, row2_target_h),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        self.render_overview_right_column(
                            ui,
                            palette,
                            dt,
                            right_w,
                            row2_target_h,
                            snap.as_ref(),
                        );
                    },
                );
            });
        } else {
            self.render_overview_chart_card(ui, palette, avail_w, 290.0);
            ui.add_space(8.0);
            self.render_overview_right_column(
                ui,
                palette,
                dt,
                avail_w,
                320.0,
                snap.as_ref(),
            );
        }
    }

    fn render_overview_chart_card(
        &mut self,
        ui: &mut egui::Ui,
        palette: &ThemePalette,
        card_w: f32,
        card_h: f32,
    ) {
        card_frame_tight(ui, palette, |ui| {
            ui.set_min_size(Vec2::new(card_w - 20.0, card_h - 22.0));
            ui.set_max_width(card_w - 20.0);

            ui.horizontal(|ui| {
                paint_icon(ui, 15.0, |p, r| {
                    draw_thermometer_icon(p, r, palette.accent, self.motion.cpu_arc);
                });
                ui.label(
                    egui::RichText::new("Biểu đồ Telemetry trực tiếp")
                        .size(13.0)
                        .strong(),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    toggle_chip(ui, palette, "Duty%", palette.warm, &mut self.chart_toggles.fan_duty);
                    toggle_chip(
                        ui,
                        palette,
                        "Load%",
                        palette.accent,
                        &mut self.chart_toggles.cpu_load,
                    );
                    toggle_chip(ui, palette, "GPU°C", palette.safe, &mut self.chart_toggles.gpu_temp);
                    toggle_chip(ui, palette, "CPU°C", palette.teal, &mut self.chart_toggles.cpu_temp);
                });
            });

            // Guarantee at least one series stays active
            if !self.chart_toggles.cpu_temp
                && !self.chart_toggles.gpu_temp
                && !self.chart_toggles.cpu_load
                && !self.chart_toggles.fan_duty
            {
                self.chart_toggles.cpu_temp = true;
            }

            ui.add_space(4.0);

            // Min / Avg / Max stat chips strip
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
                if let Some((lo, avg, hi)) = self.sparkline.series_stats(|s| s.cpu_temp_c) {
                    stat_chip(
                        ui,
                        palette,
                        "CPU",
                        &format!("{lo:.0}° / {avg:.0}° / {hi:.0}°"),
                        palette.teal,
                    );
                } else {
                    stat_chip(ui, palette, "CPU", "-- / -- / --", palette.readonly);
                }
                if let Some((lo, avg, hi)) = self.sparkline.series_stats(|s| s.gpu_temp_c) {
                    stat_chip(
                        ui,
                        palette,
                        "GPU",
                        &format!("{lo:.0}° / {avg:.0}° / {hi:.0}°"),
                        palette.safe,
                    );
                }
                if self.chart_toggles.cpu_load {
                    if let Some((lo, avg, hi)) = self.sparkline.series_stats(|s| s.cpu_load_pct) {
                        stat_chip(
                            ui,
                            palette,
                            "Load",
                            &format!("{lo:.0}% / {avg:.0}% / {hi:.0}%"),
                            palette.accent,
                        );
                    }
                }
            });

            ui.add_space(5.0);

            let mut active_series = Vec::with_capacity(4);
            if self.chart_toggles.cpu_temp {
                active_series.push(SparklineSeries {
                    label: "CPU",
                    unit: "°C",
                    color: palette.teal,
                    min_y: 25.0,
                    max_y: 95.0,
                    value_fn: |s| s.cpu_temp_c,
                });
            }
            if self.chart_toggles.gpu_temp {
                active_series.push(SparklineSeries {
                    label: "GPU",
                    unit: "°C",
                    color: palette.safe,
                    min_y: 25.0,
                    max_y: 95.0,
                    value_fn: |s| s.gpu_temp_c,
                });
            }
            if self.chart_toggles.cpu_load {
                active_series.push(SparklineSeries {
                    label: "CPU Load",
                    unit: "%",
                    color: palette.accent,
                    min_y: 0.0,
                    max_y: 100.0,
                    value_fn: |s| s.cpu_load_pct,
                });
            }
            if self.chart_toggles.fan_duty {
                active_series.push(SparklineSeries {
                    label: "Fan Duty",
                    unit: "%",
                    color: palette.warm,
                    min_y: 0.0,
                    max_y: 100.0,
                    value_fn: |s| s.fan_duty_pct,
                });
            }

            let show_pct_axis = self.chart_toggles.cpu_load || self.chart_toggles.fan_duty;
            let plot_h = (ui.available_height() - 12.0).clamp(140.0, (card_h - 86.0).max(140.0));
            let hovered = draw_multi_metric_chart(
                ui,
                palette,
                &self.sparkline,
                plot_h,
                &active_series,
                show_pct_axis,
                self.motion.pulse_phase,
                self.ui_settings.reduced_motion,
            );
            self.canvas_hovered = self.canvas_hovered || hovered;
        });
    }

    fn render_overview_right_column(
        &mut self,
        ui: &mut egui::Ui,
        palette: &ThemePalette,
        dt: f32,
        col_w: f32,
        col_h: f32,
        snap: Option<&TelemetrySnapshot>,
    ) {
        // Top card: Quick Profile Segmented Pill + 1-line curve summary
        let active_profile = self.active_profile();
        card_frame_tight(ui, palette, |ui| {
            ui.set_max_width(col_w - 20.0);
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Chế độ Quạt nhanh")
                        .size(12.5)
                        .strong()
                        .color(palette.text_primary),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let mode_tag = if self.fan_write_enabled() {
                        ("PWM Active", palette.safe)
                    } else if self.needs_admin_elevation() {
                        ("Chờ Admin", palette.warm)
                    } else {
                        ("Read-Only", palette.readonly)
                    };
                    ui.label(egui::RichText::new(mode_tag.0).size(11.0).color(mode_tag.1));
                });
            });
            ui.add_space(5.0);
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
            ui.add_space(4.0);
            let summary = profile_curve_summary(active_profile, &self.draft_curve);
            ui.add(
                egui::Label::new(
                    egui::RichText::new(summary)
                        .font(FontId::monospace(10.5))
                        .color(palette.text_muted),
                )
                .truncate(),
            );
        });

        ui.add_space(8.0);

        // Bottom card: Dual Compact Horizontal Fan Cards (CPU_FAN1 · NCT6687D + GPU Fan1 · NVML)
        let _ = col_h;
        let rem_h = (ui.available_height() - 2.0).max(168.0);
        card_frame_tight(ui, palette, |ui| {
            ui.set_min_size(Vec2::new(col_w - 20.0, rem_h - 20.0));
            ui.set_max_width(col_w - 20.0);

            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Quạt & Rotor trực tiếp")
                        .size(12.5)
                        .strong(),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .small_button("Chi tiết →")
                        .on_hover_text("Mở tab Quạt & Curve")
                        .clicked()
                    {
                        self.tab = ActiveTab::Fans;
                    }
                });
            });
            ui.add_space(6.0);

            let cpu_fan = snap.and_then(|s| {
                s.fan_rpm
                    .iter()
                    .find(|f| f.source == FanSource::Motherboard && f.channel == 0)
                    .or_else(|| s.fan_rpm.iter().find(|f| f.source == FanSource::Motherboard))
            });
            let (cpu_title, cpu_rpm, cpu_duty, cpu_editable, cpu_badge) = match cpu_fan {
                Some(f) => {
                    let editable = self.fan_write_enabled() && f.verified_pwm;
                    let badge = if editable {
                        "Verified PWM · ch0"
                    } else if active_profile == FanProfile::BiosAuto {
                        "BIOS Auto · Read-Only"
                    } else {
                        "Read-Only"
                    };
                    (
                        format!("{} · NCT6687D", f.label),
                        Some(f.rpm),
                        f.duty_pct,
                        editable,
                        badge,
                    )
                }
                None => (
                    "CPU_FAN1 · NCT6687D".to_string(),
                    None,
                    None,
                    false,
                    if self.needs_admin_elevation() {
                        "Chờ Admin / PawnIO"
                    } else {
                        "Chờ Super I/O"
                    },
                ),
            };
            render_compact_fan_card(
                ui,
                palette,
                &CompactFanCard {
                    title: &cpu_title,
                    rpm: cpu_rpm,
                    duty_pct: cpu_duty,
                    angle_rad: self.motion.fan_angles[0],
                    editable: cpu_editable,
                    is_fan_stop: false,
                    status_label: cpu_badge,
                },
            );

            ui.add_space(6.0);

            let gpu_ref = snap.and_then(|s| s.gpu.as_ref());
            let gpu_fan_rpm = gpu_ref.and_then(|g| g.fan_rpm);
            let gpu_fan_pct = gpu_ref.and_then(|g| g.fan_pct.map(|p| p.min(100) as u8));
            let fan_stop = is_gpu_fan_stop(gpu_fan_rpm, gpu_fan_pct);
            let gpu_badge = if fan_stop {
                "Zero-RPM · An toàn"
            } else {
                "NVML Read-Only"
            };
            render_compact_fan_card(
                ui,
                palette,
                &CompactFanCard {
                    title: "GPU Fan1 · NVML",
                    rpm: gpu_fan_rpm,
                    duty_pct: gpu_fan_pct,
                    angle_rad: self.motion.fan_angles[7],
                    editable: false,
                    is_fan_stop: fan_stop,
                    status_label: gpu_badge,
                },
            );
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
                        egui::RichText::new("Kênh chưa xác thực hoặc 0 RPM bị khóa Read-Only")
                            .size(11.0)
                            .color(palette.text_muted),
                    );
                });
            });
            ui.add_space(6.0);

            let mut fan_cards: Vec<FanCardSpec> = Vec::new();
            if mobo_fans.is_empty() {
                fan_cards.push(FanCardSpec {
                    title: "CPU_FAN1 · NCT6687D".to_string(),
                    rpm: None,
                    duty_pct: None,
                    angle_rad: self.motion.fan_angles[0],
                    editable: false,
                    is_fan_stop: false,
                    badge_text: if self.needs_admin_elevation() {
                        "Chờ Admin / PawnIO"
                    } else {
                        "Chờ Super I/O"
                    },
                });
            } else {
                for (idx, fan) in mobo_fans.iter().enumerate() {
                    let active_editable =
                        self.fan_write_enabled() && fan.verified_pwm && fan.rpm > 0;
                    let badge_text = if active_editable {
                        "Editable PWM · ch0"
                    } else if fan.rpm == 0 {
                        "Locked 0 RPM (Read-Only)"
                    } else {
                        "Locked Read-Only"
                    };
                    fan_cards.push(FanCardSpec {
                        title: format!("{} · CH{}", fan.label, fan.channel),
                        rpm: Some(fan.rpm),
                        duty_pct: fan.duty_pct,
                        angle_rad: self.motion.fan_angles[idx.min(6)],
                        editable: active_editable,
                        is_fan_stop: false,
                        badge_text,
                    });
                }
            }
            let gpu_rpm = gpu_ref.and_then(|g| g.fan_rpm);
            let gpu_pct = gpu_ref.and_then(|g| g.fan_pct.map(|p| p.min(100) as u8));
            let gpu_stop = is_gpu_fan_stop(gpu_rpm, gpu_pct);
            fan_cards.push(FanCardSpec {
                title: "GPU Fan1 · NVML".to_string(),
                rpm: gpu_rpm,
                duty_pct: gpu_pct,
                angle_rad: self.motion.fan_angles[7],
                editable: false,
                is_fan_stop: gpu_stop,
                badge_text: if gpu_stop {
                    "Fan-Stop · NVML"
                } else {
                    "Read-Only Telemetry"
                },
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
                    let op_str = match snap.as_ref().and_then(effective_display_duty) {
                        Some(d) => format!(
                            "{:.0}°C → {}% | Ramp-down: {}s",
                            self.motion.op_dot_temp, d, self.draft_curve.ramp_down_delay_secs
                        ),
                        None => format!(
                            "Chờ cảm biến / BIOS Auto | Ramp-down: {}s",
                            self.draft_curve.ramp_down_delay_secs
                        ),
                    };
                    ui.label(
                        egui::RichText::new(op_str)
                            .font(FontId::monospace(11.0))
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
                        .size(12.5)
                        .strong(),
                );
                ui.add_space(4.0);
                let mut remove_idx: Option<usize> = None;
                let count = self.draft_curve.points.len();
                for (idx, pt) in self.draft_curve.points.iter_mut().enumerate().take(count) {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(format!("#{}", idx + 1))
                                .font(FontId::monospace(11.5))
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
                        .size(12.5)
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
            let apply_btn = egui::Button::new(
                egui::RichText::new("Lưu & Áp dụng")
                    .strong()
                    .color(palette.text_primary),
            )
            .fill(palette.accent_soft)
            .stroke(Stroke::new(1.0, palette.accent));
            if ui.add(apply_btn).clicked() {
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

            if ui.button("Trả BIOS Auto").clicked() {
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
        let desired_size = Vec2::new(ui.available_width().max(320.0), 238.0);
        let (outer_rect, response) = ui.allocate_exact_size(desired_size, Sense::click_and_drag());
        self.canvas_hovered = self.canvas_hovered || response.hovered();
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
            let tx =
                ((temp_c - CURVE_TEMP_MIN) / (CURVE_TEMP_MAX - CURVE_TEMP_MIN)).clamp(0.0, 1.0);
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
                palette.teal.r(),
                palette.teal.g(),
                palette.teal.b(),
                if palette.is_dark { 22 } else { 15 },
            ),
        );
        painter.rect_filled(
            Rect::from_min_max(Pos2::new(x60, plot_rect.min.y), Pos2::new(x80, plot_rect.max.y)),
            CornerRadius::ZERO,
            Color32::from_rgba_unmultiplied(
                palette.warm.r(),
                palette.warm.g(),
                palette.warm.b(),
                if palette.is_dark { 20 } else { 15 },
            ),
        );
        painter.rect_filled(
            Rect::from_min_max(Pos2::new(x80, plot_rect.min.y), plot_rect.max),
            CornerRadius::ZERO,
            Color32::from_rgba_unmultiplied(
                palette.hot.r(),
                palette.hot.g(),
                palette.hot.b(),
                if palette.is_dark { 20 } else { 16 },
            ),
        );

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

        // >= 88°C 100% thermal override marker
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

        // Safety floor band + label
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

        // Compact legend pill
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
                220,
            ),
        );
        painter.text(
            Pos2::new(legend_rect.min.x + 8.0, legend_rect.center().y),
            egui::Align2::LEFT_CENTER,
            format!(
                "Calm <60° · Warm 60–79° · Hot ≥80° | Dải mờ: ±{:.0}°C Hyst",
                self.draft_curve.hysteresis_c
            ),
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

        // Operating-point dot (only when CPU temp is valid)
        if self.latest_snapshot.as_ref().and_then(|s| s.cpu_temp_c).is_some() {
            let op_pos = to_screen(self.motion.op_dot_temp, self.motion.op_dot_duty);
            painter.line_segment(
                [
                    Pos2::new(op_pos.x, plot_rect.min.y),
                    Pos2::new(op_pos.x, plot_rect.max.y),
                ],
                Stroke::new(
                    1.0,
                    Color32::from_rgba_unmultiplied(
                        palette.safe.r(),
                        palette.safe.g(),
                        palette.safe.b(),
                        140,
                    ),
                ),
            );
            painter.circle_filled(
                op_pos,
                10.0,
                Color32::from_rgba_unmultiplied(
                    palette.safe.r(),
                    palette.safe.g(),
                    palette.safe.b(),
                    52,
                ),
            );
            painter.circle_filled(op_pos, 5.2, palette.safe);
            painter.circle_stroke(op_pos, 5.2, Stroke::new(1.5, palette.bg_base));
        }

        // Find hovered node for interactive tooltip
        let hovered_idx = response.hover_pos().and_then(|pointer| {
            self.draft_curve
                .points
                .iter()
                .enumerate()
                .filter_map(|(i, pt)| {
                    let dist = to_screen(pt.temp_c, pt.duty_pct as f32).distance(pointer);
                    (dist <= 14.0).then_some((i, dist))
                })
                .min_by(|a, b| a.1.total_cmp(&b.1))
                .map(|(i, _)| i)
        });

        // Rounded draggable control nodes
        for (idx, pt) in self.draft_curve.points.iter().enumerate() {
            let pos = screen_points[idx];
            let active = self.dragged_point_idx == Some(idx) || hovered_idx == Some(idx);
            let radius = if active { 7.5 } else { 5.8 };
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

        // Floating tooltip when dragging or hovering a control point
        if let Some(idx) = self.dragged_point_idx.or(hovered_idx) {
            if let Some(pt) = self.draft_curve.points.get(idx) {
                let pos = screen_points[idx];
                let tip = format!("Node #{}: {:.0}°C · {}% PWM", idx + 1, pt.temp_c, pt.duty_pct);
                let galley =
                    painter.layout_no_wrap(tip, FontId::monospace(10.5), palette.text_primary);
                let tip_sz = galley.size() + Vec2::new(12.0, 8.0);
                let tx = (pos.x + 12.0).min(plot_rect.max.x - tip_sz.x - 4.0);
                let ty = (pos.y - tip_sz.y - 8.0).max(plot_rect.min.y + 4.0);
                let tip_rect = Rect::from_min_size(Pos2::new(tx, ty), tip_sz);
                painter.rect_filled(tip_rect, CornerRadius::same(6), palette.bg_elevated);
                painter.rect_stroke(
                    tip_rect,
                    CornerRadius::same(6),
                    Stroke::new(1.0, palette.accent),
                    egui::StrokeKind::Inside,
                );
                painter.galley(tip_rect.min + Vec2::new(6.0, 4.0), galley, palette.text_primary);
            }
        }
    }

    fn render_power_gpu_tab(&mut self, ui: &mut egui::Ui, palette: &ThemePalette) {
        let snap = self.latest_snapshot.clone();
        let plans = self
            .state_init
            .as_ref()
            .map(|s| s.power_plans.clone())
            .unwrap_or_default();

        // Windows Power Plan selector cards with distinct plan icons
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
                            let lower = plan.name.to_ascii_lowercase();
                            let icon_col = if is_active {
                                palette.accent
                            } else {
                                palette.text_secondary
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
                                            paint_icon(ui, 16.0, |p, r| {
                                                if lower.contains("high")
                                                    || lower.contains("ultimate")
                                                {
                                                    draw_power_icon(p, r, icon_col);
                                                } else if lower.contains("saver") {
                                                    draw_eco_icon(p, r, icon_col);
                                                } else {
                                                    draw_balance_icon(p, r, icon_col);
                                                }
                                            });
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
                                                        status_pill(
                                                            ui,
                                                            palette.safe,
                                                            "Active",
                                                            None,
                                                        );
                                                    },
                                                );
                                            }
                                        });
                                        ui.add_space(3.0);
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
                    self.toast
                        .show(format!("Đã kích hoạt Power Plan: {name}"), false);
                }
            }
        });

        ui.add_space(8.0);

        // Detailed GTX 1660 Ti (NVML) + Backend Diagnostic Lamps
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
                    metric_row(ui, palette, "Adapter", &gpu.name, palette.text_primary);
                    metric_row(
                        ui,
                        palette,
                        "Nhiệt độ GPU",
                        &fmt_temp(gpu.temp_c),
                        temp_color(palette, gpu.temp_c),
                    );
                    metric_row(
                        ui,
                        palette,
                        "Core Clock",
                        &gpu.clock_mhz
                            .map(|c| format!("{c} MHz"))
                            .unwrap_or_else(|| "N/A".into()),
                        palette.text_primary,
                    );
                    metric_row(
                        ui,
                        palette,
                        "Power Draw",
                        &gpu.power_w
                            .map(|p| format!("{p:.1} W"))
                            .unwrap_or_else(|| "N/A".into()),
                        palette.warm,
                    );
                    let fan_pct_u8 = gpu.fan_pct.map(|p| p.min(100) as u8);
                    let fan_stop = is_gpu_fan_stop(gpu.fan_rpm, fan_pct_u8);
                    let fan_str = if fan_stop {
                        "0 RPM · Fan-Stop".to_string()
                    } else {
                        format!(
                            "{} · {}",
                            gpu.fan_rpm
                                .map(|r| format!("{r} RPM"))
                                .unwrap_or_else(|| "-- RPM".into()),
                            gpu.fan_pct
                                .map(|f| format!("{f}%"))
                                .unwrap_or_else(|| "--%".into()),
                        )
                    };
                    metric_row(
                        ui,
                        palette,
                        "GPU Fan1",
                        &fan_str,
                        if fan_stop {
                            palette.teal
                        } else {
                            palette.text_primary
                        },
                    );
                    ui.add_space(5.0);
                    ui.label(
                        egui::RichText::new(format!(
                            "GPU Utilization: {}",
                            gpu.utilization_pct
                                .map(|u| format!("{u}%"))
                                .unwrap_or_else(|| "N/A".into())
                        ))
                        .font(FontId::monospace(11.0))
                        .color(palette.text_secondary),
                    );
                    draw_smooth_progress_bar(
                        ui,
                        palette,
                        self.motion.gpu_util_bar,
                        palette.safe,
                        6.5,
                    );
                    ui.add_space(4.0);
                    let vram_label = match (gpu.vram_used_mb, gpu.vram_total_mb) {
                        (Some(u), Some(t)) => format!("VRAM: {u} / {t} MB"),
                        _ => "VRAM: N/A".to_string(),
                    };
                    ui.label(
                        egui::RichText::new(vram_label)
                            .font(FontId::monospace(11.0))
                            .color(palette.text_secondary),
                    );
                    draw_smooth_progress_bar(
                        ui,
                        palette,
                        self.motion.vram_bar,
                        palette.accent,
                        6.5,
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
                        draw_shield_icon(p, r, palette.accent, self.board_verified());
                    });
                    ui.label(
                        egui::RichText::new("Trạng thái Backend & Bảo vệ")
                            .size(13.0)
                            .strong(),
                    );
                });
                ui.add_space(6.0);

                let pawnio_ready = snap.as_ref().is_some_and(|s| s.pawnio_ready);
                let is_admin = snap.as_ref().is_some_and(|s| s.is_admin);
                let has_nvml = snap.as_ref().and_then(|s| s.gpu.as_ref()).is_some();
                let conflicts = snap
                    .as_ref()
                    .map(|s| s.conflict_apps.clone())
                    .unwrap_or_default();

                lamp_row(
                    ui,
                    palette,
                    "PawnIO (\\Device\\PawnIO)",
                    if pawnio_ready { "Ready" } else { "Standby" },
                    if pawnio_ready {
                        palette.safe
                    } else {
                        palette.warm
                    },
                    pawnio_ready,
                );
                lamp_row(
                    ui,
                    palette,
                    "LpcIO (NCT6687D)",
                    if pawnio_ready && self.board_verified() {
                        "Verified MS-7D20"
                    } else if pawnio_ready {
                        "Read-Only"
                    } else {
                        "Chờ PawnIO"
                    },
                    if pawnio_ready && self.board_verified() {
                        palette.safe
                    } else {
                        palette.readonly
                    },
                    pawnio_ready,
                );
                lamp_row(
                    ui,
                    palette,
                    "NVML GPU",
                    if has_nvml { "Active" } else { "Unavailable" },
                    if has_nvml {
                        palette.safe
                    } else {
                        palette.readonly
                    },
                    has_nvml,
                );
                lamp_row(
                    ui,
                    palette,
                    "WM_POWERBROADCAST",
                    "Armed (Sleep/Resume)",
                    palette.calm,
                    true,
                );
                lamp_row(
                    ui,
                    palette,
                    r"Global\Access_ISABUS.HTP.Method",
                    "Mutex Guarded",
                    palette.safe,
                    true,
                );
                lamp_row(
                    ui,
                    palette,
                    "Quyền tiến trình",
                    if is_admin { "Admin" } else { "User" },
                    if is_admin {
                        palette.safe
                    } else {
                        palette.warm
                    },
                    is_admin,
                );
                lamp_row(
                    ui,
                    palette,
                    "Xung đột phần mềm quạt",
                    if conflicts.is_empty() {
                        "Không phát hiện"
                    } else {
                        "Đang chạy!"
                    },
                    if conflicts.is_empty() {
                        palette.safe
                    } else {
                        palette.hot
                    },
                    conflicts.is_empty(),
                );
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
                            .font(FontId::monospace(11.0))
                            .color(palette.accent),
                    );
                    ui.add_space(8.0);
                    ui.label(
                        egui::RichText::new("■ Power (W)")
                            .font(FontId::monospace(11.0))
                            .color(palette.warm),
                    );
                });
            });
            ui.add_space(6.0);
            let hovered = draw_dual_sparkline(
                ui,
                palette,
                &self.sparkline,
                104.0,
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
                    color: palette.accent,
                    min_y: 200.0,
                    max_y: 2100.0,
                    value_fn: |s| s.gpu_clock_mhz,
                }),
            );
            self.canvas_hovered = self.canvas_hovered || hovered;
        });
    }

    fn render_settings_tab(&mut self, ui: &mut egui::Ui, palette: &ThemePalette) {
        // Appearance, Accent Preset & Motion
        card_frame(ui, palette, |ui| {
            ui.label(
                egui::RichText::new("Giao diện, Accent Preset & Chuyển động")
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

            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label("Accent Preset:");
                for preset in AccentPreset::ALL {
                    let (swatch, _, _) = accent_tokens(palette.is_dark, preset);
                    let selected = self.ui_settings.accent == preset;
                    let fill = if selected {
                        palette.accent_soft
                    } else {
                        palette.bg_elevated
                    };
                    let stroke = if selected {
                        Stroke::new(1.2, swatch)
                    } else {
                        Stroke::new(1.0, palette.border_subtle)
                    };
                    let resp = egui::Frame::new()
                        .fill(fill)
                        .stroke(stroke)
                        .corner_radius(CornerRadius::same(PILL_RADIUS))
                        .inner_margin(egui::Margin::symmetric(10, 5))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                paint_icon(ui, 12.0, |p, r| {
                                    p.circle_filled(r.center(), 4.5, swatch);
                                });
                                ui.label(
                                    egui::RichText::new(preset.to_string())
                                        .size(12.0)
                                        .strong()
                                        .color(palette.text_primary),
                                );
                            });
                        })
                        .response
                        .interact(Sense::click());
                    if resp.clicked() {
                        self.ui_settings.accent = preset;
                        changed = true;
                    }
                }
            });

            ui.add_space(4.0);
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
                    "Lưu ý: Registry/Task Scheduler autostart không bị sửa đổi tự động khi chưa có xác nhận người dùng.",
                )
                .size(11.0)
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
                        .size(11.0)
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
                        self.toast.show(
                            "Hãy nhập hoặc chọn preset đường dẫn trước khi Import",
                            true,
                        );
                    }
                }
            });
        });

        ui.add_space(8.0);

        // Diagnostics export + Version / Module / Paths
        card_frame(ui, palette, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Phiên bản, Module & Đường dẫn hệ thống")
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

            ui.horizontal(|ui| {
                stat_chip(
                    ui,
                    palette,
                    "Phiên bản",
                    concat!("msi_lite v", env!("CARGO_PKG_VERSION")),
                    palette.accent,
                );
                stat_chip(ui, palette, "Bo mạch", "MSI B560M-A PRO (MS-7D20)", palette.teal);
                stat_chip(
                    ui,
                    palette,
                    "Modules",
                    "PawnIO 2.2.0 · LpcIO.bin · NVML",
                    palette.text_secondary,
                );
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

    fn render_status_footer(&mut self, ui: &mut egui::Ui, palette: &ThemePalette) {
        let floor = self.draft_curve.safety_floor_pct.max(MIN_SAFETY_FLOOR_PCT);
        let grace = self.draft_polling.wake_grace_secs;
        let note = self
            .latest_snapshot
            .as_ref()
            .and_then(|s| s.status_note.as_deref())
            .unwrap_or("An toàn: 0x2E/0x4E bị khóa khi thiếu PawnIO đã xác thực");
        let log_path = self
            .state_init
            .as_ref()
            .map(|s| s.log_path.clone())
            .unwrap_or_default();

        egui::Frame::new()
            .fill(palette.bg_surface)
            .stroke(Stroke::new(1.0, palette.border_subtle))
            .inner_margin(egui::Margin::symmetric(12, 4))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(format!(
                            "Safety Floor ≥ {floor}% · Thermal Clamp 88°C · Wake Grace {grace}s"
                        ))
                        .font(FontId::monospace(10.5))
                        .color(palette.text_secondary),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if !log_path.is_empty()
                            && ui
                                .small_button("Mở Log")
                                .on_hover_text("Mở thư mục nhật ký trong Explorer")
                                .clicked()
                        {
                            open_directory_in_shell(&log_path);
                        }
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(note)
                                    .size(11.0)
                                    .color(palette.text_muted),
                            )
                            .truncate(),
                        );
                    });
                });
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
        self.poll_elevation(&ctx);

        if self.capture.is_some() {
            self.step_capture(&ctx);
        }

        if ctx.input(|i| i.viewport().close_requested()) {
            self.notify_window_closing();
        }

        let dt = ctx.input(|i| i.unstable_dt).clamp(0.0, 0.05);
        self.canvas_hovered = false;
        self.update_motion(dt);
        let palette = apply_theme(
            &ctx,
            self.ui_settings.theme,
            self.ui_settings.accent,
            self.ui_settings.reduced_motion,
        );

        egui::Panel::top("msi_lite_header")
            .show_separator_line(false)
            .frame(egui::Frame::NONE)
            .show(ui, |ui| {
                self.render_top_header(&ctx, ui, &palette);
            });

        egui::Panel::bottom("msi_lite_status_footer")
            .show_separator_line(false)
            .frame(egui::Frame::NONE)
            .show(ui, |ui| {
                self.render_status_footer(ui, &palette);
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
                    .inner_margin(egui::Margin::same(10)),
            )
            .show(ui, |ui| {
                let content_w = ui.available_width().max(300.0);
                self.render_banners(ui, &palette);
                if self.tab == ActiveTab::Overview && content_w >= 720.0 && ui.available_height() >= 430.0 {
                    self.render_overview_tab(ui, &palette, dt);
                } else {
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            let scroll_w = (ui.available_width() - 6.0).max(300.0);
                            ui.set_max_width(scroll_w);
                            match self.tab {
                                ActiveTab::Overview => self.render_overview_tab(ui, &palette, dt),
                                ActiveTab::Fans => self.render_fans_tab(ui, &palette),
                                ActiveTab::PowerGpu => self.render_power_gpu_tab(ui, &palette),
                                ActiveTab::Settings => self.render_settings_tab(ui, &palette),
                            }
                        });
                }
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

struct HeroKpiSpec<'a> {
    title: &'a str,
    gauge_frac: f32,
    gauge_style: GaugeStyle,
    gauge_val: String,
    gauge_unit: &'a str,
    line1: String,
    line2: String,
    line3: String,
    bar_frac: f32,
    bar_color: Color32,
    icon_fn: &'a dyn Fn(&egui::Painter, Rect),
}

struct CompactFanCard<'a> {
    title: &'a str,
    rpm: Option<u32>,
    duty_pct: Option<u8>,
    angle_rad: f32,
    editable: bool,
    is_fan_stop: bool,
    status_label: &'a str,
}

fn render_compact_fan_card(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    card: &CompactFanCard<'_>,
) {
    let ring_col = if card.is_fan_stop {
        palette.teal
    } else if card.editable {
        palette.safe
    } else if card.rpm.unwrap_or(0) > 0 {
        palette.accent
    } else {
        palette.readonly
    };

    egui::Frame::new()
        .fill(palette.bg_elevated)
        .stroke(Stroke::new(1.0, palette.border_subtle))
        .corner_radius(CornerRadius::same(CONTROL_RADIUS))
        .inner_margin(egui::Margin::same(9))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                paint_icon(ui, 50.0, |p, r| {
                    draw_fan_hub_gauge(
                        p,
                        r,
                        palette,
                        card.duty_pct,
                        card.rpm,
                        card.angle_rad,
                        ring_col,
                        card.is_fan_stop,
                    );
                });
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(card.title)
                                .size(11.5)
                                .strong()
                                .color(palette.text_primary),
                        )
                        .truncate(),
                    );
                    let readout = if card.is_fan_stop {
                        "0 RPM · Fan-Stop".to_string()
                    } else {
                        let rpm_str = card
                            .rpm
                            .map(|r| format!("{r} RPM"))
                            .unwrap_or_else(|| "-- RPM".to_string());
                        let duty_str = card
                            .duty_pct
                            .map(|d| format!("{d}%"))
                            .unwrap_or_else(|| "--%".to_string());
                        format!("{rpm_str} · {duty_str}")
                    };
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(readout)
                                .font(FontId::monospace(11.0))
                                .strong()
                                .color(if card.is_fan_stop {
                                    palette.teal
                                } else {
                                    palette.text_secondary
                                }),
                        )
                        .truncate(),
                    );
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        paint_icon(ui, 12.0, |p, r| {
                            draw_lock_icon(p, r, ring_col, !card.editable);
                        });
                        ui.label(
                            egui::RichText::new(card.status_label)
                                .size(10.5)
                                .color(ring_col),
                        );
                    });
                });
            });
        });
}

struct FanCardSpec {
    title: String,
    rpm: Option<u32>,
    duty_pct: Option<u8>,
    angle_rad: f32,
    editable: bool,
    is_fan_stop: bool,
    badge_text: &'static str,
}

fn render_fan_cards_grid(ui: &mut egui::Ui, palette: &ThemePalette, cards: &[FanCardSpec]) {
    let avail = ui.available_width();
    let cols = if avail >= 740.0 && cards.len() >= 4 {
        4
    } else if avail >= 460.0 {
        2
    } else {
        1
    };
    let gap = 8.0;
    let card_w = ((avail - gap * (cols as f32 - 1.0)) / cols as f32).max(160.0);

    for row in cards.chunks(cols) {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for card in row {
                ui.allocate_ui_with_layout(
                    Vec2::new(card_w, 70.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        render_compact_fan_card(
                            ui,
                            palette,
                            &CompactFanCard {
                                title: &card.title,
                                rpm: card.rpm,
                                duty_pct: card.duty_pct,
                                angle_rad: card.angle_rad,
                                editable: card.editable,
                                is_fan_stop: card.is_fan_stop,
                                status_label: card.badge_text,
                            },
                        );
                    },
                );
            }
        });
        ui.add_space(4.0);
    }
}

fn toggle_chip(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    label: &str,
    color: Color32,
    enabled: &mut bool,
) {
    let fill = if *enabled {
        Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 32)
    } else {
        palette.bg_elevated
    };
    let stroke_col = if *enabled { color } else { palette.border_subtle };
    let text_col = if *enabled {
        palette.text_primary
    } else {
        palette.text_muted
    };
    let resp = egui::Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, stroke_col))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(label).font(FontId::monospace(10.0)).color(text_col));
        })
        .response
        .interact(Sense::click());
    if resp.clicked() {
        *enabled = !*enabled;
    }
}

fn stat_chip(ui: &mut egui::Ui, palette: &ThemePalette, title: &str, val: &str, color: Color32) {
    egui::Frame::new()
        .fill(palette.bg_elevated)
        .stroke(Stroke::new(1.0, palette.border_subtle))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(7, 3))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                ui.label(egui::RichText::new(title).size(10.5).strong().color(color));
                ui.label(
                    egui::RichText::new(val)
                        .font(FontId::monospace(10.5))
                        .color(palette.text_secondary),
                );
            });
        });
}

fn ctx_row(ui: &mut egui::Ui, palette: &ThemePalette, key: &str, val: &str, val_col: Color32) {
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(key).size(10.5).color(palette.text_muted));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add(
                egui::Label::new(
                    egui::RichText::new(val)
                        .font(FontId::monospace(10.5))
                        .strong()
                        .color(val_col),
                )
                .truncate(),
            );
        });
    });
}

fn metric_row(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    label: &str,
    value: &str,
    val_col: Color32,
) {
    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new(format!("{label}:"))
                .size(11.5)
                .color(palette.text_muted),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(
                egui::RichText::new(value)
                    .font(FontId::monospace(11.5))
                    .strong()
                    .color(val_col),
            );
        });
    });
}

fn lamp_row(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    label: &str,
    value: &str,
    color: Color32,
    active: bool,
) {
    ui.horizontal(|ui| {
        let (dot_rect, _) = ui.allocate_exact_size(Vec2::splat(12.0), Sense::hover());
        draw_status_lamp(ui.painter(), dot_rect.center(), color, active);
        ui.label(
            egui::RichText::new(label)
                .size(11.5)
                .color(palette.text_secondary),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(
                egui::RichText::new(value)
                    .font(FontId::monospace(11.0))
                    .strong()
                    .color(color),
            );
        });
    });
}

fn readonly_field(ui: &mut egui::Ui, palette: &ThemePalette, label: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new(format!("{label}:"))
                .font(FontId::monospace(11.5))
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

fn short_plan_name(name: &str) -> &str {
    let lower = name.to_ascii_lowercase();
    if lower.contains("ultimate") {
        "Ultimate"
    } else if lower.contains("high") {
        "High Perf"
    } else if lower.contains("saver") {
        "Power Saver"
    } else if lower.contains("balanced") {
        "Balanced"
    } else {
        name
    }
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

fn profile_curve_summary(profile: FanProfile, curve: &CurveConfig) -> String {
    match profile {
        FanProfile::BiosAuto => "BIOS Auto: điều tốc phần cứng gốc NCT6687D".to_string(),
        FanProfile::Silent => "Curve: 35°→25% · 55°→35% · 70°→55% · 82°→85%".to_string(),
        FanProfile::Balanced => "Curve: 35°→30% · 55°→45% · 70°→70% · 82°→95%".to_string(),
        FanProfile::Gaming => "Curve: 35°→40% · 50°→60% · 65°→85% · 78°→100%".to_string(),
        FanProfile::Custom => {
            let pts: Vec<String> = curve
                .points
                .iter()
                .take(4)
                .map(|p| format!("{:.0}°→{}%", p.temp_c, p.duty_pct))
                .collect();
            format!("Custom: {}", pts.join(" · "))
        }
    }
}

fn primary_mobo_rpm(snap: &TelemetrySnapshot) -> Option<u32> {
    snap.fan_rpm
        .iter()
        .filter(|f| f.source == FanSource::Motherboard)
        .find(|f| f.channel == 0)
        .or_else(|| snap.fan_rpm.iter().find(|f| f.source == FanSource::Motherboard))
        .map(|f| f.rpm)
}

/// Returns true only when GPU Fan1 is at 0% duty and stopped (0 or unknown RPM).
pub(crate) fn is_gpu_fan_stop(rpm: Option<u32>, duty_pct: Option<u8>) -> bool {
    duty_pct == Some(0) && rpm.is_none_or(|r| r == 0)
}

/// Computes the real PWM duty % to display on the Mainboard card and chart,
/// strictly avoiding fake `100%` values from `StaleFallback` when sensors are absent.
pub(crate) fn effective_display_duty(snap: &TelemetrySnapshot) -> Option<u8> {
    if snap.safety_state == SafetyState::ThermalOverride && snap.cpu_temp_c.is_some() {
        return Some(100);
    }
    if snap.mobo_temp_c.is_none() && snap.fan_rpm.is_empty() {
        return None;
    }
    if snap.fan_write_enabled
        && snap.active_profile != FanProfile::BiosAuto
        && snap.safety_state != SafetyState::StaleFallback
    {
        return snap.target_duty_pct;
    }
    snap.fan_rpm
        .iter()
        .filter(|f| f.source == FanSource::Motherboard)
        .find(|f| f.channel == 0)
        .or_else(|| snap.fan_rpm.iter().find(|f| f.source == FanSource::Motherboard))
        .and_then(|f| f.duty_pct)
}

pub(crate) fn mainboard_status_label(snap: &TelemetrySnapshot) -> &'static str {
    if snap.safety_state == SafetyState::ThermalOverride && snap.cpu_temp_c.is_some() {
        "Thermal 100%"
    } else if !snap.is_admin && !snap.pawnio_ready {
        "Chờ Admin"
    } else if !snap.pawnio_ready && snap.fan_rpm.is_empty() {
        "Standby"
    } else if snap.active_profile == FanProfile::BiosAuto {
        "BIOS Auto"
    } else if snap.fan_write_enabled && snap.safety_state == SafetyState::Normal {
        "Active PWM"
    } else {
        "Read-Only"
    }
}

pub(crate) fn mainboard_card_color(palette: &ThemePalette, snap: &TelemetrySnapshot) -> Color32 {
    if snap.safety_state == SafetyState::ThermalOverride && snap.cpu_temp_c.is_some() {
        palette.hot
    } else if snap.safety_state == SafetyState::WakeGrace {
        palette.calm
    } else if snap.fan_write_enabled && snap.safety_state == SafetyState::Normal {
        palette.safe
    } else {
        palette.readonly
    }
}

pub(crate) fn live_mode_badge(
    snap: Option<&TelemetrySnapshot>,
    active_profile: FanProfile,
    fan_write_enabled: bool,
    palette: &ThemePalette,
) -> (&'static str, Color32) {
    let Some(s) = snap else {
        return ("READ-ONLY", palette.readonly);
    };
    if s.safety_state == SafetyState::ThermalOverride && s.cpu_temp_c.is_some() {
        ("THERMAL OVERRIDE", palette.hot)
    } else if s.safety_state == SafetyState::WakeGrace {
        ("WAKE GRACE", palette.calm)
    } else if !s.is_admin && !s.pawnio_ready {
        ("READ-ONLY · USER", palette.warm)
    } else if fan_write_enabled
        && active_profile != FanProfile::BiosAuto
        && s.safety_state == SafetyState::Normal
    {
        ("ACTIVE PWM · ch0", palette.safe)
    } else if active_profile == FanProfile::BiosAuto {
        if s.pawnio_ready || s.board_verified {
            ("BIOS AUTO · NCT6687D", palette.calm)
        } else {
            ("BIOS AUTO · STANDBY", palette.readonly)
        }
    } else {
        ("READ-ONLY · NCT6687D", palette.readonly)
    }
}

fn fmt_temp(temp: Option<f32>) -> String {
    match temp {
        Some(t) if t.is_finite() => format!("{t:.1}°C"),
        _ => "--".to_string(),
    }
}

fn fmt_temp_compact(temp: Option<f32>) -> String {
    match temp {
        Some(t) if t.is_finite() => format!("{t:.0}°C"),
        _ => "--".to_string(),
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

    fn sample_user_stale_snapshot() -> TelemetrySnapshot {
        TelemetrySnapshot {
            timestamp_unix_ms: 0,
            cpu_temp_c: None,
            mobo_temp_c: None,
            cpu_usage_pct: 12.0,
            ram_used_mb: 6000,
            ram_total_mb: 16000,
            fan_rpm: vec![],
            gpu: None,
            active_power_plan: None,
            backend_kind: BackendKind::Hybrid,
            stale_ticks: 4,
            safety_state: SafetyState::StaleFallback,
            active_profile: FanProfile::BiosAuto,
            target_duty_pct: Some(100),
            fan_write_enabled: false,
            board_verified: false,
            super_io_chip: Some("Nuvoton NCT6687D".to_string()),
            conflict_apps: vec![],
            pawnio_ready: false,
            is_admin: false,
            status_note: None,
        }
    }

    #[test]
    fn user_stale_fallback_never_displays_fake_100_pwm() {
        let snap = sample_user_stale_snapshot();
        assert_eq!(effective_display_duty(&snap), None);
        assert_eq!(mainboard_status_label(&snap), "Chờ Admin");
        let palette = ThemePalette::dark();
        assert_eq!(mainboard_card_color(&palette, &snap), palette.readonly);
        assert_eq!(
            live_mode_badge(Some(&snap), snap.active_profile, snap.fan_write_enabled, &palette).0,
            "READ-ONLY · USER"
        );
    }

    #[test]
    fn gpu_fan_stop_detects_zero_pct_with_none_or_zero_rpm() {
        assert!(is_gpu_fan_stop(None, Some(0)));
        assert!(is_gpu_fan_stop(Some(0), Some(0)));
        assert!(!is_gpu_fan_stop(Some(1200), Some(35)));
        assert!(!is_gpu_fan_stop(Some(800), Some(0)));
    }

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
                cpu_load_pct: None,
                fan_duty_pct: None,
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
        let redacted =
            redact_pii_path(r"C:\Users\Sample User\AppData\Roaming\msi_lite\config.toml");
        assert!(!redacted.contains("Sample User"));
        assert!(redacted.contains(r"C:\Users\<USER>\AppData\Roaming\msi_lite\config.toml"));
    }
}
