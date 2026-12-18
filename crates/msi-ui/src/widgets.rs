use crate::theme::{CARD_RADIUS, PILL_RADIUS, ThemePalette};
use eframe::egui::{self, Color32, CornerRadius, FontId, Pos2, Rect, Sense, Stroke, Vec2};
use msi_contracts::FanProfile;

pub const SPARKLINE_CAPACITY: usize = 90;

/// Single point in the fixed-capacity live telemetry ring buffer.
#[derive(Debug, Clone, Copy, Default)]
pub struct SparklineSample {
    pub cpu_temp_c: Option<f32>,
    pub gpu_temp_c: Option<f32>,
    pub gpu_power_w: Option<f32>,
    pub gpu_clock_mhz: Option<f32>,
}

/// Fixed-capacity 90-sample ring buffer with zero per-frame heap allocation.
#[derive(Debug, Clone)]
pub struct SparklineRingBuffer {
    buf: [SparklineSample; SPARKLINE_CAPACITY],
    head: usize,
    len: usize,
}

impl Default for SparklineRingBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl SparklineRingBuffer {
    pub const fn new() -> Self {
        Self {
            buf: [SparklineSample {
                cpu_temp_c: None,
                gpu_temp_c: None,
                gpu_power_w: None,
                gpu_clock_mhz: None,
            }; SPARKLINE_CAPACITY],
            head: 0,
            len: 0,
        }
    }

    pub fn push(&mut self, sample: SparklineSample) {
        self.buf[self.head] = sample;
        self.head = (self.head + 1) % SPARKLINE_CAPACITY;
        if self.len < SPARKLINE_CAPACITY {
            self.len += 1;
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn get(&self, chronological_idx: usize) -> Option<SparklineSample> {
        if chronological_idx >= self.len {
            return None;
        }
        let start = if self.len == SPARKLINE_CAPACITY {
            self.head
        } else {
            0
        };
        let slot = (start + chronological_idx) % SPARKLINE_CAPACITY;
        Some(self.buf[slot])
    }
}

/// Exponential smoothing helper that snaps immediately when `reduced_motion` is active.
pub fn smooth_exp(current: f32, target: f32, speed: f32, dt: f32, reduced_motion: bool) -> f32 {
    if reduced_motion || dt <= 0.0 {
        return target;
    }
    let alpha = 1.0 - (-speed * dt).exp();
    let next = current + (target - current) * alpha;
    if (target - next).abs() < 0.001 {
        target
    } else {
        next
    }
}

/// Industrial card container with 3-tier surface hierarchy and subtle 1px border.
pub fn card_frame(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    add_contents: impl FnOnce(&mut egui::Ui),
) -> egui::InnerResponse<()> {
    egui::Frame::new()
        .fill(palette.bg_surface)
        .stroke(Stroke::new(1.0, palette.border_subtle))
        .corner_radius(CornerRadius::same(CARD_RADIUS))
        .inner_margin(egui::Margin::same(12))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            add_contents(ui);
        })
}

/// Compact pill badge with optional leading animated pulse dot.
pub fn status_pill(
    ui: &mut egui::Ui,
    color: Color32,
    text: &str,
    pulse_phase: Option<f32>,
) {
    let fill = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 28);
    let border = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 150);
    egui::Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(CornerRadius::same(PILL_RADIUS))
        .inner_margin(egui::Margin::symmetric(9, 4))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                if let Some(phase) = pulse_phase {
                    let (dot_rect, _) =
                        ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                    let c = dot_rect.center();
                    let halo_alpha = ((0.5 + 0.5 * phase.sin()) * 90.0) as u8;
                    ui.painter().circle_filled(
                        c,
                        4.2,
                        Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), halo_alpha),
                    );
                    ui.painter().circle_filled(c, 2.5, color);
                }
                ui.label(
                    egui::RichText::new(text)
                        .size(11.5)
                        .strong()
                        .color(color),
                );
            });
        });
}

