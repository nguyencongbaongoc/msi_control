use crate::theme::{CARD_RADIUS, PILL_RADIUS, ThemePalette, thermal_gradient_color};
use eframe::egui::{self, Color32, CornerRadius, FontId, Pos2, Rect, Sense, Stroke, Vec2};
use msi_contracts::FanProfile;

pub const SPARKLINE_CAPACITY: usize = 90;

/// Single point in the fixed-capacity live telemetry ring buffer.
#[derive(Debug, Clone, Copy, Default)]
pub struct SparklineSample {
    pub cpu_temp_c: Option<f32>,
    pub gpu_temp_c: Option<f32>,
    pub cpu_load_pct: Option<f32>,
    pub fan_duty_pct: Option<f32>,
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
                cpu_load_pct: None,
                fan_duty_pct: None,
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

    /// Computes `(min, avg, max)` across all valid finite samples of a series.
    pub fn series_stats(&self, value_fn: fn(SparklineSample) -> Option<f32>) -> Option<(f32, f32, f32)> {
        let mut min_v = f32::INFINITY;
        let mut max_v = f32::NEG_INFINITY;
        let mut sum = 0.0_f32;
        let mut count = 0usize;
        for i in 0..self.len {
            if let Some(v) = self.get(i).and_then(value_fn).filter(|v| v.is_finite()) {
                min_v = min_v.min(v);
                max_v = max_v.max(v);
                sum += v;
                count += 1;
            }
        }
        if count == 0 {
            None
        } else {
            Some((min_v, sum / count as f32, max_v))
        }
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

/// Elevated Bento card container with 3-tier surface, 1px border, and subtle 1px top highlight.
pub fn card_frame(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    add_contents: impl FnOnce(&mut egui::Ui),
) -> egui::InnerResponse<()> {
    card_frame_margin(ui, palette, 11, add_contents)
}

/// Compact Bento card container for tight grids.
pub fn card_frame_tight(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    add_contents: impl FnOnce(&mut egui::Ui),
) -> egui::InnerResponse<()> {
    card_frame_margin(ui, palette, 9, add_contents)
}

fn card_frame_margin(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    margin: i8,
    add_contents: impl FnOnce(&mut egui::Ui),
) -> egui::InnerResponse<()> {
    let resp = egui::Frame::new()
        .fill(palette.bg_surface)
        .stroke(Stroke::new(1.0, palette.border_subtle))
        .corner_radius(CornerRadius::same(CARD_RADIUS))
        .inner_margin(egui::Margin::same(margin))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            add_contents(ui);
        });
    let r = resp.response.rect;
    if ui.is_rect_visible(r) && r.width() > 28.0 {
        ui.painter().line_segment(
            [
                Pos2::new(r.min.x + 12.0, r.min.y + 1.0),
                Pos2::new(r.max.x - 12.0, r.min.y + 1.0),
            ],
            Stroke::new(1.0, palette.card_top_highlight),
        );
    }
    resp
}

/// Compact pill badge with optional leading animated pulse dot.
pub fn status_pill(
    ui: &mut egui::Ui,
    color: Color32,
    text: &str,
    pulse_phase: Option<f32>,
) {
    let fill = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 26);
    let border = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 145);
    egui::Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(CornerRadius::same(PILL_RADIUS))
        .inner_margin(egui::Margin::symmetric(8, 3))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                if let Some(phase) = pulse_phase {
                    let (dot_rect, _) =
                        ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                    let c = dot_rect.center();
                    let halo_alpha = ((0.5 + 0.5 * phase.sin()) * 95.0) as u8;
                    ui.painter().circle_filled(
                        c,
                        4.2,
                        Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), halo_alpha),
                    );
                    ui.painter().circle_filled(c, 2.5, color);
                }
                ui.label(
                    egui::RichText::new(text)
                        .size(11.0)
                        .strong()
                        .color(color),
                );
            });
        });
}

/// Visual color mode for [`draw_radial_gauge`].
#[derive(Debug, Clone, Copy)]
pub enum GaugeStyle {
    ThermalGradient,
    Solid(Color32),
}

