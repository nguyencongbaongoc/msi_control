use crate::theme::ThemePalette;
use eframe::egui::{self, Color32, CornerRadius, FontId, Painter, Pos2, Rect, Stroke, Vec2};
use msi_contracts::ThemeMode;

/// Allocates a square icon box and invokes `draw_fn` with its [`Painter`] and [`Rect`].
pub fn paint_icon(
    ui: &mut egui::Ui,
    size: f32,
    draw_fn: impl FnOnce(&Painter, Rect),
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(size), egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        draw_fn(ui.painter(), rect);
    }
    response
}

/// Crisp geometric CPU chip icon (package + die + 4-side pins).
pub fn draw_cpu_icon(painter: &Painter, rect: Rect, color: Color32) {
    let s = rect.width().min(rect.height());
    let c = rect.center();
    let stroke = Stroke::new((s * 0.085).max(1.2), color);
    let body = Rect::from_center_size(c, Vec2::splat(s * 0.56));
    painter.rect_stroke(body, CornerRadius::same(2), stroke, egui::StrokeKind::Middle);

    let die = Rect::from_center_size(c, Vec2::splat(s * 0.26));
    painter.rect_filled(die, CornerRadius::same(1), color);

    let pin_len = s * 0.14;
    for offset in [-0.16_f32, 0.0, 0.16] {
        let o = s * offset;
        // Top & bottom
        painter.line_segment(
            [Pos2::new(c.x + o, body.min.y), Pos2::new(c.x + o, body.min.y - pin_len)],
            stroke,
        );
        painter.line_segment(
            [Pos2::new(c.x + o, body.max.y), Pos2::new(c.x + o, body.max.y + pin_len)],
            stroke,
        );
        // Left & right
        painter.line_segment(
            [Pos2::new(body.min.x, c.y + o), Pos2::new(body.min.x - pin_len, c.y + o)],
            stroke,
        );
        painter.line_segment(
            [Pos2::new(body.max.x, c.y + o), Pos2::new(body.max.x + pin_len, c.y + o)],
            stroke,
        );
    }
}

/// Crisp geometric GPU card icon (shroud + dual fan circles + PCIe connector).
pub fn draw_gpu_icon(painter: &Painter, rect: Rect, color: Color32) {
    let s = rect.width().min(rect.height());
    let c = rect.center();
    let stroke = Stroke::new((s * 0.085).max(1.2), color);
    let body = Rect::from_center_size(
        Pos2::new(c.x + s * 0.03, c.y - s * 0.04),
        Vec2::new(s * 0.78, s * 0.46),
    );
    painter.rect_stroke(body, CornerRadius::same(2), stroke, egui::StrokeKind::Middle);

    // Bracket on left
    painter.line_segment(
        [
            Pos2::new(body.min.x - s * 0.06, body.min.y - s * 0.06),
            Pos2::new(body.min.x - s * 0.06, body.max.y + s * 0.14),
        ],
        stroke,
    );

    // Dual fan circles
    let r = s * 0.13;
    let left_fan = Pos2::new(body.min.x + body.width() * 0.32, body.center().y);
    let right_fan = Pos2::new(body.min.x + body.width() * 0.70, body.center().y);
    painter.circle_stroke(left_fan, r, stroke);
    painter.circle_stroke(right_fan, r, stroke);
    painter.circle_filled(left_fan, s * 0.035, color);
    painter.circle_filled(right_fan, s * 0.035, color);

    // PCIe finger edge
    painter.line_segment(
        [
            Pos2::new(body.min.x + s * 0.12, body.max.y + s * 0.07),
            Pos2::new(body.max.x - s * 0.14, body.max.y + s * 0.07),
        ],
        Stroke::new((s * 0.09).max(1.3), color),
    );
}

