use crate::error::UiError;
use crate::ipc::{IpcClientMessage, IpcServerMessage, read_ipc_line, write_ipc_line};
use eframe::egui::{self, Color32, CornerRadius, Pos2, Rect, Sense, Stroke, Vec2};
use msi_contracts::{
    BackendKind, CurveConfig, FanCurvePoint, FanProfile, PollingConfig, SafetyState,
    TelemetrySnapshot, UiCommand, UiStateInit,
};
use std::io::BufReader;
use std::net::{Shutdown, TcpStream};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

const MIN_SAFETY_FLOOR_PCT: u8 = 25;
const CURVE_TEMP_MIN: f32 = 20.0;
const CURVE_TEMP_MAX: f32 = 100.0;
const DEFAULT_UI_POLL_MS: u64 = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveTab {
    Overview,
    FanCurve,
    Settings,
}

/// Launches the lazy `--ui-window` dashboard over an authenticated local TCP IPC socket.
///
/// Clicking the window close button (`X`) sends [`UiCommand::SetUiVisible(false)`],
/// closes the IPC socket, and lets `eframe::run_native` return so the render loop and
/// OpenGL context are 100% destroyed while the Tray process remains lightweight.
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
            .with_title("msi_lite — Hardware & Fan Control")
            .with_inner_size([860.0, 620.0])
            .with_min_inner_size([720.0, 500.0]),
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
            configure_minimal_dark_theme(&cc.egui_ctx);
            if let Ok(mut guard) = ctx_slot_for_app.lock() {
                *guard = Some(cc.egui_ctx.clone());
            }
            Ok(Box::new(MsiLiteWindowApp::new(msg_rx, writer_stream)))
        }),
    )
    .map_err(|err| UiError::Window(err.to_string()))
}

fn configure_minimal_dark_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = Color32::from_rgb(18, 22, 30);
    visuals.window_fill = Color32::from_rgb(18, 22, 30);
    visuals.extreme_bg_color = Color32::from_rgb(12, 15, 22);
    visuals.faint_bg_color = Color32::from_rgb(25, 31, 42);
    visuals.widgets.noninteractive.bg_fill = Color32::from_rgb(26, 32, 44);
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, Color32::from_rgb(45, 55, 72));
    visuals.widgets.inactive.bg_fill = Color32::from_rgb(33, 41, 56);
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(46, 58, 78);
    visuals.widgets.active.bg_fill = Color32::from_rgb(56, 114, 196);
    visuals.selection.bg_fill = Color32::from_rgb(37, 99, 235);
    visuals.window_corner_radius = CornerRadius::same(6);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(4);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(4);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(4);
    visuals.widgets.active.corner_radius = CornerRadius::same(4);
    ctx.set_theme(egui::Theme::Dark);
    ctx.set_visuals_of(egui::Theme::Dark, visuals);

    // Disable continuous frame animations to keep idle GPU/CPU minimal.
    ctx.all_styles_mut(|style| {
        style.animation_time = 0.0;
    });
}

struct MsiLiteWindowApp {
    rx: Receiver<IpcServerMessage>,
    ipc_writer: Arc<Mutex<Option<TcpStream>>>,
    tab: ActiveTab,
    state_init: Option<UiStateInit>,
    latest_snapshot: Option<TelemetrySnapshot>,
    draft_curve: CurveConfig,
    draft_polling: PollingConfig,
    selected_power_plan_guid: String,
    import_path_input: String,
    last_error: Option<String>,
    last_status: Option<String>,
    dragged_point_idx: Option<usize>,
    sent_close_cmd: bool,
    remote_shutdown: bool,
}