/// Draws an upgraded 270-degree radial arc gauge with tick marks, optional thermal gradient,
/// leading glow tip, and crisp tabular monospace readout.
#[allow(clippy::too_many_arguments)]
pub fn draw_radial_gauge(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    diameter: f32,
    fraction: f32,
    style: GaugeStyle,
    center_value: &str,
    center_unit: &str,
) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(diameter), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }

    let painter = ui.painter_at(rect);
    let c = rect.center();
    let thickness = (diameter * 0.105).clamp(4.5, 7.2);
    let radius = diameter * 0.5 - thickness * 0.85 - 2.0;
    let start_angle = std::f32::consts::PI * 0.75; // 135 deg (bottom-left)
    let sweep = std::f32::consts::PI * 1.5; // 270 deg clockwise

    // Background track
    draw_solid_arc(&painter, c, radius, start_angle, sweep, thickness, palette.bg_elevated);

    // 13 fine radial tick marks (major ticks every 3 steps)
    let tick_inner = radius - thickness * 0.78;
    let tick_outer_minor = radius - thickness * 0.45;
    let tick_outer_major = radius - thickness * 0.25;
    for i in 0..=12 {
        let a = start_angle + sweep * (i as f32 / 12.0);
        let is_major = i % 3 == 0;
        let r1 = tick_inner;
        let r2 = if is_major { tick_outer_major } else { tick_outer_minor };
        let col = if is_major {
            palette.border_strong
        } else {
            palette.border_subtle
        };
        painter.line_segment(
            [
                Pos2::new(c.x + r1 * a.cos(), c.y + r1 * a.sin()),
                Pos2::new(c.x + r2 * a.cos(), c.y + r2 * a.sin()),
            ],
            Stroke::new(if is_major { 1.2 } else { 0.9 }, col),
        );
    }

    // Active filled arc
    let clamped = fraction.clamp(0.0, 1.0);
    if clamped > 0.015 {
        let tip_color = match style {
            GaugeStyle::ThermalGradient => {
                draw_thermal_gradient_arc(&painter, palette, c, radius, start_angle, sweep * clamped, thickness);
                thermal_gradient_color(palette, clamped)
            }
            GaugeStyle::Solid(col) => {
                draw_solid_arc(&painter, c, radius, start_angle, sweep * clamped, thickness, col);
                col
            }
        };

        // Subtle glowing tip dot at arc end
        let tip_a = start_angle + sweep * clamped;
        let tip_pos = Pos2::new(c.x + radius * tip_a.cos(), c.y + radius * tip_a.sin());
        painter.circle_filled(
            tip_pos,
            thickness * 0.95,
            Color32::from_rgba_unmultiplied(tip_color.r(), tip_color.g(), tip_color.b(), 64),
        );
        painter.circle_filled(tip_pos, thickness * 0.52, Color32::WHITE);
        painter.circle_filled(tip_pos, thickness * 0.36, tip_color);
    }

    let val_color = match style {
        GaugeStyle::ThermalGradient if clamped > 0.01 => thermal_gradient_color(palette, clamped),
        GaugeStyle::Solid(c) => {
            if center_value == "--" {
                palette.text_muted
            } else {
                let _ = c;
                palette.text_primary
            }
        }
        _ => palette.text_primary,
    };

    let _ = val_color;
    let center_text_col = if center_value == "--" {
        palette.text_muted
    } else {
        palette.text_primary
    };
    painter.text(
        Pos2::new(c.x, c.y - diameter * 0.08),
        egui::Align2::CENTER_CENTER,
        center_value,
        FontId::monospace((diameter * 0.24).clamp(13.0, 17.0)),
        center_text_col,
    );
    painter.text(
        Pos2::new(c.x, c.y + diameter * 0.22),
        egui::Align2::CENTER_CENTER,
        center_unit,
        FontId::proportional((diameter * 0.13).clamp(8.5, 10.5)),
        palette.text_muted,
    );
}

