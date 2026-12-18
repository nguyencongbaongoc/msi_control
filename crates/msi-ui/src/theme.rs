use eframe::egui::{self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Stroke, TextStyle};
use msi_contracts::{AccentPreset, SafetyState, ThemeMode};
use std::path::Path;
use std::sync::Arc;

pub const CARD_RADIUS: u8 = 11;
pub const CONTROL_RADIUS: u8 = 10;
pub const PILL_RADIUS: u8 = 8;

/// 3-tier industrial surface hierarchy and semantic color tokens.
#[derive(Debug, Clone, Copy)]
pub struct ThemePalette {
    pub is_dark: bool,
    pub accent_preset: AccentPreset,
    pub bg_base: Color32,
    pub bg_surface: Color32,
    pub bg_elevated: Color32,
    pub bg_hover: Color32,
    pub card_top_highlight: Color32,
    pub border_subtle: Color32,
    pub border_strong: Color32,
    pub text_primary: Color32,
    pub text_secondary: Color32,
    pub text_muted: Color32,
    pub teal: Color32,
    pub calm: Color32,
    pub warm: Color32,
    pub hot: Color32,
    pub safe: Color32,
    pub readonly: Color32,
    pub accent: Color32,
    pub accent_soft: Color32,
    pub accent_glow: Color32,
    pub warning_bg: Color32,
    pub error_bg: Color32,
    pub success_bg: Color32,
    pub grid_line: Color32,
}

impl ThemePalette {
    pub fn dark() -> Self {
        Self::for_mode_and_accent(true, AccentPreset::CyanSteel)
    }

    pub fn light() -> Self {
        Self::for_mode_and_accent(false, AccentPreset::CyanSteel)
    }

    pub fn for_mode_and_accent(is_dark: bool, preset: AccentPreset) -> Self {
        let (accent, accent_soft, accent_glow) = accent_tokens(is_dark, preset);
        if is_dark {
            Self {
                is_dark: true,
                accent_preset: preset,
                bg_base: Color32::from_rgb(11, 15, 22),
                bg_surface: Color32::from_rgb(18, 24, 36),
                bg_elevated: Color32::from_rgb(24, 32, 48),
                bg_hover: Color32::from_rgb(32, 43, 64),
                card_top_highlight: Color32::from_rgba_unmultiplied(255, 255, 255, 16),
                border_subtle: Color32::from_rgb(31, 42, 60),
                border_strong: Color32::from_rgb(51, 68, 96),
                text_primary: Color32::from_rgb(237, 242, 250),
                text_secondary: Color32::from_rgb(169, 184, 207),
                text_muted: Color32::from_rgb(110, 128, 155),
                teal: Color32::from_rgb(45, 212, 191),
                calm: Color32::from_rgb(56, 189, 248),
                warm: Color32::from_rgb(245, 158, 11),
                hot: Color32::from_rgb(244, 92, 92),
                safe: Color32::from_rgb(16, 185, 129),
                readonly: Color32::from_rgb(148, 163, 184),
                accent,
                accent_soft,
                accent_glow,
                warning_bg: Color32::from_rgb(48, 34, 15),
                error_bg: Color32::from_rgb(54, 20, 25),
                success_bg: Color32::from_rgb(15, 44, 36),
                grid_line: Color32::from_rgb(27, 36, 53),
            }
        } else {
            Self {
                is_dark: false,
                accent_preset: preset,
                bg_base: Color32::from_rgb(238, 242, 247),
                bg_surface: Color32::from_rgb(255, 255, 255),
                bg_elevated: Color32::from_rgb(228, 234, 243),
                bg_hover: Color32::from_rgb(214, 224, 237),
                card_top_highlight: Color32::from_rgba_unmultiplied(255, 255, 255, 210),
                border_subtle: Color32::from_rgb(203, 213, 225),
                border_strong: Color32::from_rgb(148, 163, 184),
                text_primary: Color32::from_rgb(15, 23, 42),
                text_secondary: Color32::from_rgb(51, 65, 85),
                text_muted: Color32::from_rgb(100, 116, 139),
                teal: Color32::from_rgb(13, 148, 136),
                calm: Color32::from_rgb(2, 132, 199),
                warm: Color32::from_rgb(217, 119, 6),
                hot: Color32::from_rgb(220, 38, 38),
                safe: Color32::from_rgb(5, 150, 105),
                readonly: Color32::from_rgb(100, 116, 139),
                accent,
                accent_soft,
                accent_glow,
                warning_bg: Color32::from_rgb(254, 243, 199),
                error_bg: Color32::from_rgb(254, 226, 226),
                success_bg: Color32::from_rgb(209, 250, 229),
                grid_line: Color32::from_rgb(219, 227, 237),
            }
        }
    }
}