/// Crisp geometric RAM DIMM stick icon.
pub fn draw_ram_icon(painter: &Painter, rect: Rect, color: Color32) {
    let s = rect.width().min(rect.height());
    let c = rect.center();
    let stroke = Stroke::new((s * 0.085).max(1.2), color);
    let body = Rect::from_center_size(
        Pos2::new(c.x, c.y - s * 0.04),
        Vec2::new(s * 0.80, s * 0.40),
    );
    painter.rect_stroke(body, CornerRadius::same(2), stroke, egui::StrokeKind::Middle);

    // Memory ICs inside stick
    for idx in 0..3 {
        let frac = (idx as f32 + 0.5) / 3.0;
        let chip_center = Pos2::new(body.min.x + body.width() * frac, body.center().y);
        let chip = Rect::from_center_size(chip_center, Vec2::new(s * 0.13, s * 0.18));
        painter.rect_filled(chip, CornerRadius::same(1), color);
    }

    // Contact pins along bottom
    for i in 0..6 {
        let x = body.min.x + body.width() * (0.12 + i as f32 * 0.15);
        painter.line_segment(
            [Pos2::new(x, body.max.y), Pos2::new(x, body.max.y + s * 0.12)],
            stroke,
        );
    }
}

/// Crisp motherboard silhouette icon.
pub fn draw_board_icon(painter: &Painter, rect: Rect, color: Color32) {
    let s = rect.width().min(rect.height());
    let c = rect.center();
    let stroke = Stroke::new((s * 0.085).max(1.2), color);
    let body = Rect::from_center_size(c, Vec2::splat(s * 0.72));
    painter.rect_stroke(body, CornerRadius::same(2), stroke, egui::StrokeKind::Middle);

    // CPU socket box
    let sock = Rect::from_center_size(
        Pos2::new(c.x - s * 0.10, c.y - s * 0.10),
        Vec2::splat(s * 0.24),
    );
    painter.rect_stroke(sock, CornerRadius::same(1), stroke, egui::StrokeKind::Middle);

    // PCIe horizontal slots
    for dy in [0.16_f32, 0.26] {
        painter.line_segment(
            [
                Pos2::new(body.min.x + s * 0.12, c.y + s * dy),
                Pos2::new(body.max.x - s * 0.16, c.y + s * dy),
            ],
            stroke,
        );
    }
    // VRM / RAM vertical strip
    painter.line_segment(
        [
            Pos2::new(body.max.x - s * 0.16, body.min.y + s * 0.12),
            Pos2::new(body.max.x - s * 0.16, c.y + s * 0.05),
        ],
        stroke,
    );
}

/// Rotating 5-blade geometric fan icon with outer housing ring and center hub.
pub fn draw_fan_icon(painter: &Painter, rect: Rect, color: Color32, angle_rad: f32) {
    let s = rect.width().min(rect.height());
    let c = rect.center();
    let outer_r = s * 0.44;
    let hub_r = s * 0.12;
    let stroke = Stroke::new((s * 0.075).max(1.1), color);

    painter.circle_stroke(c, outer_r, stroke);

    const BLADES: usize = 5;
    for i in 0..BLADES {
        let base_a = angle_rad + (i as f32) * std::f32::consts::TAU / (BLADES as f32);
        let tip_a = base_a + 0.48;
        let trail_a = base_a + 0.85;

        let p0 = Pos2::new(c.x + hub_r * base_a.cos(), c.y + hub_r * base_a.sin());
        let p1 = Pos2::new(
            c.x + (outer_r * 0.84) * tip_a.cos(),
            c.y + (outer_r * 0.84) * tip_a.sin(),
        );
        let p2 = Pos2::new(
            c.x + (outer_r * 0.68) * trail_a.cos(),
            c.y + (outer_r * 0.68) * trail_a.sin(),
        );
        let p3 = Pos2::new(
            c.x + hub_r * (base_a + 0.55).cos(),
            c.y + hub_r * (base_a + 0.55).sin(),
        );
        painter.add(egui::Shape::convex_polygon(
            vec![p0, p1, p2, p3],
            Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 205),
            Stroke::NONE,
        ));
    }

    painter.circle_filled(c, hub_r, color);
}