fn draw_solid_arc(
    painter: &egui::Painter,
    center: Pos2,
    radius: f32,
    start_angle: f32,
    sweep_angle: f32,
    thickness: f32,
    color: Color32,
) {
    const SEGMENTS: usize = 36;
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

fn draw_thermal_gradient_arc(
    painter: &egui::Painter,
    palette: &ThemePalette,
    center: Pos2,
    radius: f32,
    start_angle: f32,
    sweep_angle: f32,
    thickness: f32,
) {
    const SEGMENTS: usize = 36;
    let full_sweep = std::f32::consts::PI * 1.5;
    let steps = ((sweep_angle.abs() / full_sweep) * SEGMENTS as f32)
        .ceil()
        .clamp(4.0, SEGMENTS as f32) as usize;
    let mut pts = [Pos2::ZERO; SEGMENTS + 1];
    let mut cols = [Color32::TRANSPARENT; SEGMENTS + 1];
    for i in 0..=steps {
        let frac = i as f32 / steps as f32;
        let a = start_angle + sweep_angle * frac;
        let global_t = ((sweep_angle * frac) / full_sweep).clamp(0.0, 1.0);
        pts[i] = Pos2::new(center.x + radius * a.cos(), center.y + radius * a.sin());
        cols[i] = thermal_gradient_color(palette, global_t);
    }
    painter.circle_filled(pts[0], thickness * 0.5, cols[0]);
    for i in 0..steps {
        painter.line_segment([pts[i], pts[i + 1]], Stroke::new(thickness, cols[i + 1]));
    }
    painter.circle_filled(pts[steps], thickness * 0.5, cols[steps]);
}

/// Smooth horizontal progress bar with animated fill.
pub fn draw_smooth_progress_bar(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    fraction: f32,
    color: Color32,
    height: f32,
) {
    let desired = Vec2::new(ui.available_width().max(36.0), height);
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

/// Descriptor for a single live chart series.
#[derive(Clone, Copy)]
pub struct SparklineSeries<'a> {
    pub label: &'a str,
    pub unit: &'a str,
    pub color: Color32,
    pub min_y: f32,
    pub max_y: f32,
    pub value_fn: fn(SparklineSample) -> Option<f32>,
}

/// Multi-series Bento chart with left/right Y axes, X time axis, smoothed curves,
/// multi-layer gradient area fill, live pulse dot, and smooth crosshair tooltip.
///
/// Returns `true` when hovered so adaptive frame pacing can boost responsiveness.
#[allow(clippy::too_many_arguments)]
pub fn draw_multi_metric_chart(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    ring: &SparklineRingBuffer,
    height: f32,
    series: &[SparklineSeries<'_>],
    show_right_pct_axis: bool,
    pulse_phase: f32,
    reduced_motion: bool,
) -> bool {
    let desired = Vec2::new(ui.available_width().max(220.0), height);
    let (outer, response) = ui.allocate_exact_size(desired, Sense::hover());
    if !ui.is_rect_visible(outer) {
        return false;
    }
    let painter = ui.painter_at(outer);

    painter.rect_filled(outer, CornerRadius::same(PILL_RADIUS), palette.bg_base);
    painter.rect_stroke(
        outer,
        CornerRadius::same(PILL_RADIUS),
        Stroke::new(1.0, palette.border_subtle),
        egui::StrokeKind::Inside,
    );

    let pad_left = 34.0;
    let pad_right = if show_right_pct_axis { 32.0 } else { 10.0 };
    let pad_top = 10.0;
    let pad_bottom = 20.0;
    let plot = Rect::from_min_max(
        Pos2::new(outer.min.x + pad_left, outer.min.y + pad_top),
        Pos2::new(outer.max.x - pad_right, outer.max.y - pad_bottom),
    );
    if plot.width() < 20.0 || plot.height() < 20.0 {
        return false;
    }

    let axis_font = FontId::monospace(9.5);
    let grid_stroke = Stroke::new(1.0, palette.grid_line);

    // Left Y-axis temperature ticks (30° / 50° / 70° / 90°C mapped into 25..95°C)
    for temp in [30.0_f32, 50.0, 70.0, 90.0] {
        let ty = ((temp - 25.0) / 70.0).clamp(0.0, 1.0);
        let y = plot.max.y - ty * plot.height();
        painter.line_segment([Pos2::new(plot.min.x, y), Pos2::new(plot.max.x, y)], grid_stroke);
        painter.text(
            Pos2::new(plot.min.x - 4.0, y),
            egui::Align2::RIGHT_CENTER,
            format!("{temp:.0}°"),
            axis_font.clone(),
            palette.text_muted,
        );
    }

    // Optional right Y-axis percentage ticks (0% / 50% / 100%)
    if show_right_pct_axis {
        for pct in [0.0_f32, 50.0, 100.0] {
            let ty = pct / 100.0;
            let y = plot.max.y - ty * plot.height();
            painter.text(
                Pos2::new(plot.max.x + 4.0, y),
                egui::Align2::LEFT_CENTER,
                format!("{pct:.0}%"),
                axis_font.clone(),
                palette.text_muted,
            );
        }
    }

    // Vertical gridlines & X-axis time labels
    for (frac, label) in [(0.0_f32, "-90s"), (0.333, "-60s"), (0.666, "-30s"), (1.0, "Bây giờ")]
    {
        let x = plot.min.x + plot.width() * frac;
        if frac > 0.01 && frac < 0.99 {
            painter.line_segment(
                [Pos2::new(x, plot.min.y), Pos2::new(x, plot.max.y)],
                grid_stroke,
            );
        }
        let align = if frac < 0.05 {
            egui::Align2::LEFT_BOTTOM
        } else if frac > 0.95 {
            egui::Align2::RIGHT_BOTTOM
        } else {
            egui::Align2::CENTER_BOTTOM
        };
        painter.text(
            Pos2::new(x, outer.max.y - 4.0),
            align,
            label,
            axis_font.clone(),
            palette.text_muted,
        );
    }

    let len = ring.len();
    if len < 2 || series.is_empty() {
        painter.text(
            plot.center(),
            egui::Align2::CENTER_CENTER,
            "Đang thu thập dữ liệu biểu đồ...",
            FontId::proportional(12.0),
            palette.text_muted,
        );
        return response.hovered();
    }

    let to_pos_for = |idx: usize, val: f32, min_y: f32, max_y: f32| -> Pos2 {
        let span_y = (max_y - min_y).max(1.0);
        let tx = idx as f32 / (len - 1).max(1) as f32;
        let ty = ((val - min_y) / span_y).clamp(0.0, 1.0);
        Pos2::new(plot.min.x + tx * plot.width(), plot.max.y - ty * plot.height())
    };

    // Draw back-to-front so primary temperature curves sit cleanly on top
    for (s_idx, s) in series.iter().enumerate().rev() {
        let alpha = if s_idx == 0 { 46 } else if s_idx == 1 { 30 } else { 18 };
        let last_pt = draw_smoothed_series(
            &painter,
            ring,
            len,
            plot.max.y,
            &|i, v| to_pos_for(i, v, s.min_y, s.max_y),
            s.value_fn,
            s.color,
            alpha,
        );
        if let Some(tip) = last_pt {
            if !reduced_motion {
                let halo_r = 5.0 + 2.0 * (0.5 + 0.5 * pulse_phase.sin());
                let halo_a = (45.0 + 45.0 * (0.5 + 0.5 * pulse_phase.sin())) as u8;
                painter.circle_filled(
                    tip,
                    halo_r,
                    Color32::from_rgba_unmultiplied(s.color.r(), s.color.g(), s.color.b(), halo_a),
                );
            }
            painter.circle_filled(tip, 3.0, s.color);
            painter.circle_stroke(tip, 3.0, Stroke::new(1.0, palette.bg_base));
        }
    }

    // Crosshair hover tooltip
    let hovered = if let Some(hover_pos) = response.hover_pos() {
        if plot.contains(hover_pos) {
            let rel_x = ((hover_pos.x - plot.min.x) / plot.width()).clamp(0.0, 1.0);
            let idx = (rel_x * (len - 1) as f32).round() as usize;
            if let Some(sample) = ring.get(idx) {
                let x = plot.min.x + (idx as f32 / (len - 1).max(1) as f32) * plot.width();
                painter.line_segment(
                    [Pos2::new(x, plot.min.y), Pos2::new(x, plot.max.y)],
                    Stroke::new(1.0, palette.border_strong),
                );
                let mut lines = Vec::with_capacity(series.len() + 1);
                let secs_ago = len.saturating_sub(1).saturating_sub(idx);
                if secs_ago == 0 {
                    lines.push("Mốc: Bây giờ".to_string());
                } else {
                    lines.push(format!("Mốc: -{secs_ago}s"));
                }
                for s in series {
                    if let Some(v) = (s.value_fn)(sample).filter(|v| v.is_finite()) {
                        painter.circle_filled(to_pos_for(idx, v, s.min_y, s.max_y), 3.6, s.color);
                        lines.push(format!("{}: {:.1}{}", s.label, v, s.unit));
                    } else {
                        lines.push(format!("{}: --", s.label));
                    }
                }
                let tip_text = lines.join("\n");
                let galley = painter.layout_no_wrap(
                    tip_text,
                    FontId::monospace(10.5),
                    palette.text_primary,
                );
                let tip_size = galley.size() + Vec2::new(14.0, 10.0);
                let tip_x = if x + 12.0 + tip_size.x <= plot.max.x {
                    x + 12.0
                } else {
                    (x - 12.0 - tip_size.x).max(plot.min.x + 4.0)
                };
                let tip_y = (plot.min.y + 6.0).min(plot.max.y - tip_size.y - 4.0);
                let tip_rect = Rect::from_min_size(Pos2::new(tip_x, tip_y), tip_size);
                painter.rect_filled(tip_rect, CornerRadius::same(7), palette.bg_elevated);
                painter.rect_stroke(
                    tip_rect,
                    CornerRadius::same(7),
                    Stroke::new(1.0, palette.border_strong),
                    egui::StrokeKind::Inside,
                );
                painter.galley(tip_rect.min + Vec2::new(7.0, 5.0), galley, palette.text_primary);
            }
            true
        } else {
            false
        }
    } else {
        false
    };

    hovered
}

/// Dual-series sparkline chart for GPU Power (W) & Core Clock (MHz) with Y/X axes & crosshair.
pub fn draw_dual_sparkline(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    ring: &SparklineRingBuffer,
    height: f32,
    series_a: SparklineSeries<'_>,
    series_b: Option<SparklineSeries<'_>>,
) -> bool {
    let desired = Vec2::new(ui.available_width().max(180.0), height);
    let (outer, response) = ui.allocate_exact_size(desired, Sense::hover());
    if !ui.is_rect_visible(outer) {
        return false;
    }
    let painter = ui.painter_at(outer);

    painter.rect_filled(outer, CornerRadius::same(PILL_RADIUS), palette.bg_base);
    painter.rect_stroke(
        outer,
        CornerRadius::same(PILL_RADIUS),
        Stroke::new(1.0, palette.border_subtle),
        egui::StrokeKind::Inside,
    );

    let pad_left = 36.0;
    let pad_right = if series_b.is_some() { 42.0 } else { 10.0 };
    let pad_top = 8.0;
    let pad_bottom = 18.0;
    let plot = Rect::from_min_max(
        Pos2::new(outer.min.x + pad_left, outer.min.y + pad_top),
        Pos2::new(outer.max.x - pad_right, outer.max.y - pad_bottom),
    );
    let axis_font = FontId::monospace(9.5);
    let grid_stroke = Stroke::new(1.0, palette.grid_line);

    for (frac, label) in [(0.0_f32, 0.0_f32), (0.5, 0.5), (1.0, 1.0)] {
        let y = plot.max.y - plot.height() * frac;
        if frac > 0.01 && frac < 0.99 {
            painter.line_segment(
                [Pos2::new(plot.min.x, y), Pos2::new(plot.max.x, y)],
                grid_stroke,
            );
        }
        let va = series_a.min_y + (series_a.max_y - series_a.min_y) * label;
        painter.text(
            Pos2::new(plot.min.x - 4.0, y),
            egui::Align2::RIGHT_CENTER,
            format!("{va:.0}W"),
            axis_font.clone(),
            palette.text_muted,
        );
        if let Some(sb) = &series_b {
            let vb = sb.min_y + (sb.max_y - sb.min_y) * label;
            painter.text(
                Pos2::new(plot.max.x + 4.0, y),
                egui::Align2::LEFT_CENTER,
                format!("{vb:.0}"),
                axis_font.clone(),
                palette.text_muted,
            );
        }
    }

    for (frac, label) in [(0.0_f32, "-90s"), (0.5, "-45s"), (1.0, "Bây giờ")] {
        let x = plot.min.x + plot.width() * frac;
        let align = if frac < 0.05 {
            egui::Align2::LEFT_BOTTOM
        } else if frac > 0.95 {
            egui::Align2::RIGHT_BOTTOM
        } else {
            egui::Align2::CENTER_BOTTOM
        };
        painter.text(
            Pos2::new(x, outer.max.y - 3.0),
            align,
            label,
            axis_font.clone(),
            palette.text_muted,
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
        return false;
    }

    let to_pos_for = |idx: usize, val: f32, min_y: f32, max_y: f32| -> Pos2 {
        let span_y = (max_y - min_y).max(1.0);
        let tx = idx as f32 / (len - 1).max(1) as f32;
        let ty = ((val - min_y) / span_y).clamp(0.0, 1.0);
        Pos2::new(plot.min.x + tx * plot.width(), plot.max.y - ty * plot.height())
    };

    if let Some(sb) = &series_b {
        draw_smoothed_series(
            &painter,
            ring,
            len,
            plot.max.y,
            &|i, v| to_pos_for(i, v, sb.min_y, sb.max_y),
            sb.value_fn,
            sb.color,
            24,
        );
    }
    draw_smoothed_series(
        &painter,
        ring,
        len,
        plot.max.y,
        &|i, v| to_pos_for(i, v, series_a.min_y, series_a.max_y),
        series_a.value_fn,
        series_a.color,
        44,
    );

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
                        Some(v) => format!("{:.0}{}", v, sb.unit),
                        None => "N/A".to_string(),
                    };
                    text.push_str(&format!("\n{}: {}", sb.label, b_str));
                }
                let galley =
                    painter.layout_no_wrap(text, FontId::monospace(10.5), palette.text_primary);
                let tip_size = galley.size() + Vec2::new(12.0, 8.0);
                let tip_x = if x + 10.0 + tip_size.x <= plot.max.x {
                    x + 10.0
                } else {
                    (x - 10.0 - tip_size.x).max(plot.min.x + 4.0)
                };
                let tip_rect = Rect::from_min_size(Pos2::new(tip_x, plot.min.y + 4.0), tip_size);
                painter.rect_filled(tip_rect, CornerRadius::same(6), palette.bg_elevated);
                painter.rect_stroke(
                    tip_rect,
                    CornerRadius::same(6),
                    Stroke::new(1.0, palette.border_strong),
                    egui::StrokeKind::Inside,
                );
                painter.galley(tip_rect.min + Vec2::new(6.0, 4.0), galley, palette.text_primary);
            }
            return true;
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn draw_smoothed_series(
    painter: &egui::Painter,
    ring: &SparklineRingBuffer,
    len: usize,
    baseline_y: f32,
    to_pos: &dyn Fn(usize, f32) -> Pos2,
    value_fn: fn(SparklineSample) -> Option<f32>,
    color: Color32,
    top_alpha: u8,
) -> Option<Pos2> {
    let mut raw = [Pos2::ZERO; SPARKLINE_CAPACITY];
    let mut raw_count = 0usize;
    for i in 0..len {
        if let Some(val) = ring.get(i).and_then(value_fn).filter(|v| v.is_finite()) {
            raw[raw_count] = to_pos(i, val);
            raw_count += 1;
        }
    }
    if raw_count < 2 {
        return None;
    }

    // Subdivide with smooth midpoint quadratic interpolation (fixed stack buffer, zero heap alloc)
    const MAX_SMOOTH: usize = SPARKLINE_CAPACITY * 2;
    let mut pts = [Pos2::ZERO; MAX_SMOOTH];
    let mut count = 0usize;
    pts[count] = raw[0];
    count += 1;
    for i in 0..(raw_count - 1) {
        let p0 = raw[i];
        let p1 = raw[i + 1];
        let mid = Pos2::new((p0.x + p1.x) * 0.5, (p0.y + p1.y) * 0.5);
        if i > 0 && count + 1 < MAX_SMOOTH {
            let prev = raw[i - 1];
            let smooth_p0 = Pos2::new(
                p0.x,
                (prev.y * 0.18 + p0.y * 0.64 + p1.y * 0.18).min(baseline_y),
            );
            pts[count - 1] = smooth_p0;
        }
        if count < MAX_SMOOTH {
            pts[count] = mid;
            count += 1;
        }
        if count < MAX_SMOOTH {
            pts[count] = p1;
            count += 1;
        }
    }

    // Multi-layer vertical gradient fill (top -> mid -> bottom)
    let mut mesh = egui::Mesh::default();
    let top_color = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), top_alpha);
    let mid_color =
        Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), top_alpha / 3);
    let bottom_color = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 2);

    for p in &pts[..count] {
        let mid_y = p.y + (baseline_y - p.y) * 0.52;
        mesh.colored_vertex(*p, top_color);
        mesh.colored_vertex(Pos2::new(p.x, mid_y), mid_color);
        mesh.colored_vertex(Pos2::new(p.x, baseline_y), bottom_color);
    }
    for i in 0..(count - 1) {
        let b0 = (i * 3) as u32;
        let b1 = ((i + 1) * 3) as u32;
        mesh.add_triangle(b0, b0 + 1, b1);
        mesh.add_triangle(b0 + 1, b1 + 1, b1);
        mesh.add_triangle(b0 + 1, b0 + 2, b1 + 1);
        mesh.add_triangle(b0 + 2, b1 + 2, b1 + 1);
    }
    painter.add(egui::Shape::mesh(mesh));

    let stroke = Stroke::new(1.85, color);
    for pair in pts[..count].windows(2) {
        painter.line_segment([pair[0], pair[1]], stroke);
    }

    Some(pts[count - 1])
}