pub fn accent_tokens(is_dark: bool, preset: AccentPreset) -> (Color32, Color32, Color32) {
    let base = match (is_dark, preset) {
        (true, AccentPreset::CyanSteel) => Color32::from_rgb(56, 189, 248),
        (false, AccentPreset::CyanSteel) => Color32::from_rgb(2, 132, 199),
        (true, AccentPreset::MsiCrimson) => Color32::from_rgb(230, 57, 70),
        (false, AccentPreset::MsiCrimson) => Color32::from_rgb(200, 30, 43),
        (true, AccentPreset::Emerald) => Color32::from_rgb(16, 185, 129),
        (false, AccentPreset::Emerald) => Color32::from_rgb(5, 150, 105),
    };
    let soft_alpha = if is_dark { 36 } else { 28 };
    let glow_alpha = if is_dark { 78 } else { 52 };
    let soft = Color32::from_rgba_unmultiplied(base.r(), base.g(), base.b(), soft_alpha);
    let glow = Color32::from_rgba_unmultiplied(base.r(), base.g(), base.b(), glow_alpha);
    (base, soft, glow)
}

/// Resolves whether dark mode should be active for the given [`ThemeMode`].
pub fn resolve_dark_mode(ctx: &egui::Context, mode: ThemeMode) -> bool {
    match mode {
        ThemeMode::Dark => true,
        ThemeMode::Light => false,
        ThemeMode::System => ctx
            .system_theme()
            .map(|t| t == egui::Theme::Dark)
            .unwrap_or(true),
    }
}

/// Returns the palette matching [`ThemeMode`] and [`AccentPreset`].
pub fn palette_for_mode(
    ctx: &egui::Context,
    mode: ThemeMode,
    accent: AccentPreset,
) -> ThemePalette {
    ThemePalette::for_mode_and_accent(resolve_dark_mode(ctx, mode), accent)
}