impl MsiLiteWindowApp {
    fn new(
        rx: Receiver<IpcServerMessage>,
        ipc_writer: Arc<Mutex<Option<TcpStream>>>,
    ) -> Self {
        Self {
            rx,
            ipc_writer,
            tab: ActiveTab::Overview,
            state_init: None,
            latest_snapshot: None,
            draft_curve: CurveConfig::default(),
            draft_polling: PollingConfig::default(),
            selected_power_plan_guid: String::new(),
            import_path_input: String::new(),
            last_error: None,
            last_status: None,
            dragged_point_idx: None,
            sent_close_cmd: false,
            remote_shutdown: false,
        }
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

    fn drain_ipc_messages(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                IpcServerMessage::StateInit(init) => {
                    self.draft_curve = normalize_curve(init.curve.clone());
                    self.draft_polling = init.polling;
                    if let Some(snap) = init.latest_snapshot.clone() {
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
                    self.latest_snapshot = Some(snapshot);
                }
                IpcServerMessage::Error { message } => {
                    self.last_error = Some(message);
                }
                IpcServerMessage::Shutdown => {
                    self.remote_shutdown = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
    }

    fn render_top_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.heading("msi_lite");
            ui.separator();

            ui.selectable_value(&mut self.tab, ActiveTab::Overview, "Overview");
            ui.selectable_value(&mut self.tab, ActiveTab::FanCurve, "Fan Curve");
            ui.selectable_value(&mut self.tab, ActiveTab::Settings, "Settings & Import");

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let safety = self
                    .latest_snapshot
                    .as_ref()
                    .map(|s| s.safety_state)
                    .unwrap_or(SafetyState::ReadOnly);
                badge(ui, &format!("Safety: {safety}"), safety_color(safety));

                let backend = self
                    .latest_snapshot
                    .as_ref()
                    .map(|s| s.backend_kind)
                    .unwrap_or(BackendKind::Hybrid);
                badge(
                    ui,
                    &format!("Backend: {backend}"),
                    Color32::from_rgb(56, 139, 253),
                );

                badge(
                    ui,
                    &format!("Profile: {}", self.active_profile()),
                    Color32::from_rgb(16, 185, 129),
                );
            });
        });
    }

    fn render_banners(&mut self, ui: &mut egui::Ui) {
        if !self.fan_write_enabled() {
            egui::Frame::new()
                .fill(Color32::from_rgb(66, 46, 16))
                .stroke(Stroke::new(1.0, Color32::from_rgb(245, 158, 11)))
                .corner_radius(CornerRadius::same(4))
                .inner_margin(egui::Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.colored_label(
                            Color32::from_rgb(252, 211, 77),
                            "⚠ READ-ONLY / DRY-RUN MODE: Điều khiển ghi PWM quạt đang tắt. Hệ thống chỉ giám sát cảm biến và mô phỏng fan curve an toàn.",
                        );
                    });
                });
        }

        if let Some(err) = self.last_error.clone() {
            egui::Frame::new()
                .fill(Color32::from_rgb(72, 24, 28))
                .stroke(Stroke::new(1.0, Color32::from_rgb(239, 68, 68)))
                .corner_radius(CornerRadius::same(4))
                .inner_margin(egui::Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.colored_label(Color32::from_rgb(254, 202, 202), err);
                        if ui.small_button("Dismiss").clicked() {
                            self.last_error = None;
                        }
                    });
                });
        } else if let Some(status) = self.last_status.clone() {
            egui::Frame::new()
                .fill(Color32::from_rgb(20, 56, 44))
                .stroke(Stroke::new(1.0, Color32::from_rgb(16, 185, 129)))
                .corner_radius(CornerRadius::same(4))
                .inner_margin(egui::Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.colored_label(Color32::from_rgb(167, 243, 208), status);
                        if ui.small_button("OK").clicked() {
                            self.last_status = None;
                        }
                    });
                });
        }
    }

    fn render_overview_tab(&mut self, ui: &mut egui::Ui) {
        let active_profile = self.active_profile();
        card_frame(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.strong("Fan Profile:");
                for (profile, label) in [
                    (FanProfile::Silent, "Silent"),
                    (FanProfile::Balanced, "Balanced"),
                    (FanProfile::Gaming, "Gaming"),
                    (FanProfile::BiosAuto, "BIOS Auto"),
                    (FanProfile::Custom, "Custom"),
                ] {
                    if ui.selectable_label(active_profile == profile, label).clicked() {
                        self.send_command(UiCommand::SetProfile(profile));
                    }
                }
            });
        });

        ui.add_space(6.0);

        let snapshot = self.latest_snapshot.clone();
        ui.columns(2, |cols| {
            card_frame(&mut cols[0], |ui| {
                ui.strong("CPU & System");
                ui.separator();
                if let Some(snap) = snapshot.as_ref() {
                    metric_row(ui, "CPU Temp", &fmt_temp(snap.cpu_temp_c));
                    metric_row(ui, "CPU Usage", &format!("{:.1}%", snap.cpu_usage_pct));
                    let usage_norm = (snap.cpu_usage_pct / 100.0).clamp(0.0, 1.0);
                    ui.add(egui::ProgressBar::new(usage_norm).desired_height(6.0));
                    metric_row(ui, "Motherboard Temp", &fmt_temp(snap.mobo_temp_c));
                    metric_row(
                        ui,
                        "RAM",
                        &format!(
                            "{} / {} MB ({:.2} / {:.2} GB)",
                            snap.ram_used_mb,
                            snap.ram_total_mb,
                            snap.ram_used_mb as f32 / 1024.0,
                            snap.ram_total_mb as f32 / 1024.0
                        ),
                    );
                    metric_row(
                        ui,
                        "Target Fan Duty",
                        &snap
                            .target_duty_pct
                            .map(|d| format!("{d}%"))
                            .unwrap_or_else(|| "BIOS Auto".to_string()),
                    );
                    metric_row(ui, "Stale Ticks", &snap.stale_ticks.to_string());
                    if let Some(note) = snap.status_note.as_deref() {
                        ui.add_space(4.0);
                        ui.small(note);
                    }
                } else {
                    ui.label("Đang chờ dữ liệu telemetry từ dịch vụ nền...");
                }
            });

            card_frame(&mut cols[1], |ui| {
                ui.strong("GPU (NVML)");
                ui.separator();
                if let Some(gpu) = snapshot.as_ref().and_then(|s| s.gpu.as_ref()) {
                    metric_row(ui, "Adapter", &gpu.name);
                    metric_row(ui, "GPU Temp", &fmt_temp(gpu.temp_c));
                    metric_row(
                        ui,
                        "Utilization",
                        &gpu.utilization_pct
                            .map(|u| format!("{u}%"))
                            .unwrap_or_else(|| "N/A".to_string()),
                    );
                    metric_row(
                        ui,
                        "VRAM",
                        &match (gpu.vram_used_mb, gpu.vram_total_mb) {
                            (Some(u), Some(t)) => format!("{u} / {t} MB"),
                            _ => "N/A".to_string(),
                        },
                    );
                    metric_row(
                        ui,
                        "Core Clock",
                        &gpu.clock_mhz
                            .map(|c| format!("{c} MHz"))
                            .unwrap_or_else(|| "N/A".to_string()),
                    );
                    metric_row(
                        ui,
                        "Power Draw",
                        &gpu.power_w
                            .map(|p| format!("{p:.1} W"))
                            .unwrap_or_else(|| "N/A".to_string()),
                    );
                    metric_row(
                        ui,
                        "GPU Fan",
                        &gpu.fan_pct
                            .map(|f| format!("{f}%"))
                            .unwrap_or_else(|| "N/A".to_string()),
                    );
                } else {
                    ui.label("Không có dữ liệu GPU (N/A)");
                }
            });
        });

        ui.add_space(6.0);

        card_frame(ui, |ui| {
            ui.strong("Fan RPM");
            ui.separator();
            let fans = snapshot
                .as_ref()
                .map(|s| s.fan_rpm.as_slice())
                .unwrap_or(&[]);
            if fans.is_empty() {
                ui.small(
                    "Chưa đọc được Fan RPM từ Super I/O (cần SharedMemory HWiNFO64/Afterburner hoặc driver tương thích).",
                );
            } else {
                egui::Grid::new("fan_rpm_table")
                    .num_columns(4)
                    .striped(true)
                    .spacing([24.0, 6.0])
                    .show(ui, |ui| {
                        ui.strong("Channel");
                        ui.strong("Label");
                        ui.strong("RPM");
                        ui.strong("Duty %");
                        ui.end_row();
                        for fan in fans {
                            ui.label(format!("FAN{}", fan.channel));
                            ui.label(&fan.label);
                            ui.label(format!("{} RPM", fan.rpm));
                            ui.label(
                                fan.duty_pct
                                    .map(|d| format!("{d}%"))
                                    .unwrap_or_else(|| "N/A".to_string()),
                            );
                            ui.end_row();
                        }
                    });
            }
        });

        ui.add_space(6.0);

        card_frame(ui, |ui| {
            ui.horizontal(|ui| {
                ui.strong("Windows Power Plan:");
                let plans = self
                    .state_init
                    .as_ref()
                    .map(|s| s.power_plans.clone())
                    .unwrap_or_default();
                let current_label = plans
                    .iter()
                    .find(|p| p.guid == self.selected_power_plan_guid)
                    .or_else(|| {
                        snapshot
                            .as_ref()
                            .and_then(|s| s.active_power_plan.as_ref())
                    })
                    .map(|p| p.name.clone())
                    .unwrap_or_else(|| "Chưa tải danh sách".to_string());

                let mut chosen_guid: Option<String> = None;
                egui::ComboBox::from_id_salt("windows_power_plan_combo")
                    .selected_text(current_label)
                    .width(260.0)
                    .show_ui(ui, |ui| {
                        for plan in &plans {
                            let selected = plan.guid == self.selected_power_plan_guid;
                            if ui.selectable_label(selected, &plan.name).clicked() {
                                chosen_guid = Some(plan.guid.clone());
                            }
                        }
                    });
                if let Some(guid) = chosen_guid {
                    self.selected_power_plan_guid = guid.clone();
                    self.send_command(UiCommand::SetPowerPlan(guid));
                    self.last_status = Some("Đã gửi yêu cầu chuyển Windows Power Plan.".to_string());
                }
            });
        });
    }

    fn render_fan_curve_tab(&mut self, ui: &mut egui::Ui) {
        let safety_floor = self.draft_curve.safety_floor_pct.max(MIN_SAFETY_FLOOR_PCT);
        self.draft_curve.safety_floor_pct = safety_floor;
        enforce_curve_floor(&mut self.draft_curve.points, safety_floor);

        card_frame(ui, |ui| {
            ui.horizontal(|ui| {
                ui.strong("Interactive Fan Curve (Kéo thả điểm trên biểu đồ)");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Thêm điểm").clicked() && self.draft_curve.points.len() < 10 {
                        let new_point = suggest_next_point(&self.draft_curve.points, safety_floor);
                        self.draft_curve.points.push(new_point);
                        sort_curve_points(&mut self.draft_curve.points);
                    }
                });
            });
            ui.add_space(4.0);
            self.render_curve_canvas(ui, safety_floor);
        });

        ui.add_space(6.0);

        ui.columns(2, |cols| {
            card_frame(&mut cols[0], |ui| {
                ui.strong("Control Points");
                ui.separator();
                let mut remove_idx: Option<usize> = None;
                let count = self.draft_curve.points.len();
                for idx in 0..count {
                    ui.horizontal(|ui| {
                        ui.label(format!("#{}:", idx + 1));
                        let mut temp = self.draft_curve.points[idx].temp_c;
                        let mut duty = self.draft_curve.points[idx].duty_pct as f32;
                        if ui
                            .add(
                                egui::DragValue::new(&mut temp)
                                    .range(CURVE_TEMP_MIN..=CURVE_TEMP_MAX)
                                    .speed(0.5)
                                    .suffix(" °C"),
                            )
                            .changed()
                        {
                            self.draft_curve.points[idx].temp_c = temp.round();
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
                            self.draft_curve.points[idx].duty_pct =
                                (duty.round() as u8).clamp(safety_floor, 100);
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

            card_frame(&mut cols[1], |ui| {
                ui.strong("Safety & Hysteresis");
                ui.separator();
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
                self.last_status = Some("Đã lưu & áp dụng Fan Curve.".to_string());
            }

            if ui.button("Trả về BIOS Auto").clicked() {
                self.send_command(UiCommand::RestoreBiosAuto);
                self.last_status = Some("Đã gửi lệnh Trả về BIOS Auto.".to_string());
            }
        });
    }

    fn render_curve_canvas(&mut self, ui: &mut egui::Ui, safety_floor: u8) {
        let desired_size = Vec2::new(ui.available_width().max(320.0), 230.0);
        let (outer_rect, response) = ui.allocate_exact_size(desired_size, Sense::click_and_drag());
        let painter = ui.painter_at(outer_rect);

        painter.rect_filled(outer_rect, CornerRadius::same(4), Color32::from_rgb(13, 17, 24));
        painter.rect_stroke(
            outer_rect,
            CornerRadius::same(4),
            Stroke::new(1.0, Color32::from_rgb(45, 55, 72)),
            egui::StrokeKind::Inside,
        );

        let pad_left = 40.0;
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

        // Gridlines & axis labels
        let grid_stroke = Stroke::new(1.0, Color32::from_rgb(31, 39, 53));
        let label_color = Color32::from_rgb(148, 163, 184);
        let font = egui::FontId::proportional(11.0);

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
                label_color,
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
                label_color,
            );
        }

        // Safety floor band
        let floor_y = to_screen(CURVE_TEMP_MIN, safety_floor as f32).y;
        let floor_rect = Rect::from_min_max(
            Pos2::new(plot_rect.min.x, floor_y),
            Pos2::new(plot_rect.max.x, plot_rect.max.y),
        );
        painter.rect_filled(
            floor_rect,
            CornerRadius::ZERO,
            Color32::from_rgba_unmultiplied(245, 158, 11, 24),
        );
        painter.line_segment(
            [
                Pos2::new(plot_rect.min.x, floor_y),
                Pos2::new(plot_rect.max.x, floor_y),
            ],
            Stroke::new(1.0, Color32::from_rgb(245, 158, 11)),
        );

        // Pointer drag interaction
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

        // Draw curve polyline
        let screen_points: Vec<Pos2> = self
            .draft_curve
            .points
            .iter()
            .map(|p| to_screen(p.temp_c, p.duty_pct as f32))
            .collect();
        if screen_points.len() >= 2 {
            painter.add(egui::Shape::line(
                screen_points.clone(),
                Stroke::new(2.2, Color32::from_rgb(56, 189, 248)),
            ));
        }

        // Draw live CPU temp marker if available
        if let Some(cpu_temp) = self.latest_snapshot.as_ref().and_then(|s| s.cpu_temp_c) {
            let x = to_screen(cpu_temp, 0.0).x;
            painter.line_segment(
                [Pos2::new(x, plot_rect.min.y), Pos2::new(x, plot_rect.max.y)],
                Stroke::new(1.2, Color32::from_rgb(16, 185, 129)),
            );
        }

        // Draw draggable point handles
        for (idx, pt) in self.draft_curve.points.iter().enumerate() {
            let pos = screen_points[idx];
            let active = self.dragged_point_idx == Some(idx);
            let radius = if active { 7.5 } else { 6.0 };
            painter.circle_filled(pos, radius, Color32::from_rgb(56, 189, 248));
            painter.circle_stroke(pos, radius, Stroke::new(1.5, Color32::WHITE));
            painter.text(
                Pos2::new(pos.x, pos.y - 12.0),
                egui::Align2::CENTER_BOTTOM,
                format!("{:.0}°/{}%", pt.temp_c, pt.duty_pct),
                font.clone(),
                Color32::from_rgb(226, 232, 240),
            );
        }
    }

    fn render_settings_tab(&mut self, ui: &mut egui::Ui) {
        card_frame(ui, |ui| {
            ui.strong("Import cấu hình / Profile cũ");
            ui.separator();
            ui.small(
                "Hỗ trợ file INI MSI Afterburner hoặc JSON/XML profile MSI Center cũ (chỉ đọc).",
            );
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.import_path_input)
                        .desired_width(460.0)
                        .hint_text(r"C:\Program Files (x86)\MSI Afterburner\Profiles\Profile1.cfg"),
                );
                let can_import = !self.import_path_input.trim().is_empty();
                if ui
                    .add_enabled(can_import, egui::Button::new("Import Profile cũ"))
                    .clicked()
                {
                    let path = self.import_path_input.trim().to_string();
                    self.send_command(UiCommand::ImportConfigPath(path));
                    self.last_status = Some("Đã gửi yêu cầu import profile.".to_string());
                }
            });
            ui.horizontal_wrapped(|ui| {
                ui.small("Đường dẫn mẫu:");
                if ui.small_button("MSI Afterburner Profiles").clicked() {
                    self.import_path_input =
                        r"C:\Program Files (x86)\MSI Afterburner\Profiles".to_string();
                }
                if ui.small_button("MSI Center DCv2 config").clicked() {
                    self.import_path_input =
                        r"C:\ProgramData\MSI\MSI Center\DCv2\user.config".to_string();
                }
            });
        });

        ui.add_space(6.0);

        card_frame(ui, |ui| {
            ui.strong("Adaptive Polling Intervals");
            ui.separator();
            egui::Grid::new("polling_grid")
                .num_columns(2)
                .spacing([16.0, 8.0])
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

                    ui.label("Wake grace period (wake_grace_secs):");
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
                self.last_status = Some("Đã cập nhật cấu hình polling.".to_string());
            }
        });

        ui.add_space(6.0);

        card_frame(ui, |ui| {
            ui.strong("Diagnostics & Hardware Notes (Read-Only)");
            ui.separator();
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
                .unwrap_or("0 MSI Mystic Light USB HID devices (VID_1462 / VID_0DB0) found on this board.");

            readonly_field(ui, "log_path", log_path);
            readonly_field(ui, "config_path", config_path);
            readonly_field(ui, "usb_hid_notes", usb_notes);
        });
    }
}