/// Draws a smooth radial 240-degree arc gauge with tabular monospace center readout.
pub fn draw_radial_gauge(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    diameter: f32,
    fraction: f32,
    color: Color32,
    center_value: &str,
    center_unit: &str,
) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(diameter), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }

    let painter = ui.painter_at(rect);
    let c = rect.center();
    let thickness = (diameter * 0.11).clamp(5.0, 8.0);
    let radius = diameter * 0.5 - thickness * 0.8;
    let start_angle = std::f32::consts::PI * 0.75; // 135 deg (bottom-left)
    let sweep = std::f32::consts::PI * 1.5; // 270 deg clockwise

    draw_arc(&painter, c, radius, start_angle, sweep, thickness, palette.bg_elevated);

    let clamped = fraction.clamp(0.0, 1.0);
    if clamped > 0.01 {
        draw_arc(&painter, c, radius, start_angle, sweep * clamped, thickness, color);
    }

    painter.text(
        Pos2::new(c.x, c.y - diameter * 0.05),
        egui::Align2::CENTER_CENTER,
        center_value,
        FontId::monospace((diameter * 0.22).clamp(13.0, 18.0)),
        palette.text_primary,
    );
    painter.text(
        Pos2::new(c.x, c.y + diameter * 0.19),
        egui::Align2::CENTER_CENTER,
        center_unit,
        FontId::proportional((diameter * 0.13).clamp(9.5, 11.5)),
        palette.text_muted,
    );
}

fn draw_arc(
    painter: &egui::Painter,
    center: Pos2,
    radius: f32,
    start_angle: f32,
    sweep_angle: f32,
    thickness: f32,
    color: Color32,
) {
    const SEGMENTS: usize = 32;
    let steps = ((sweep_angle.abs() / (std::f32::consts::PI * 1.5)) * SEGMENTS as f32)
        .ceil()
        .clamp(4.0, SEGMENTS as f32) as usize;
    let mut pts = [Pos2::ZERO; SEGMENTS + 1];
    for (i, slot) in pts.iter_mut().enumerate().take(steps + 1) {
        let a = start_angle + sweep_angle * (i as f32 / steps as f32);
        *slot = Pos2::new(center.x + radius * a.cos(), center.y + radius * a.sin());
    }
    let stroke = Stroke::new(thickness, color);
    for pair in pts[..=steps].windows(2) {
        painter.line_segment([pair[0], pair[1]], stroke);
    }
    painter.circle_filled(pts[0], thickness * 0.5, color);
    painter.circle_filled(pts[steps], thickness * 0.5, color);
}

/// Smooth horizontal progress bar with animated fill.
pub fn draw_smooth_progress_bar(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    fraction: f32,
    color: Color32,
    height: f32,
) {
    let desired = Vec2::new(ui.available_width().max(40.0), height);
    let (rect, _) = ui.allocate_exact_size(desired, Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let painter = ui.painter_at(rect);
    let r = CornerRadius::same((height * 0.5).round() as u8);
    painter.rect_filled(rect, r, palette.bg_elevated);
    let clamped = fraction.clamp(0.0, 1.0);
    if clamped > 0.005 {
        let fill_w = (rect.width() * clamped).max(height);
        let fill_rect = Rect::from_min_size(rect.min, Vec2::new(fill_w.min(rect.width()), height));
        painter.rect_filled(fill_rect, r, color);
    }
}

/// Dual-series sparkline chart with translucent gradient area fill and crosshair tooltip.
pub struct SparklineSeries<'a> {
    pub label: &'a str,
    pub unit: &'a str,
    pub color: Color32,
    pub min_y: f32,
    pub max_y: f32,
    pub value_fn: fn(SparklineSample) -> Option<f32>,
}