/// Applies the 3-tier industrial visuals and typography spacing to `ctx`.
pub fn apply_theme(
    ctx: &egui::Context,
    mode: ThemeMode,
    accent: AccentPreset,
    reduced_motion: bool,
) -> ThemePalette {
    let palette = palette_for_mode(ctx, mode, accent);
    let mut visuals = if palette.is_dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };

    visuals.panel_fill = palette.bg_base;
    visuals.window_fill = palette.bg_base;
    visuals.extreme_bg_color = palette.bg_base;
    visuals.faint_bg_color = palette.bg_elevated;
    visuals.override_text_color = Some(palette.text_primary);

    visuals.widgets.noninteractive.bg_fill = palette.bg_surface;
    visuals.widgets.noninteractive.weak_bg_fill = palette.bg_surface;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, palette.border_subtle);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, palette.text_secondary);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(CONTROL_RADIUS);

    visuals.widgets.inactive.bg_fill = palette.bg_elevated;
    visuals.widgets.inactive.weak_bg_fill = palette.bg_elevated;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, palette.border_strong);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.2, palette.text_primary);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(CONTROL_RADIUS);

    visuals.widgets.hovered.bg_fill = palette.bg_hover;
    visuals.widgets.hovered.weak_bg_fill = palette.bg_hover;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, palette.accent);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, palette.text_primary);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(CONTROL_RADIUS);

    visuals.widgets.active.bg_fill = palette.accent_soft;
    visuals.widgets.active.weak_bg_fill = palette.accent_soft;
    visuals.widgets.active.bg_stroke = Stroke::new(1.2, palette.accent);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0, palette.text_primary);
    visuals.widgets.active.corner_radius = CornerRadius::same(CONTROL_RADIUS);

    visuals.selection.bg_fill = palette.accent_soft;
    visuals.selection.stroke = Stroke::new(1.0, palette.accent);
    visuals.window_corner_radius = CornerRadius::same(CARD_RADIUS);
    visuals.menu_corner_radius = CornerRadius::same(CONTROL_RADIUS);
    visuals.window_stroke = Stroke::new(1.0, palette.border_subtle);

    let egui_theme = if palette.is_dark {
        egui::Theme::Dark
    } else {
        egui::Theme::Light
    };
    ctx.set_theme(egui_theme);
    ctx.set_visuals_of(egui_theme, visuals);

    ctx.all_styles_mut(|style| {
        style.animation_time = if reduced_motion { 0.0 } else { 0.14 };
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.button_padding = egui::vec2(10.0, 5.0);
        style.spacing.interact_size.y = 26.0;
        style.text_styles.insert(TextStyle::Heading, FontId::proportional(17.0));
        style.text_styles.insert(TextStyle::Body, FontId::proportional(13.0));
        style.text_styles.insert(TextStyle::Button, FontId::proportional(12.5));
        style.text_styles.insert(TextStyle::Small, FontId::proportional(11.0));
        style.text_styles.insert(TextStyle::Monospace, FontId::monospace(12.5));
    });

    palette
}

/// Loads Windows Vietnamese-capable fonts (`SegUIVar.ttf`, `segoeui.ttf`,
/// `CascadiaMono.ttf`, `consola.ttf`) cleanly into [`FontDefinitions`],
/// falling back gracefully to built-in `egui` fonts when absent.
pub fn build_font_definitions() -> FontDefinitions {
    let proportional_candidates = [
        ("win_segoe_ui_var", r"C:\Windows\Fonts\SegUIVar.ttf"),
        ("win_segoe_ui", r"C:\Windows\Fonts\segoeui.ttf"),
    ];
    let mono_candidates = [
        ("win_cascadia_mono", r"C:\Windows\Fonts\CascadiaMono.ttf"),
        ("win_consola", r"C:\Windows\Fonts\consola.ttf"),
    ];
    build_font_definitions_from_paths(&proportional_candidates, &mono_candidates)
}

pub(crate) fn build_font_definitions_from_paths(
    proportional_candidates: &[(&str, &str)],
    mono_candidates: &[(&str, &str)],
) -> FontDefinitions {
    let mut fonts = FontDefinitions::default();

    let mut prop_loaded = Vec::new();
    for (name, path) in proportional_candidates {
        if let Some(data) = load_font_file(Path::new(path)) {
            fonts.font_data.insert((*name).to_string(), Arc::new(data));
            prop_loaded.push((*name).to_string());
        }
    }
    if !prop_loaded.is_empty() {
        let family = fonts.families.entry(FontFamily::Proportional).or_default();
        for (idx, name) in prop_loaded.into_iter().enumerate() {
            family.insert(idx, name);
        }
    }

    let mut mono_loaded = Vec::new();
    for (name, path) in mono_candidates {
        if let Some(data) = load_font_file(Path::new(path)) {
            fonts.font_data.insert((*name).to_string(), Arc::new(data));
            mono_loaded.push((*name).to_string());
        }
    }
    if !mono_loaded.is_empty() {
        let family = fonts.families.entry(FontFamily::Monospace).or_default();
        for (idx, name) in mono_loaded.into_iter().enumerate() {
            family.insert(idx, name);
        }
    }

    fonts
}