/// Thermometer vector icon with optional fill level (`0.0..=1.0`).
pub fn draw_thermometer_icon(painter: &Painter, rect: Rect, color: Color32, fill_ratio: f32) {
    let s = rect.width().min(rect.height());
    let c = rect.center();
    let stroke = Stroke::new((s * 0.085).max(1.2), color);
    let stem_w = s * 0.22;
    let stem_top = rect.min.y + s * 0.12;
    let bulb_c = Pos2::new(c.x, rect.max.y - s * 0.24);
    let bulb_r = s * 0.17;

    let stem = Rect::from_min_max(
        Pos2::new(c.x - stem_w * 0.5, stem_top),
        Pos2::new(c.x + stem_w * 0.5, bulb_c.y - bulb_r * 0.4),
    );
    painter.rect_stroke(stem, CornerRadius::same(4), stroke, egui::StrokeKind::Middle);
    painter.circle_stroke(bulb_c, bulb_r, stroke);
    painter.circle_filled(bulb_c, bulb_r * 0.62, color);

    let level = fill_ratio.clamp(0.1, 1.0);
    let fill_top = stem.max.y - stem.height() * level;
    painter.line_segment(
        [Pos2::new(c.x, bulb_c.y), Pos2::new(c.x, fill_top)],
        Stroke::new((s * 0.09).max(1.5), color),
    );
}

/// Crisp lightning bolt icon for Power / Performance.
pub fn draw_power_icon(painter: &Painter, rect: Rect, color: Color32) {
    let s = rect.width().min(rect.height());
    let c = rect.center();
    let pts = [
        Pos2::new(c.x + s * 0.06, c.y - s * 0.42),
        Pos2::new(c.x - s * 0.22, c.y + s * 0.04),
        Pos2::new(c.x + s * 0.02, c.y + s * 0.04),
        Pos2::new(c.x - s * 0.08, c.y + s * 0.42),
        Pos2::new(c.x + s * 0.24, c.y - s * 0.04),
        Pos2::new(c.x, c.y - s * 0.04),
    ];
    painter.add(egui::Shape::closed_line(
        pts.to_vec(),
        Stroke::new((s * 0.085).max(1.3), color),
    ));
}

/// Geometric shield icon with optional verification checkmark.
pub fn draw_shield_icon(painter: &Painter, rect: Rect, color: Color32, verified: bool) {
    let s = rect.width().min(rect.height());
    let c = rect.center();
    let stroke = Stroke::new((s * 0.085).max(1.2), color);
    let pts = vec![
        Pos2::new(c.x, c.y - s * 0.40),
        Pos2::new(c.x + s * 0.34, c.y - s * 0.26),
        Pos2::new(c.x + s * 0.28, c.y + s * 0.14),
        Pos2::new(c.x, c.y + s * 0.42),
        Pos2::new(c.x - s * 0.28, c.y + s * 0.14),
        Pos2::new(c.x - s * 0.34, c.y - s * 0.26),
    ];
    painter.add(egui::Shape::closed_line(pts, stroke));

    if verified {
        painter.line_segment(
            [
                Pos2::new(c.x - s * 0.14, c.y),
                Pos2::new(c.x - s * 0.03, c.y + s * 0.12),
            ],
            stroke,
        );
        painter.line_segment(
            [
                Pos2::new(c.x - s * 0.03, c.y + s * 0.12),
                Pos2::new(c.x + s * 0.17, c.y - s * 0.12),
            ],
            stroke,
        );
    }
}

