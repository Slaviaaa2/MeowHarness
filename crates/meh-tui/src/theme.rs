use meh_core::{theme::hsl_to_rgb, RgbColor, ThemeConfig, ThemePalette, ThemePreset};
use ratatui::style::Color;

/// Ratatui color wrapper converted from `meh_core::ThemePalette`.
#[derive(Debug, Clone, Copy)]
pub struct UiPalette {
    pub accent: Color,
    pub accent_soft: Color,
    pub accent_glow: Color,
    pub border: Color,
    pub border_focused: Color,
    pub text_primary: Color,
    pub text_muted: Color,
    pub success: Color,
    pub warning: Color,
    pub error: Color,
    pub surface: Color,
    pub code_bg: Color,
    pub recovery_bg: Color,
}

impl From<ThemePalette> for UiPalette {
    fn from(p: ThemePalette) -> Self {
        let c = |rgb: RgbColor| Color::Rgb(rgb.r, rgb.g, rgb.b);
        Self {
            accent: c(p.accent),
            accent_soft: c(p.accent_soft),
            accent_glow: c(p.accent_glow),
            border: c(p.border),
            border_focused: c(p.border_focused),
            text_primary: c(p.text_primary),
            text_muted: c(p.text_muted),
            success: c(p.success),
            warning: c(p.warning),
            error: c(p.error),
            surface: c(shade(p.recovery_bg, 0.55)),
            code_bg: c(p.recovery_bg),
            recovery_bg: c(p.recovery_bg),
        }
    }
}

impl UiPalette {
    pub fn for_config(config: &ThemeConfig, light_terminal: bool) -> Self {
        let mut palette = config.to_palette();
        let hue = f32::from(config.hue % 360);
        let saturation = f32::from(config.saturation.min(100)) / 100.0;
        let lightness = f32::from(config.lightness.min(100)) / 100.0;
        let contrast = f32::from(config.contrast_boost.min(50)) / 100.0;
        let tint = |s: f32, l| hsl_to_rgb(hue, s.clamp(0.0, 1.0), l);
        let (surface, code_bg) = if light_terminal {
            let lightness = 0.21 + lightness * 0.30 - contrast * 0.10;
            palette.accent = tint(saturation, lightness);
            palette.accent_soft = tint(saturation * 0.70, lightness * 0.87);
            palette.accent_glow = tint(saturation + contrast, lightness * 0.75);
            palette.border = tint(saturation * 0.55, 0.70);
            palette.border_focused = tint(saturation + contrast, lightness);
            palette.text_primary = tint(0.20, 0.13);
            palette.text_muted = tint(0.19, 0.35);
            palette.success = shade(palette.success, 0.46);
            palette.warning = shade(palette.warning, 0.46);
            palette.error = shade(palette.error, 0.55);
            palette.recovery_bg = tint(saturation * 0.70, 0.90);
            (tint(saturation * 0.40, 0.97), tint(saturation * 0.40, 0.94))
        } else {
            (tint(saturation * 0.25, 0.11), tint(saturation * 0.40, 0.16))
        };
        let mut ui = Self::from(palette);
        ui.surface = Color::Rgb(surface.r, surface.g, surface.b);
        ui.code_bg = Color::Rgb(code_bg.r, code_bg.g, code_bg.b);
        ui
    }
}

fn shade(color: RgbColor, scale: f32) -> RgbColor {
    let channel = |channel: u8| (f32::from(channel) * scale).round() as u8;
    RgbColor::new(channel(color.r), channel(color.g), channel(color.b))
}

pub(crate) const PRESETS: [ThemePreset; 4] = [
    ThemePreset::SakuraBlush,
    ThemePreset::RoseQuartz,
    ThemePreset::PeachMilk,
    ThemePreset::MidnightSakura,
];

pub(crate) fn preset_name(preset: ThemePreset) -> &'static str {
    match preset {
        ThemePreset::SakuraBlush => "Sakura Blush",
        ThemePreset::RoseQuartz => "Rose Quartz",
        ThemePreset::PeachMilk => "Peach Milk",
        ThemePreset::MidnightSakura => "Midnight Sakura",
        ThemePreset::Custom => "Custom",
    }
}