/// Quick profile segmented control with smooth sliding background pill.
/// Automatically uses compact labels when placed in a narrower Bento column.
pub fn segmented_profile_bar(
    ui: &mut egui::Ui,
    palette: &ThemePalette,
    active_profile: FanProfile,
    anim_pill: &mut Option<(f32, f32)>,
    dt: f32,
    reduced_motion: bool,
) -> Option<FanProfile> {
    const ITEMS: [(FanProfile, &str, &str); 5] = [
        (FanProfile::Silent, "Silent", "Silent"),
        (FanProfile::Balanced, "Balanced", "Balanced"),
        (FanProfile::Gaming, "Gaming", "Gaming"),
        (FanProfile::BiosAuto, "BIOS Auto", "BIOS"),
        (FanProfile::Custom, "Custom", "Custom"),
    ];

    let total_w = ui.available_width().max(240.0);
    let height = 32.0;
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
        .position(|(p, _, _)| *p == active_profile)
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

    let compact = seg_w < 68.0;
    let font_size = if seg_w < 60.0 { 11.0 } else { 12.0 };
    let mut clicked = None;
    for (idx, (profile, full_label, short_label)) in ITEMS.iter().enumerate() {
        let seg_rect = Rect::from_min_size(
            Pos2::new(container_rect.min.x + pad + seg_w * idx as f32, container_rect.min.y + pad),
            Vec2::new(seg_w, height - pad * 2.0),
        );
        let resp = ui
            .interact(
                seg_rect,
                ui.make_persistent_id(format!("seg_profile_{idx}")),
                Sense::click(),
            )
            .on_hover_text(*full_label);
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
            if compact { *short_label } else { *full_label },
            FontId::proportional(font_size),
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
        .anchor(egui::Align2::RIGHT_BOTTOM, Vec2::new(-16.0, -34.0 + slide))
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
                            .size(12.0)
                            .strong()
                            .color(palette.text_primary),
                    );
                });
        });
}