impl eframe::App for MsiLiteWindowApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.drain_ipc_messages(&ctx);

        if ctx.input(|i| i.viewport().close_requested()) {
            self.notify_window_closing();
        }

        // Schedule next refresh ONLY while this window process is alive and open.
        ctx.request_repaint_after(Duration::from_millis(self.polling_ui_ms()));

        egui::CentralPanel::default().show(ui, |ui| {
            self.render_top_bar(ui);
            ui.separator();
            self.render_banners(ui);
            ui.add_space(6.0);

            egui::ScrollArea::vertical().show(ui, |ui| match self.tab {
                ActiveTab::Overview => self.render_overview_tab(ui),
                ActiveTab::FanCurve => self.render_fan_curve_tab(ui),
                ActiveTab::Settings => self.render_settings_tab(ui),
            });
        });
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.notify_window_closing();
    }
}

fn card_frame(ui: &mut egui::Ui, add_contents: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(Color32::from_rgb(24, 30, 41))
        .stroke(Stroke::new(1.0, Color32::from_rgb(42, 52, 68)))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::same(10))
        .show(ui, add_contents);
}

fn badge(ui: &mut egui::Ui, text: &str, color: Color32) {
    egui::Frame::new()
        .fill(Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 34))
        .stroke(Stroke::new(1.0, color))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(8, 3))
        .show(ui, |ui| {
            ui.colored_label(color, egui::RichText::new(text).small().strong());
        });
}

fn safety_color(state: SafetyState) -> Color32 {
    match state {
        SafetyState::Normal => Color32::from_rgb(16, 185, 129),
        SafetyState::ReadOnly => Color32::from_rgb(245, 158, 11),
        SafetyState::ThermalOverride => Color32::from_rgb(239, 68, 68),
        SafetyState::StaleFallback => Color32::from_rgb(249, 115, 22),
        SafetyState::WakeGrace => Color32::from_rgb(56, 189, 248),
    }
}

fn metric_row(ui: &mut egui::Ui, label: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.colored_label(Color32::from_rgb(148, 163, 184), format!("{label}:"));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.strong(value);
        });
    });
}

fn readonly_field(ui: &mut egui::Ui, label: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.colored_label(Color32::from_rgb(148, 163, 184), format!("{label}:"));
        let mut owned = value.to_string();
        ui.add(
            egui::TextEdit::singleline(&mut owned)
                .interactive(false)
                .desired_width(ui.available_width()),
        );
    });
}

fn fmt_temp(temp: Option<f32>) -> String {
    match temp {
        Some(t) if t.is_finite() => format!("{t:.1} °C"),
        _ => "N/A".to_string(),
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
