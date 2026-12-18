use eframe::egui::{self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Stroke, TextStyle};
use msi_contracts::{SafetyState, ThemeMode};
use std::path::Path;
use std::sync::Arc;

pub const CARD_RADIUS: u8 = 11;
pub const CONTROL_RADIUS: u8 = 10;
pub const PILL_RADIUS: u8 = 8;

/// 3-tier industrial surface hierarchy and semantic color tokens.
#[derive(Debug, Clone, Copy)]
pub struct ThemePalette {
    pub is_dark: bool,
    pub bg_base: Color32,
    pub bg_surface: Color32,
    pub bg_elevated: Color32,
    pub border_subtle: Color32,
    pub border_strong: Color32,
    pub text_primary: Color32,
    pub text_secondary: Color32,
    pub text_muted: Color32,
    pub calm: Color32,
    pub warm: Color32,
    pub hot: Color32,
    pub safe: Color32,
    pub readonly: Color32,
    pub accent: Color32,
    pub accent_soft: Color32,
    pub warning_bg: Color32,
    pub error_bg: Color32,
    pub success_bg: Color32,
    pub grid_line: Color32,
}

impl ThemePalette {
    pub fn dark() -> Self {
        Self {
            is_dark: true,
            bg_base: Color32::from_rgb(13, 17, 23),
            bg_surface: Color32::from_rgb(20, 26, 35),
            bg_elevated: Color32::from_rgb(29, 37, 50),
            border_subtle: Color32::from_rgb(40, 50, 66),
            border_strong: Color32::from_rgb(66, 82, 108),
            text_primary: Color32::from_rgb(235, 240, 248),
            text_secondary: Color32::from_rgb(176, 188, 206),
            text_muted: Color32::from_rgb(122, 136, 158),
            calm: Color32::from_rgb(56, 189, 248),
            warm: Color32::from_rgb(245, 158, 11),
            hot: Color32::from_rgb(244, 92, 92),
            safe: Color32::from_rgb(16, 185, 129),
            readonly: Color32::from_rgb(148, 163, 184),
            accent: Color32::from_rgb(56, 189, 248),
            accent_soft: Color32::from_rgba_unmultiplied(56, 189, 248, 36),
            warning_bg: Color32::from_rgb(58, 42, 18),
            error_bg: Color32::from_rgb(64, 24, 28),
            success_bg: Color32::from_rgb(18, 52, 42),
            grid_line: Color32::from_rgb(32, 41, 56),
        }
    }

    pub fn light() -> Self {
        Self {
            is_dark: false,
            bg_base: Color32::from_rgb(241, 244, 249),
            bg_surface: Color32::from_rgb(252, 253, 255),
            bg_elevated: Color32::from_rgb(231, 237, 245),
            border_subtle: Color32::from_rgb(206, 215, 228),
            border_strong: Color32::from_rgb(162, 176, 196),
            text_primary: Color32::from_rgb(17, 24, 39),
            text_secondary: Color32::from_rgb(55, 65, 81),
            text_muted: Color32::from_rgb(100, 116, 139),
            calm: Color32::from_rgb(2, 132, 199),
            warm: Color32::from_rgb(217, 119, 6),
            hot: Color32::from_rgb(220, 38, 38),
            safe: Color32::from_rgb(5, 150, 105),
            readonly: Color32::from_rgb(100, 116, 139),
            accent: Color32::from_rgb(2, 132, 199),
            accent_soft: Color32::from_rgba_unmultiplied(2, 132, 199, 28),
            warning_bg: Color32::from_rgb(254, 243, 199),
            error_bg: Color32::from_rgb(254, 226, 226),
            success_bg: Color32::from_rgb(209, 250, 229),
            grid_line: Color32::from_rgb(220, 227, 237),
        }
    }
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

/// Returns the palette matching [`ThemeMode`].
pub fn palette_for_mode(ctx: &egui::Context, mode: ThemeMode) -> ThemePalette {
    if resolve_dark_mode(ctx, mode) {
        ThemePalette::dark()
    } else {
        ThemePalette::light()
    }
}

/// Applies the 3-tier industrial visuals and typography spacing to `ctx`.
pub fn apply_theme(ctx: &egui::Context, mode: ThemeMode, reduced_motion: bool) -> ThemePalette {
    let palette = palette_for_mode(ctx, mode);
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
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.2, palette.border_strong);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.2, palette.text_primary);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(CONTROL_RADIUS);

    visuals.widgets.hovered.bg_fill = if palette.is_dark {
        Color32::from_rgb(38, 49, 66)
    } else {
        Color32::from_rgb(219, 228, 240)
    };
    visuals.widgets.hovered.weak_bg_fill = visuals.widgets.hovered.bg_fill;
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
        style.spacing.button_padding = egui::vec2(10.0, 6.0);
        style.spacing.interact_size.y = 26.0;
        style.text_styles.insert(TextStyle::Heading, FontId::proportional(18.0));
        style.text_styles.insert(TextStyle::Body, FontId::proportional(13.5));
        style.text_styles.insert(TextStyle::Button, FontId::proportional(13.0));
        style.text_styles.insert(TextStyle::Small, FontId::proportional(11.5));
        style.text_styles.insert(TextStyle::Monospace, FontId::monospace(13.0));
    });

    palette
}

/// Loads Windows Vietnamese-capable fonts (`SegUIVar.ttf`, `segoeui.ttf`,
/// `CascadiaMono.ttf`, `consola.ttf`) cleanly into [`FontDefinitions`],
/// falling back gracefully to built-in `egui` fonts when absent.
pub fn build_font_definitions() -> FontDefinitions {
    let proportional_candidates = [
        ("win_segoe_ui", r"C:\Windows\Fonts\segoeui.ttf"),
        ("win_segoe_ui_var", r"C:\Windows\Fonts\SegUIVar.ttf"),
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

/// Maps a temperature reading to semantic Calm (< 60°C), Warm (60–79°C), or Hot (>= 80°C) color.
pub fn temp_color(palette: &ThemePalette, temp_c: Option<f32>) -> Color32 {
    match temp_c {
        Some(t) if t.is_finite() && t >= 80.0 => palette.hot,
        Some(t) if t.is_finite() && t >= 60.0 => palette.warm,
        Some(t) if t.is_finite() => palette.calm,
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
        assert_eq!(temp_color(&p, Some(45.0)), p.calm);
        assert_eq!(temp_color(&p, Some(59.9)), p.calm);
        assert_eq!(temp_color(&p, Some(60.0)), p.warm);
        assert_eq!(temp_color(&p, Some(79.9)), p.warm);
        assert_eq!(temp_color(&p, Some(80.0)), p.hot);
        assert_eq!(temp_color(&p, None), p.readonly);
    }
}