/// Applies Vietnamese-ready system fonts with built-in fallbacks to `ctx`.
pub fn configure_fonts(ctx: &egui::Context) {
    ctx.set_fonts(build_font_definitions());
}

fn load_font_file(path: &Path) -> Option<FontData> {
    let bytes = std::fs::read(path).ok()?;
    if bytes.is_empty() {
        return None;
    }
    Some(FontData::from_owned(bytes))
}

/// Interpolates a smooth thermal gradient (`Calm teal -> Warm amber -> Hot coral`) for `t in 0.0..=1.0`.
pub fn thermal_gradient_color(palette: &ThemePalette, t: f32) -> Color32 {
    let clamped = t.clamp(0.0, 1.0);
    if clamped <= 0.55 {
        lerp_color(palette.teal, palette.warm, clamped / 0.55)
    } else {
        lerp_color(palette.warm, palette.hot, (clamped - 0.55) / 0.45)
    }
}

fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let f = t.clamp(0.0, 1.0);
    let lerp = |x: u8, y: u8| -> u8 { (x as f32 + (y as f32 - x as f32) * f).round() as u8 };
    Color32::from_rgb(lerp(a.r(), b.r()), lerp(a.g(), b.g()), lerp(a.b(), b.b()))
}

/// Maps a temperature reading to semantic Calm (< 60°C), Warm (60–79°C), or Hot (>= 80°C) color.
pub fn temp_color(palette: &ThemePalette, temp_c: Option<f32>) -> Color32 {
    match temp_c {
        Some(t) if t.is_finite() && t >= 80.0 => palette.hot,
        Some(t) if t.is_finite() && t >= 60.0 => palette.warm,
        Some(t) if t.is_finite() => palette.teal,
        _ => palette.readonly,
    }
}

/// Maps a [`SafetyState`] to a semantic status color.
pub fn safety_color(palette: &ThemePalette, state: SafetyState) -> Color32 {
    match state {
        SafetyState::Normal => palette.safe,
        SafetyState::ReadOnly => palette.readonly,
        SafetyState::ThermalOverride => palette.hot,
        SafetyState::StaleFallback => palette.warm,
        SafetyState::WakeGrace => palette.calm,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_font_paths_gracefully_fall_back_to_builtin_fonts() {
        let fonts = build_font_definitions_from_paths(
            &[("missing_prop", "/nonexistent/path/SegUIVar.ttf")],
            &[("missing_mono", "/nonexistent/path/CascadiaMono.ttf")],
        );
        assert!(!fonts.font_data.contains_key("missing_prop"));
        assert!(!fonts.font_data.contains_key("missing_mono"));
        assert!(!fonts.families[&FontFamily::Proportional].is_empty());
        assert!(!fonts.families[&FontFamily::Monospace].is_empty());
    }

    #[test]
    fn semantic_temperature_thresholds_match_design_tokens() {
        let p = ThemePalette::dark();
        assert_eq!(temp_color(&p, Some(45.0)), p.teal);
        assert_eq!(temp_color(&p, Some(59.9)), p.teal);
        assert_eq!(temp_color(&p, Some(60.0)), p.warm);
        assert_eq!(temp_color(&p, Some(79.9)), p.warm);
        assert_eq!(temp_color(&p, Some(80.0)), p.hot);
        assert_eq!(temp_color(&p, None), p.readonly);
    }

    #[test]
    fn all_accent_presets_produce_distinct_tokens_in_dark_and_light() {
        for is_dark in [true, false] {
            let cyan = ThemePalette::for_mode_and_accent(is_dark, AccentPreset::CyanSteel);
            let crimson = ThemePalette::for_mode_and_accent(is_dark, AccentPreset::MsiCrimson);
            let emerald = ThemePalette::for_mode_and_accent(is_dark, AccentPreset::Emerald);
            assert_ne!(cyan.accent, crimson.accent);
            assert_ne!(crimson.accent, emerald.accent);
            assert_ne!(cyan.accent, emerald.accent);
        }
    }
}