/// Sun / Moon / System theme icon.
pub fn draw_theme_icon(painter: &Painter, rect: Rect, color: Color32, mode: ThemeMode) {
    let s = rect.width().min(rect.height());
    let c = rect.center();
    let stroke = Stroke::new((s * 0.085).max(1.2), color);

    match mode {
        ThemeMode::Light => {
            painter.circle_stroke(c, s * 0.20, stroke);
            for i in 0..8 {
                let a = (i as f32) * std::f32::consts::TAU / 8.0;
                painter.line_segment(
                    [
                        Pos2::new(c.x + s * 0.28 * a.cos(), c.y + s * 0.28 * a.sin()),
                        Pos2::new(c.x + s * 0.40 * a.cos(), c.y + s * 0.40 * a.sin()),
                    ],
                    stroke,
                );
            }
        }
        ThemeMode::Dark => {
            // Crescent moon built from outer arc + inner offset arc
            let mut pts = Vec::with_capacity(18);
            for i in 0..=10 {
                let a = -0.7 + (i as f32 / 10.0) * 4.2;
                pts.push(Pos2::new(c.x + s * 0.34 * a.cos(), c.y + s * 0.34 * a.sin()));
            }
            for i in (0..=8).rev() {
                let a = -0.3 + (i as f32 / 8.0) * 3.4;
                pts.push(Pos2::new(
                    c.x + s * 0.14 + s * 0.25 * a.cos(),
                    c.y - s * 0.08 + s * 0.25 * a.sin(),
                ));
            }
            painter.add(egui::Shape::closed_line(pts, stroke));
        }
        ThemeMode::System => {
            painter.circle_stroke(c, s * 0.34, stroke);
            painter.line_segment(
                [Pos2::new(c.x, c.y - s * 0.34), Pos2::new(c.x, c.y + s * 0.34)],
                stroke,
            );
            // Half fill on right side
            let mut semi = Vec::with_capacity(10);
            for i in 0..=8 {
                let a = -std::f32::consts::FRAC_PI_2 + (i as f32 / 8.0) * std::f32::consts::PI;
                semi.push(Pos2::new(c.x + s * 0.30 * a.cos(), c.y + s * 0.30 * a.sin()));
            }
            painter.add(egui::Shape::convex_polygon(semi, color, Stroke::NONE));
        }
    }
}

/// Settings gear vector icon with 6 teeth + center ring.
pub fn draw_settings_icon(painter: &Painter, rect: Rect, color: Color32) {
    let s = rect.width().min(rect.height());
    let c = rect.center();
    let stroke = Stroke::new((s * 0.085).max(1.2), color);
    painter.circle_stroke(c, s * 0.22, stroke);
    painter.circle_filled(c, s * 0.07, color);

    for i in 0..6 {
        let a = (i as f32) * std::f32::consts::TAU / 6.0;
        painter.line_segment(
            [
                Pos2::new(c.x + s * 0.24 * a.cos(), c.y + s * 0.24 * a.sin()),
                Pos2::new(c.x + s * 0.39 * a.cos(), c.y + s * 0.39 * a.sin()),
            ],
            Stroke::new((s * 0.12).max(1.6), color),
        );
    }
}

/// Padlock icon (`locked = true` closed shackle, `locked = false` open shackle).
pub fn draw_lock_icon(painter: &Painter, rect: Rect, color: Color32, locked: bool) {
    let s = rect.width().min(rect.height());
    let c = rect.center();
    let stroke = Stroke::new((s * 0.09).max(1.2), color);

    let body = Rect::from_center_size(
        Pos2::new(c.x, c.y + s * 0.12),
        Vec2::new(s * 0.56, s * 0.40),
    );
    painter.rect_stroke(body, CornerRadius::same(2), stroke, egui::StrokeKind::Middle);
    painter.circle_filled(body.center(), s * 0.06, color);

    let shackle_shift = if locked { 0.0 } else { -s * 0.12 };
    let r = s * 0.18;
    let arc_center = Pos2::new(c.x + shackle_shift, body.min.y - s * 0.02);
    let mut arc_pts = Vec::with_capacity(9);
    for i in 0..=8 {
        let a = std::f32::consts::PI + (i as f32 / 8.0) * std::f32::consts::PI;
        arc_pts.push(Pos2::new(
            arc_center.x + r * a.cos(),
            arc_center.y + r * a.sin(),
        ));
    }
    painter.add(egui::Shape::line(arc_pts, stroke));
}

