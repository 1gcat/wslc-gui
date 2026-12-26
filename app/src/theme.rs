use cpui::{Appearance, BaseColor, Color, Theme, Ui};
use wslc_core::ThemeMode;

/// Brand accent: Precision Cyan (dark mode).
pub const ACCENT_DARK: Color = Color::hex(0x0EA5E9);
/// Brand accent: Precision Cyan (light mode).
pub const ACCENT_LIGHT: Color = Color::hex(0x0284C7);

/// Semantic palette shared across status dots, badges, charts, and resource cards.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SemanticColors {
    pub cyan: Color,
    pub emerald: Color,
    pub amber: Color,
    pub rose: Color,
    pub indigo: Color,
    pub violet: Color,
    pub slate_muted: Color,
}

impl SemanticColors {
    /// Palette tuned for the Arctic Slate & Precision Cyan visual language.
    #[must_use]
    pub const fn palette() -> Self {
        Self {
            cyan: ACCENT_DARK,
            emerald: Color::hex(0x10B981),
            amber: Color::hex(0xF59E0B),
            rose: Color::hex(0xEF4444),
            indigo: Color::hex(0x6366F1),
            violet: Color::hex(0x8B5CF6),
            slate_muted: Color::hex(0x64748B),
        }
    }

    /// Subtle pill background derived from a semantic foreground hue.
    #[must_use]
    pub fn pill_bg(hue: Color, is_dark: bool) -> Color {
        if is_dark {
            hue.alpha(0.20)
        } else {
            hue.alpha(0.14)
        }
    }

    /// High-contrast pill label color derived from a semantic hue.
    #[must_use]
    pub fn pill_fg(hue: Color, is_dark: bool) -> Color {
        if is_dark {
            hue.mix(Color::hex(0xFFFFFF), 0.25)
        } else {
            hue.mix(Color::hex(0x0F172A), 0.30)
        }
    }
}

/// Builds the Arctic Slate + Precision Cyan light and dark `cpui::Theme` pair.
#[must_use]
pub fn build_themes(compact: bool) -> (Theme, Theme) {
    let semantic = SemanticColors::palette();

    let mut light = Theme {
        success: semantic.emerald,
        warning: semantic.amber,
        danger: semantic.rose,
        danger_hover: semantic.rose.mix(Color::hex(0x000000), 0.14),
        danger_active: semantic.rose.mix(Color::hex(0x000000), 0.28),
        danger_foreground: Color::hex(0xFFFFFF),
        ..Theme::light()
            .with_base_color(BaseColor::Slate)
            .with_accent(ACCENT_LIGHT)
    };

    let mut dark = Theme {
        success: semantic.emerald,
        warning: semantic.amber,
        danger: semantic.rose,
        danger_hover: semantic.rose.mix(Color::hex(0xFFFFFF), 0.14),
        danger_active: semantic.rose.mix(Color::hex(0x000000), 0.16),
        danger_foreground: Color::hex(0x0F172A),
        ..Theme::dark()
            .with_base_color(BaseColor::Slate)
            .with_accent(ACCENT_DARK)
    };

    if compact {
        light = light.compact();
        dark = dark.compact();
    }

    (light, dark)
}

/// Maps persisted [`ThemeMode`] directly to `cpui::Appearance`.
#[must_use]
pub const fn theme_mode_to_appearance(mode: ThemeMode) -> Appearance {
    match mode {
        ThemeMode::System => Appearance::System,
        ThemeMode::Light => Appearance::Light,
        ThemeMode::Dark => Appearance::Dark,
    }
}

/// Applies the Arctic Slate & Precision Cyan themes and appearance mode immediately.
pub fn apply_theme(ui: &mut Ui<'_>, mode: ThemeMode, compact: bool) {
    apply_theme_with_motion(ui, mode, compact, true);
}

/// Applies themes with explicit control over theme transition motion (disabled in headless tests).
pub fn apply_theme_with_motion(ui: &mut Ui<'_>, mode: ThemeMode, compact: bool, motion: bool) {
    let (mut light, mut dark) = build_themes(compact);
    if !motion {
        light.motion = 0.0;
        dark.motion = 0.0;
    }
    ui.set_themes(light, dark);
    ui.set_appearance(theme_mode_to_appearance(mode));
}
