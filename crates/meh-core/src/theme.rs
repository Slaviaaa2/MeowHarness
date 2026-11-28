use serde::{Deserialize, Serialize};

/// 24-bit RGB color independent of any TUI crate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RgbColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl RgbColor {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }
}

/// Named color presets (default is `SakuraBlush` / 薄ピンク).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemePreset {
    SakuraBlush,
    RoseQuartz,
    PeachMilk,
    MidnightSakura,
    Custom,
}

/// Persistent theme configuration adjusted by `/theme` slider bars.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeConfig {
    pub preset: ThemePreset,
    /// Hue in degrees: `0..=360` (default `342` = Sakura Blush pink).
    pub hue: u16,
    /// Saturation percentage: `0..=100` (default `68`).
    pub saturation: u8,
    /// Lightness percentage: `0..=100` (default `78`).
    pub lightness: u8,
    /// Contrast boost percentage: `0..=50` (default `10`).
    pub contrast_boost: u8,
}

impl Default for ThemeConfig {
    fn default() -> Self {
        Self::from_preset(ThemePreset::SakuraBlush)
    }
}

impl ThemeConfig {
    pub fn from_preset(preset: ThemePreset) -> Self {
        match preset {
            ThemePreset::SakuraBlush => Self {
                preset,
                hue: 342,
                saturation: 68,
                lightness: 78,
                contrast_boost: 10,
            },
            ThemePreset::RoseQuartz => Self {
                preset,
                hue: 350,
                saturation: 56,
                lightness: 74,
                contrast_boost: 12,
            },
            ThemePreset::PeachMilk => Self {
                preset,
                hue: 14,
                saturation: 72,
                lightness: 80,
                contrast_boost: 10,
            },
            ThemePreset::MidnightSakura => Self {
                preset,
                hue: 332,
                saturation: 78,
                lightness: 68,
                contrast_boost: 22,
            },
            ThemePreset::Custom => Self {
                preset,
                hue: 342,
                saturation: 68,
                lightness: 78,
                contrast_boost: 10,
            },
        }
    }

    /// Derive a full semantic palette from the current HSL slider values.
    pub fn to_palette(&self) -> ThemePalette {
        let h = (self.hue % 360) as f32;
        let s = (self.saturation.min(100) as f32) / 100.0;
        let l = (self.lightness.min(100) as f32) / 100.0;
        let boost = (self.contrast_boost.min(50) as f32) / 100.0;

        ThemePalette {
            accent: hsl_to_rgb(h, s, l),
            accent_soft: hsl_to_rgb(h, (s * 0.85).min(1.0), (l + 0.10).min(0.94)),
            accent_glow: hsl_to_rgb(h, (s + boost).min(1.0), (l + 0.14).min(0.97)),
            border: hsl_to_rgb(h, (s * 0.45).min(1.0), (l * 0.55).max(0.28)),
            border_focused: hsl_to_rgb(h, (s + boost * 0.5).min(1.0), l),
            text_primary: RgbColor::new(248, 238, 242),
            text_muted: RgbColor::new(169, 143, 153),
            success: RgbColor::new(156, 229, 180),
            warning: RgbColor::new(249, 213, 139),
            error: RgbColor::new(245, 143, 163),
            recovery_bg: hsl_to_rgb(h, (s * 0.55).min(1.0), 0.20),
        }
    }
}

/// Concrete RGB palette consumed by `meh-tui` widgets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemePalette {
    pub accent: RgbColor,
    pub accent_soft: RgbColor,
    pub accent_glow: RgbColor,
    pub border: RgbColor,
    pub border_focused: RgbColor,
    pub text_primary: RgbColor,
    pub text_muted: RgbColor,
    pub success: RgbColor,
    pub warning: RgbColor,
    pub error: RgbColor,
    pub recovery_bg: RgbColor,
}

/// Convert HSL (`h` in 0..360, `s` in 0..1, `l` in 0..1) to 8-bit RGB.
pub fn hsl_to_rgb(h: f32, s: f32, l: f32) -> RgbColor {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - (((h / 60.0) % 2.0) - 1.0).abs());
    let m = l - c / 2.0;

    let (r1, g1, b1) = match h as u16 {
        0..=59 => (c, x, 0.0),
        60..=119 => (x, c, 0.0),
        120..=179 => (0.0, c, x),
        180..=239 => (0.0, x, c),
        240..=299 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };

    let to_u8 = |v: f32| ((v + m).clamp(0.0, 1.0) * 255.0).round() as u8;
    RgbColor::new(to_u8(r1), to_u8(g1), to_u8(b1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_theme_is_soft_pink() {
        let cfg = ThemeConfig::default();
        assert_eq!(cfg.preset, ThemePreset::SakuraBlush);
        let palette = cfg.to_palette();
        // Pink should have red channel higher than green and blue, with warm soft luminance
        assert!(palette.accent.r > palette.accent.g);
        assert!(palette.accent.b > palette.accent.g);
        assert!(palette.accent.r >= 220);
    }

    #[test]
    fn slider_adjustment_changes_palette() {
        let mut cfg = ThemeConfig::default();
        let pink = cfg.to_palette();
        cfg.hue = 200; // sky blue
        cfg.preset = ThemePreset::Custom;
        let blue = cfg.to_palette();
        assert_ne!(pink.accent, blue.accent);
        assert!(blue.accent.b > blue.accent.r);
    }
}