/// Crisp vector hexagonal badge logo for `msi_lite` in the top header.
pub fn draw_logo_badge(painter: &Painter, rect: Rect, palette: &ThemePalette) {
    let s = rect.width().min(rect.height());
    let c = rect.center();
    let r = s * 0.45;
    let mut hex = Vec::with_capacity(6);
    for i in 0..6 {
        let a = -std::f32::consts::FRAC_PI_2 + (i as f32) * std::f32::consts::TAU / 6.0;
        hex.push(Pos2::new(c.x + r * a.cos(), c.y + r * a.sin()));
    }
    painter.add(egui::Shape::convex_polygon(
        hex.clone(),
        palette.accent_soft,
        Stroke::new(1.3, palette.accent),
    ));

    // Inner stylized 'M' pulse / rotor wing motif
    let w = s * 0.23;
    let h = s * 0.19;
    let pts = vec![
        Pos2::new(c.x - w, c.y + h),
        Pos2::new(c.x - w * 0.55, c.y - h),
        Pos2::new(c.x, c.y + h * 0.25),
        Pos2::new(c.x + w * 0.55, c.y - h),
        Pos2::new(c.x + w, c.y + h),
    ];
    painter.add(egui::Shape::line(pts, Stroke::new(1.6, palette.text_primary)));
}

/// Compact rotating 7-blade fan hub with outer PWM duty arc ring.
#[allow(clippy::too_many_arguments)]
pub fn draw_fan_hub_gauge(
    painter: &Painter,
    rect: Rect,
    palette: &ThemePalette,
    duty_pct: Option<u8>,
    rpm: Option<u32>,
    angle_rad: f32,
    ring_color: Color32,
    is_fan_stop: bool,
) {
    let s = rect.width().min(rect.height());
    let c = rect.center();
    let outer_r = s * 0.45;
    let track_w = (s * 0.085).clamp(3.2, 4.8);

    // Outer background track ring
    painter.circle_stroke(c, outer_r, Stroke::new(track_w, palette.bg_base));
    painter.circle_stroke(c, outer_r, Stroke::new(1.0, palette.border_subtle));

    // Active duty arc (starts top 12 o'clock clockwise)
    let frac = duty_pct
        .map(|d| (d as f32 / 100.0).clamp(0.0, 1.0))
        .unwrap_or(0.0);
    if frac > 0.01 {
        let start = -std::f32::consts::FRAC_PI_2;
        let sweep = std::f32::consts::TAU * frac;
        let steps = ((frac * 32.0).ceil() as usize).clamp(4, 32);
        let mut prev = Pos2::new(c.x + outer_r * start.cos(), c.y + outer_r * start.sin());
        painter.circle_filled(prev, track_w * 0.5, ring_color);
        for i in 1..=steps {
            let a = start + sweep * (i as f32 / steps as f32);
            let cur = Pos2::new(c.x + outer_r * a.cos(), c.y + outer_r * a.sin());
            painter.line_segment([prev, cur], Stroke::new(track_w, ring_color));
            prev = cur;
        }
        painter.circle_filled(prev, track_w * 0.5, ring_color);
    }

    // Inner rotor housing well
    let inner_r = outer_r - track_w * 0.9;
    painter.circle_filled(c, inner_r, palette.bg_base);

    // 7-blade swept impeller
    let spinning = rpm.unwrap_or(0) > 0;
    let blade_color = if is_fan_stop {
        Color32::from_rgba_unmultiplied(palette.teal.r(), palette.teal.g(), palette.teal.b(), 105)
    } else if spinning {
        Color32::from_rgba_unmultiplied(ring_color.r(), ring_color.g(), ring_color.b(), 205)
    } else {
        Color32::from_rgba_unmultiplied(
            palette.readonly.r(),
            palette.readonly.g(),
            palette.readonly.b(),
            120,
        )
    };

    const BLADES: usize = 7;
    let hub_r = inner_r * 0.30;
    let tip_r = inner_r * 0.88;
    for i in 0..BLADES {
        let base_a = angle_rad + (i as f32) * std::f32::consts::TAU / (BLADES as f32);
        let p0 = Pos2::new(c.x + hub_r * base_a.cos(), c.y + hub_r * base_a.sin());
        let p1 = Pos2::new(
            c.x + (tip_r * 0.68) * (base_a + 0.25).cos(),
            c.y + (tip_r * 0.68) * (base_a + 0.25).sin(),
        );
        let p2 = Pos2::new(
            c.x + tip_r * (base_a + 0.54).cos(),
            c.y + tip_r * (base_a + 0.54).sin(),
        );
        let p3 = Pos2::new(
            c.x + (tip_r * 0.72) * (base_a + 0.78).cos(),
            c.y + (tip_r * 0.72) * (base_a + 0.78).sin(),
        );
        let p4 = Pos2::new(
            c.x + hub_r * (base_a + 0.48).cos(),
            c.y + hub_r * (base_a + 0.48).sin(),
        );
        painter.add(egui::Shape::convex_polygon(
            vec![p0, p1, p2, p3, p4],
            blade_color,
            Stroke::NONE,
        ));
    }

    // Center hub + subtle inner ring
    painter.circle_filled(c, hub_r + 1.0, palette.bg_elevated);
    painter.circle_stroke(c, hub_r + 1.0, Stroke::new(1.0, ring_color));
    painter.circle_filled(c, (hub_r * 0.42).max(1.8), ring_color);

    if duty_pct.is_none() && rpm.is_none() {
        painter.text(
            c,
            egui::Align2::CENTER_CENTER,
            "?",
            FontId::monospace((s * 0.19).max(9.0)),
            palette.text_muted,
        );
    }
}