pub(crate) fn light_background(colorfgbg: &str) -> bool {
    let Some(color) = colorfgbg
        .rsplit(';')
        .next()
        .and_then(|v| v.parse::<u8>().ok())
    else {
        return false;
    };
    match color {
        7 | 11 | 14 | 15 => true,
        16..=231 => {
            let index = u16::from(color - 16);
            let channel = |level: u16| if level == 0 { 0 } else { 55 + level * 40 };
            let (red, green, blue) = (
                channel(index / 36),
                channel(index / 6 % 6),
                channel(index % 6),
            );
            30 * red + 59 * green + 11 * blue >= 16_000
        }
        248..=255 => true,
        _ => false,
    }
}

/// Interactive slider state for `/theme`.
#[derive(Debug, Clone)]
pub struct ThemeSliderState {
    pub config: ThemeConfig,
    pub selected_slider: usize,
}

impl ThemeSliderState {
    pub fn new(config: ThemeConfig) -> Self {
        Self {
            config,
            selected_slider: 0,
        }
    }

    pub fn select_next(&mut self) {
        self.selected_slider = (self.selected_slider + 1) % 4;
    }

    pub fn select_prev(&mut self) {
        self.selected_slider = (self.selected_slider + 3) % 4;
    }

    pub fn adjust(&mut self, delta: i16) {
        let delta = i32::from(delta);
        let changed = match self.selected_slider {
            0 => {
                let next = (i32::from(self.config.hue) + delta).clamp(0, 360) as u16;
                std::mem::replace(&mut self.config.hue, next) != next
            }
            1 => {
                let next = (i32::from(self.config.saturation) + delta).clamp(0, 100) as u8;
                std::mem::replace(&mut self.config.saturation, next) != next
            }
            2 => {
                let next = (i32::from(self.config.lightness) + delta).clamp(0, 100) as u8;
                std::mem::replace(&mut self.config.lightness, next) != next
            }
            _ => {
                let next = (i32::from(self.config.contrast_boost) + delta).clamp(0, 50) as u8;
                std::mem::replace(&mut self.config.contrast_boost, next) != next
            }
        };
        if changed {
            self.config.preset = ThemePreset::Custom;
        }
    }

    pub fn apply_preset(&mut self, preset: ThemePreset) {
        self.config = ThemeConfig::from_preset(preset);
    }

    /// Render a slider bar of `width` cells.
    pub fn render_bar(value: u16, max: u16, width: usize) -> String {
        if width < 3 || max == 0 {
            return String::new();
        }
        let pos = (usize::from(value.min(max)) * (width - 1)) / usize::from(max);
        (0..width)
            .map(|i| {
                if i == pos {
                    '●'
                } else if i < pos {
                    '━'
                } else {
                    '─'
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slider_changes_hue_and_renders_bar() {
        let mut state = ThemeSliderState::new(ThemeConfig::default());
        let initial_hue = state.config.hue;
        state.adjust(-10);
        assert_eq!(state.config.hue, initial_hue - 10);
        assert_eq!(state.config.preset, ThemePreset::Custom);
        let bar = ThemeSliderState::render_bar(50, 100, 11);
        assert_eq!(bar.chars().count(), 11);
        assert!(bar.contains('●'));
    }

    #[test]
    fn light_terminal_uses_a_distinct_palette() {
        let config = ThemeConfig::default();
        let dark = UiPalette::for_config(&config, light_background("15;0"));
        let light = UiPalette::for_config(&config, light_background("0;15"));
        assert_eq!(dark.accent, UiPalette::from(config.to_palette()).accent);
        assert_ne!(light.surface, dark.surface);
        assert_ne!(light.text_primary, dark.text_primary);
        assert!(light_background("0;231"));
        assert!(!light_background("0;232"));
        assert!(!light_background("unknown"));
    }
}