pub fn draw_dual_sparkline(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    ring: &SparklineRingBuffer,
    height: f32,
    series_a: SparklineSeries<'_>,
    series_b: Option<SparklineSeries<'_>>,
) {
    let desired = Vec2::new(ui.available_width().max(180.0), height);
    let (outer, response) = ui.allocate_exact_size(desired, Sense::hover());
    if !ui.is_rect_visible(outer) {
        return;
    }
    let painter = ui.painter_at(outer);

    painter.rect_filled(outer, CornerRadius::same(PILL_RADIUS), palette.bg_base);
    painter.rect_stroke(
        outer,
        CornerRadius::same(PILL_RADIUS),
        Stroke::new(1.0, palette.border_subtle),
        egui::StrokeKind::Inside,
    );

    let plot = outer.shrink2(Vec2::new(10.0, 10.0));
    // Subtle horizontal gridlines
    for frac in [0.25_f32, 0.5, 0.75] {
        let y = plot.min.y + plot.height() * frac;
        painter.line_segment(
            [Pos2::new(plot.min.x, y), Pos2::new(plot.max.x, y)],
            Stroke::new(1.0, palette.grid_line),
        );
    }

    let len = ring.len();
    if len < 2 {
        painter.text(
            plot.center(),
            egui::Align2::CENTER_CENTER,
            "Đang thu thập dữ liệu biểu đồ...",
            FontId::proportional(12.0),
            palette.text_muted,
        );
        return;
    }

    let to_pos_for = |idx: usize, val: f32, min_y: f32, max_y: f32| -> Pos2 {
        let span_y = (max_y - min_y).max(1.0);
        let tx = idx as f32 / (len - 1).max(1) as f32;
        let ty = ((val - min_y) / span_y).clamp(0.0, 1.0);
        Pos2::new(
            plot.min.x + tx * plot.width(),
            plot.max.y - ty * plot.height(),
        )
    };

    // Draw series B first (behind series A)
    if let Some(sb) = &series_b {
        draw_single_series(
            &painter,
            ring,
            len,
            plot.max.y,
            &|i, v| to_pos_for(i, v, sb.min_y, sb.max_y),
            sb.value_fn,
            sb.color,
            26,
        );
    }
    draw_single_series(
        &painter,
        ring,
        len,
        plot.max.y,
        &|i, v| to_pos_for(i, v, series_a.min_y, series_a.max_y),
        series_a.value_fn,
        series_a.color,
        46,
    );

    // Interactive crosshair hover tooltip
    if let Some(hover_pos) = response.hover_pos() {
        if plot.contains(hover_pos) {
            let rel_x = ((hover_pos.x - plot.min.x) / plot.width()).clamp(0.0, 1.0);
            let idx = (rel_x * (len - 1) as f32).round() as usize;
            if let Some(sample) = ring.get(idx) {
                let x = plot.min.x + (idx as f32 / (len - 1).max(1) as f32) * plot.width();
                painter.line_segment(
                    [Pos2::new(x, plot.min.y), Pos2::new(x, plot.max.y)],
                    Stroke::new(1.0, palette.border_strong),
                );
                if let Some(va) = (series_a.value_fn)(sample) {
                    painter.circle_filled(
                        to_pos_for(idx, va, series_a.min_y, series_a.max_y),
                        3.8,
                        series_a.color,
                    );
                }
                if let Some(sb) = &series_b {
                    if let Some(vb) = (sb.value_fn)(sample) {
                        painter.circle_filled(
                            to_pos_for(idx, vb, sb.min_y, sb.max_y),
                            3.5,
                            sb.color,
                        );
                    }
                }

                let mut text = match (series_a.value_fn)(sample) {
                    Some(v) => format!("{}: {:.1}{}", series_a.label, v, series_a.unit),
                    None => format!("{}: N/A", series_a.label),
                };
                if let Some(sb) = &series_b {
                    let b_str = match (sb.value_fn)(sample) {
                        Some(v) => format!("{:.1}{}", v, sb.unit),
                        None => "N/A".to_string(),
                    };
                    text.push_str(&format!("\n{}: {}", sb.label, b_str));
                }

                let tip_pos = Pos2::new(
                    (x + 10.0).min(plot.max.x - 135.0),
                    plot.min.y + 4.0,
                );
                let galley = painter.layout_no_wrap(
                    text,
                    FontId::monospace(11.0),
                    palette.text_primary,
                );
                let tip_rect = Rect::from_min_size(
                    tip_pos,
                    galley.size() + Vec2::new(12.0, 8.0),
                );
                painter.rect_filled(tip_rect, CornerRadius::same(6), palette.bg_elevated);
                painter.rect_stroke(
                    tip_rect,
                    CornerRadius::same(6),
                    Stroke::new(1.0, palette.border_strong),
                    egui::StrokeKind::Inside,
                );
                painter.galley(tip_rect.min + Vec2::new(6.0, 4.0), galley, palette.text_primary);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_single_series(
    painter: &egui::Painter,
    ring: &SparklineRingBuffer,
    len: usize,
    baseline_y: f32,
    to_pos: &dyn Fn(usize, f32) -> Pos2,
    value_fn: fn(SparklineSample) -> Option<f32>,
    color: Color32,
    top_alpha: u8,
) {
    let mut pts = [Pos2::ZERO; SPARKLINE_CAPACITY];
    let mut count = 0usize;

    for i in 0..len {
        if let Some(val) = ring.get(i).and_then(value_fn) {
            if val.is_finite() {
                pts[count] = to_pos(i, val);
                count += 1;
            }
        }
    }
    if count < 2 {
        return;
    }

    // Translucent vertical gradient area fill via Mesh
    let mut mesh = egui::Mesh::default();
    let top_color = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), top_alpha);
    let bottom_color = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 2);

    for p in &pts[..count] {
        mesh.colored_vertex(*p, top_color);
        mesh.colored_vertex(Pos2::new(p.x, baseline_y), bottom_color);
    }
    for i in 0..(count - 1) {
        let base = (i * 2) as u32;
        mesh.add_triangle(base, base + 1, base + 2);
        mesh.add_triangle(base + 1, base + 3, base + 2);
    }
    painter.add(egui::Shape::mesh(mesh));

    let stroke = Stroke::new(1.8, color);
    for pair in pts[..count].windows(2) {
        painter.line_segment([pair[0], pair[1]], stroke);
    }
}

/// Quick profile segmented control with smooth sliding background pill.
pub fn segmented_profile_bar(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    active_profile: FanProfile,
    anim_pill: &mut Option<(f32, f32)>,
    dt: f32,
    reduced_motion: bool,
) -> Option<FanProfile> {
    const ITEMS: [(FanProfile, &str); 5] = [
        (FanProfile::Silent, "Silent"),
        (FanProfile::Balanced, "Balanced"),
        (FanProfile::Gaming, "Gaming"),
        (FanProfile::BiosAuto, "BIOS Auto"),
        (FanProfile::Custom, "Custom"),
    ];

    let total_w = ui.available_width().max(300.0);
    let height = 34.0;
    let (container_rect, _) = ui.allocate_exact_size(Vec2::new(total_w, height), Sense::hover());

    let painter = ui.painter_at(container_rect);
    painter.rect_filled(container_rect, CornerRadius::same(PILL_RADIUS), palette.bg_base);
    painter.rect_stroke(
        container_rect,
        CornerRadius::same(PILL_RADIUS),
        Stroke::new(1.0, palette.border_subtle),
        egui::StrokeKind::Inside,
    );

    let pad = 3.0;
    let seg_w = (container_rect.width() - pad * 2.0) / ITEMS.len() as f32;
    let active_idx = ITEMS
        .iter()
        .position(|(p, _)| *p == active_profile)
        .unwrap_or(1);

    let target_x = container_rect.min.x + pad + seg_w * active_idx as f32;
    let (cur_x, cur_w) = match *anim_pill {
        Some((x, w)) => (
            smooth_exp(x, target_x, 16.0, dt, reduced_motion),
            smooth_exp(w, seg_w, 16.0, dt, reduced_motion),
        ),
        None => (target_x, seg_w),
    };
    *anim_pill = Some((cur_x, cur_w));

    let pill_rect = Rect::from_min_size(
        Pos2::new(cur_x, container_rect.min.y + pad),
        Vec2::new(cur_w, height - pad * 2.0),
    );
    painter.rect_filled(pill_rect, CornerRadius::same(6), palette.accent_soft);
    painter.rect_stroke(
        pill_rect,
        CornerRadius::same(6),
        Stroke::new(1.0, palette.accent),
        egui::StrokeKind::Inside,
    );

    let mut clicked = None;
    for (idx, (profile, label)) in ITEMS.iter().enumerate() {
        let seg_rect = Rect::from_min_size(
            Pos2::new(container_rect.min.x + pad + seg_w * idx as f32, container_rect.min.y + pad),
            Vec2::new(seg_w, height - pad * 2.0),
        );
        let resp = ui.interact(
            seg_rect,
            ui.make_persistent_id(format!("seg_profile_{idx}")),
            Sense::click(),
        );
        let is_active = *profile == active_profile;
        let text_color = if is_active {
            palette.text_primary
        } else if resp.hovered() {
            palette.text_secondary
        } else {
            palette.text_muted
        };
        painter.text(
            seg_rect.center(),
            egui::Align2::CENTER_CENTER,
            *label,
            FontId::proportional(12.5),
            text_color,
        );
        if resp.clicked() {
            clicked = Some(*profile);
        }
    }

    clicked
}

/// Bottom-right capsule toast state with smooth slide/fade animation.
#[derive(Debug, Clone, Default)]
pub struct ToastState {
    pub message: Option<String>,
    pub is_error: bool,
    pub ttl_secs: f32,
    pub anim: f32,
}

impl ToastState {
    pub fn show(&mut self, message: impl Into<String>, is_error: bool) {
        self.message = Some(message.into());
        self.is_error = is_error;
        self.ttl_secs = 3.5;
    }

    pub fn is_active(&self) -> bool {
        self.message.is_some() || self.anim > 0.01
    }
}

pub fn draw_toast(
    ctx: &egui::Context,
    palette: &ThemePalette,
    toast: &mut ToastState,
    dt: f32,
    reduced_motion: bool,
) {
    if toast.message.is_some() {
        toast.ttl_secs -= dt;
        if toast.ttl_secs <= 0.0 {
            toast.message = None;
        }
    }
    let target = if toast.message.is_some() { 1.0 } else { 0.0 };
    toast.anim = smooth_exp(toast.anim, target, 14.0, dt, reduced_motion);

    let Some(msg) = toast.message.as_deref() else {
        return;
    };
    if toast.anim <= 0.02 {
        return;
    }

    let slide = (1.0 - toast.anim) * 16.0;
    let accent = if toast.is_error {
        palette.hot
    } else {
        palette.safe
    };
    let bg = if toast.is_error {
        palette.error_bg
    } else {
        palette.success_bg
    };

    egui::Area::new(egui::Id::unique("msi_lite_toast"))
        .anchor(egui::Align2::RIGHT_BOTTOM, Vec2::new(-16.0, -14.0 + slide))
        .interactable(false)
        .show(ctx, |ui| {
            egui::Frame::new()
                .fill(bg)
                .stroke(Stroke::new(1.0, accent))
                .corner_radius(CornerRadius::same(18))
                .inner_margin(egui::Margin::symmetric(14, 8))
                .show(ui, |ui| {
                    ui.label(
                        egui::RichText::new(msg)
                            .size(12.5)
                            .strong()
                            .color(palette.text_primary),
                    );
                });
        });
}