/// Balance scale / bars icon for Balanced Power Plan.
pub fn draw_balance_icon(painter: &Painter, rect: Rect, color: Color32) {
    let s = rect.width().min(rect.height());
    let c = rect.center();
    let stroke = Stroke::new((s * 0.085).max(1.2), color);
    painter.line_segment(
        [
            Pos2::new(c.x - s * 0.34, c.y - s * 0.14),
            Pos2::new(c.x + s * 0.34, c.y - s * 0.14),
        ],
        stroke,
    );
    painter.line_segment(
        [
            Pos2::new(c.x, c.y - s * 0.28),
            Pos2::new(c.x, c.y + s * 0.32),
        ],
        stroke,
    );
    painter.line_segment(
        [
            Pos2::new(c.x - s * 0.22, c.y + s * 0.32),
            Pos2::new(c.x + s * 0.22, c.y + s * 0.32),
        ],
        stroke,
    );
    painter.circle_stroke(Pos2::new(c.x - s * 0.26, c.y + s * 0.08), s * 0.11, stroke);
    painter.circle_stroke(Pos2::new(c.x + s * 0.26, c.y + s * 0.08), s * 0.11, stroke);
}

/// Leaf / eco icon for Power Saver plan.
pub fn draw_eco_icon(painter: &Painter, rect: Rect, color: Color32) {
    let s = rect.width().min(rect.height());
    let c = rect.center();
    let stroke = Stroke::new((s * 0.085).max(1.2), color);
    let pts = vec![
        Pos2::new(c.x - s * 0.30, c.y + s * 0.24),
        Pos2::new(c.x - s * 0.28, c.y - s * 0.14),
        Pos2::new(c.x + s * 0.04, c.y - s * 0.36),
        Pos2::new(c.x + s * 0.34, c.y - s * 0.30),
        Pos2::new(c.x + s * 0.28, c.y + s * 0.08),
        Pos2::new(c.x - s * 0.02, c.y + s * 0.28),
    ];
    painter.add(egui::Shape::closed_line(pts, stroke));
    painter.line_segment(
        [
            Pos2::new(c.x - s * 0.34, c.y + s * 0.34),
            Pos2::new(c.x + s * 0.18, c.y - s * 0.14),
        ],
        stroke,
    );
}

/// Accent swatch ring icon.
pub fn draw_accent_dot_icon(painter: &Painter, rect: Rect, accent: Color32, ring: Color32) {
    let s = rect.width().min(rect.height());
    let c = rect.center();
    painter.circle_stroke(c, s * 0.38, Stroke::new(1.2, ring));
    painter.circle_filled(c, s * 0.24, accent);
}

/// Diagnostic status lamp (filled + soft outer halo when active).
pub fn draw_status_lamp(painter: &Painter, center: Pos2, color: Color32, active: bool) {
    if active {
        painter.circle_filled(
            center,
            5.2,
            Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 58),
        );
    }
    painter.circle_filled(center, 3.0, color);
}
