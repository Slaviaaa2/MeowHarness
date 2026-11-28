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

    /// Uppercase `#RRGGBB` representation.
    pub fn to_hex(self) -> String {
        format!("#{:02X}{:02X}{:02X}", self.r, self.g, self.b)
    }
}

/// Parse `#RRGGBB` or `RRGGBB` (exactly six hex digits, case-insensitive).
pub fn parse_hex_rgb(s: &str) -> Option<RgbColor> {
    let hex = s.trim();
    let hex = hex.strip_prefix('#').unwrap_or(hex);
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let channel = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
    Some(RgbColor::new(channel(0)?, channel(2)?, channel(4)?))
}

fn normalize_key(raw: &str) -> String {
    raw.trim().to_ascii_lowercase().replace([' ', '-'], "_")
}

/// Declares a simple style enum with `ALL`, `parse` and `label` helpers.
macro_rules! style_enum {
    (
        $(#[$meta:meta])*
        $name:ident { $( $(#[$vmeta:meta])* $variant:ident => $label:literal ),+ $(,)? }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            $( $(#[$vmeta])* $variant ),+
        }

        impl $name {
            /// Every variant in display order.
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];

            /// Case-insensitive parse of the snake_case label (`-` and spaces accepted).
            pub fn parse(raw: &str) -> Option<Self> {
                let key = normalize_key(raw);
                Self::ALL.iter().copied().find(|value| value.label() == key)
            }

            /// Lowercase snake_case label (also the serialized form).
            pub fn label(self) -> &'static str {
                match self {
                    $(Self::$variant => $label),+
                }
            }
        }
    };
}

style_enum! {
    /// Light/dark appearance; `Auto` follows the terminal background (`COLORFGBG`).
    ThemeAppearance {
        #[default]
        Auto => "auto",
        Dark => "dark",
        Light => "light",
    }
}

style_enum! {
    /// Border drawing style for panels, the composer, and modals.
    BorderStyle {
        #[default]
        Rounded => "rounded",
        Plain => "plain",
        Double => "double",
        Thick => "thick",
        Minimal => "minimal",
    }
}

style_enum! {
    /// Vertical spacing between timeline entries.
    UiDensity {
        Compact => "compact",
        #[default]
        Comfortable => "comfortable",
        Spacious => "spacious",
    }
}

style_enum! {
    /// Top bar size: `Full` (2 rows), `Minimal` (1 row) or `Hidden`.
    HeaderStyle {
        #[default]
        Full => "full",
        Minimal => "minimal",
        Hidden => "hidden",
    }
}

style_enum! {
    /// Activity spinner animation.
    SpinnerStyle {
        #[default]
        Braille => "braille",
        Dots => "dots",
        Sakura => "sakura",
        Cat => "cat",
        Minimal => "minimal",
    }
}

impl SpinnerStyle {
    /// Animation frames for this spinner.
    pub fn frames(self) -> &'static [&'static str] {
        match self {
            Self::Braille => &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"],
            Self::Dots => &["·  ", "·· ", "···", " ··", "  ·", "   "],
            Self::Sakura => &["✿", "❀", "✾", "❁"],
            Self::Cat => &["=^･ω･^=", "=^･ｪ･^=", "=^‥^=", "=^･ω･^="],
            Self::Minimal => &["-", "\\", "|", "/"],
        }
    }
}

/// Named color presets (default is `SakuraBlush` / 薄ピンク).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemePreset {
    #[default]
    SakuraBlush,
    RoseQuartz,
    PeachMilk,
    MidnightSakura,
    MatchaCream,
    LavenderMist,
    OceanBreeze,
    AmberWarm,
    Monochrome,
    Custom,
}

impl ThemePreset {
    const NAMED: &'static [Self] = &[
        Self::SakuraBlush,
        Self::RoseQuartz,
        Self::PeachMilk,
        Self::MidnightSakura,
        Self::MatchaCream,
        Self::LavenderMist,
        Self::OceanBreeze,
        Self::AmberWarm,
        Self::Monochrome,
    ];

    /// All named presets (everything except `Custom`) in display order.
    pub const fn all_named() -> &'static [Self] {
        Self::NAMED
    }

    /// Human-readable name, e.g. `Sakura Blush`.
    pub fn label(self) -> &'static str {
        match self {
            Self::SakuraBlush => "Sakura Blush",
            Self::RoseQuartz => "Rose Quartz",
            Self::PeachMilk => "Peach Milk",
            Self::MidnightSakura => "Midnight Sakura",
            Self::MatchaCream => "Matcha Cream",
            Self::LavenderMist => "Lavender Mist",
            Self::OceanBreeze => "Ocean Breeze",
            Self::AmberWarm => "Amber Warm",
            Self::Monochrome => "Monochrome",
            Self::Custom => "Custom",
        }
    }

    /// Kebab-case identifier used by `/theme <preset>`, e.g. `sakura-blush`.
    pub fn slug(self) -> &'static str {
        match self {
            Self::SakuraBlush => "sakura-blush",
            Self::RoseQuartz => "rose-quartz",
            Self::PeachMilk => "peach-milk",
            Self::MidnightSakura => "midnight-sakura",
            Self::MatchaCream => "matcha-cream",
            Self::LavenderMist => "lavender-mist",
            Self::OceanBreeze => "ocean-breeze",
            Self::AmberWarm => "amber-warm",
            Self::Monochrome => "monochrome",
            Self::Custom => "custom",
        }
    }

    /// Short alias accepted in addition to the slug and snake_case name.
    fn alias(self) -> &'static str {
        match self {
            Self::SakuraBlush => "sakura",
            Self::RoseQuartz => "rose",
            Self::PeachMilk => "peach",
            Self::MidnightSakura => "midnight",
            Self::MatchaCream => "matcha",
            Self::LavenderMist => "lavender",
            Self::OceanBreeze => "ocean",
            Self::AmberWarm => "amber",
            Self::Monochrome => "mono",
            Self::Custom => "custom",
        }
    }

    /// Case-insensitive parse of a slug, snake_case name, label, or short alias.
    pub fn parse(raw: &str) -> Option<Self> {
        let key = normalize_key(raw);
        Self::NAMED
            .iter()
            .chain(std::iter::once(&Self::Custom))
            .copied()
            .find(|preset| {
                normalize_key(preset.slug()) == key
                    || normalize_key(preset.label()) == key
                    || preset.alias() == key
            })
    }
}

fn default_prompt_symbol() -> String {
    "❯".into()
}
fn default_user_label() -> String {
    "You".into()
}
fn default_assistant_label() -> String {
    "Meow".into()
}

/// Maximum characters in `prompt_symbol`.
pub const MAX_PROMPT_SYMBOL_CHARS: usize = 8;
/// Maximum characters in `user_label` / `assistant_label`.
pub const MAX_LABEL_CHARS: usize = 24;

/// Persistent theme configuration adjusted by `/theme` and the `update_ui_style` tool.
///
/// Every field has a serde default so older `config.toml` files keep loading.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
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
    pub appearance: ThemeAppearance,
    pub border_style: BorderStyle,
    pub density: UiDensity,
    pub header_style: HeaderStyle,
    pub spinner_style: SpinnerStyle,
    /// Composer prompt symbol (1..=8 characters, default `❯`).
    pub prompt_symbol: String,
    /// Timeline label for user turns (default `You`).
    pub user_label: String,
    /// Timeline label for assistant turns (default `Meow`).
    pub assistant_label: String,
    pub show_footer_hints: bool,
    pub show_timestamps: bool,
    pub show_token_bar: bool,
    /// Optional `#RRGGBB` overrides applied on top of the HSL-derived palette.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accent_hex: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub surface_hex: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_hex: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub muted_hex: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub border_hex: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub success_hex: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning_hex: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_hex: Option<String>,
}

impl Default for ThemeConfig {
    fn default() -> Self {
        Self::from_preset(ThemePreset::SakuraBlush)
    }
}

/// HSL slider values for one preset.
const fn preset_hsl(preset: ThemePreset) -> (u16, u8, u8, u8) {
    match preset {
        ThemePreset::SakuraBlush | ThemePreset::Custom => (342, 68, 78, 10),
        ThemePreset::RoseQuartz => (350, 56, 74, 12),
        ThemePreset::PeachMilk => (14, 72, 80, 10),
        ThemePreset::MidnightSakura => (332, 78, 68, 22),
        ThemePreset::MatchaCream => (100, 42, 70, 12),
        ThemePreset::LavenderMist => (265, 58, 78, 10),
        ThemePreset::OceanBreeze => (195, 64, 70, 14),
        ThemePreset::AmberWarm => (35, 86, 66, 14),
        ThemePreset::Monochrome => (0, 4, 80, 18),
    }
}

impl ThemeConfig {
    /// Every field accepted by [`ThemeConfig::set_field`] / [`ThemeConfig::get_field`].
    pub const FIELD_NAMES: &'static [&'static str] = &[
        "preset",
        "hue",
        "saturation",
        "lightness",
        "contrast_boost",
        "appearance",
        "border_style",
        "density",
        "header_style",
        "spinner_style",
        "prompt_symbol",
        "user_label",
        "assistant_label",
        "show_footer_hints",
        "show_timestamps",
        "show_token_bar",
        "accent_hex",
        "surface_hex",
        "text_hex",
        "muted_hex",
        "border_hex",
        "success_hex",
        "warning_hex",
        "error_hex",
    ];

    /// Hex override fields (subset of [`ThemeConfig::FIELD_NAMES`]).
    pub const HEX_FIELDS: &'static [&'static str] = &[
        "accent_hex",
        "surface_hex",
        "text_hex",
        "muted_hex",
        "border_hex",
        "success_hex",
        "warning_hex",
        "error_hex",
    ];

    /// A preset's colors with default style settings.
    pub fn from_preset(preset: ThemePreset) -> Self {
        let (hue, saturation, lightness, contrast_boost) = preset_hsl(preset);
        Self {
            preset,
            hue,
            saturation,
            lightness,
            contrast_boost,
            appearance: ThemeAppearance::default(),
            border_style: BorderStyle::default(),
            density: UiDensity::default(),
            header_style: HeaderStyle::default(),
            spinner_style: SpinnerStyle::default(),
            prompt_symbol: default_prompt_symbol(),
            user_label: default_user_label(),
            assistant_label: default_assistant_label(),
            show_footer_hints: true,
            show_timestamps: false,
            show_token_bar: true,
            accent_hex: None,
            surface_hex: None,
            text_hex: None,
            muted_hex: None,
            border_hex: None,
            success_hex: None,
            warning_hex: None,
            error_hex: None,
        }
    }

    /// Switch to a preset's HSL values while keeping style and hex settings.
    pub fn apply_preset_colors(&mut self, preset: ThemePreset) {
        let (hue, saturation, lightness, contrast_boost) = preset_hsl(preset);
        self.preset = preset;
        self.hue = hue;
        self.saturation = saturation;
        self.lightness = lightness;
        self.contrast_boost = contrast_boost;
    }

    fn hex_slot(&mut self, field: &str) -> Option<&mut Option<String>> {
        Some(match field {
            "accent_hex" => &mut self.accent_hex,
            "surface_hex" => &mut self.surface_hex,
            "text_hex" => &mut self.text_hex,
            "muted_hex" => &mut self.muted_hex,
            "border_hex" => &mut self.border_hex,
            "success_hex" => &mut self.success_hex,
            "warning_hex" => &mut self.warning_hex,
            "error_hex" => &mut self.error_hex,
            _ => return None,
        })
    }

    /// Validate and set one field from its string form.
    ///
    /// Field names are case-insensitive and accept `-` for `_`. Changing an HSL slider marks the
    /// preset `Custom`; setting `preset` applies its colors but keeps style and hex settings.
    pub fn set_field(&mut self, field: &str, value: &str) -> Result<(), String> {
        let key = normalize_key(field);
        let raw = value.trim();
        fn number<T: std::str::FromStr>(field: &str, raw: &str, max: u16) -> Result<T, String> {
            match raw.parse::<u16>() {
                Ok(v) if v <= max => raw
                    .parse::<T>()
                    .map_err(|_| format!("{field}: expected 0..={max}")),
                _ => Err(format!(
                    "{field}: expected an integer in 0..={max}, got '{raw}'"
                )),
            }
        }
        fn choice<T: Copy>(
            field: &str,
            raw: &str,
            parse: fn(&str) -> Option<T>,
            all: &[T],
            label: fn(T) -> &'static str,
        ) -> Result<T, String> {
            parse(raw).ok_or_else(|| {
                let allowed: Vec<_> = all.iter().map(|v| label(*v)).collect();
                format!(
                    "{field}: unknown value '{raw}' (allowed: {})",
                    allowed.join(", ")
                )
            })
        }
        fn boolean(field: &str, raw: &str) -> Result<bool, String> {
            match raw.to_ascii_lowercase().as_str() {
                "true" | "on" | "yes" | "1" => Ok(true),
                "false" | "off" | "no" | "0" => Ok(false),
                _ => Err(format!("{field}: expected true or false, got '{raw}'")),
            }
        }
        fn label_text(field: &str, raw: &str, max: usize) -> Result<String, String> {
            if raw.is_empty() {
                return Err(format!("{field}: must not be empty"));
            }
            if raw.chars().count() > max {
                return Err(format!("{field}: must be at most {max} characters"));
            }
            if raw.chars().any(char::is_control) {
                return Err(format!("{field}: control characters are not allowed"));
            }
            Ok(raw.to_string())
        }

        let slider_changed = |changed: bool, cfg: &mut Self| {
            if changed {
                cfg.preset = ThemePreset::Custom;
            }
        };
        match key.as_str() {
            "preset" => {
                let preset = ThemePreset::parse(raw).ok_or_else(|| {
                    let names: Vec<_> = ThemePreset::all_named().iter().map(|p| p.slug()).collect();
                    format!(
                        "preset: unknown preset '{raw}' (allowed: {})",
                        names.join(", ")
                    )
                })?;
                if preset == ThemePreset::Custom {
                    self.preset = ThemePreset::Custom;
                } else {
                    self.apply_preset_colors(preset);
                }
            }
            "hue" => {
                let v: u16 = number("hue", raw, 360)?;
                let changed = std::mem::replace(&mut self.hue, v) != v;
                slider_changed(changed, self);
            }
            "saturation" => {
                let v: u8 = number("saturation", raw, 100)?;
                let changed = std::mem::replace(&mut self.saturation, v) != v;
                slider_changed(changed, self);
            }
            "lightness" => {
                let v: u8 = number("lightness", raw, 100)?;
                let changed = std::mem::replace(&mut self.lightness, v) != v;
                slider_changed(changed, self);
            }
            "contrast_boost" | "contrast" => {
                let v: u8 = number("contrast_boost", raw, 50)?;
                let changed = std::mem::replace(&mut self.contrast_boost, v) != v;
                slider_changed(changed, self);
            }
            "appearance" => {
                self.appearance = choice(
                    "appearance",
                    raw,
                    ThemeAppearance::parse,
                    ThemeAppearance::ALL,
                    ThemeAppearance::label,
                )?
            }
            "border_style" | "border" => {
                self.border_style = choice(
                    "border_style",
                    raw,
                    BorderStyle::parse,
                    BorderStyle::ALL,
                    BorderStyle::label,
                )?
            }
            "density" => {
                self.density = choice(
                    "density",
                    raw,
                    UiDensity::parse,
                    UiDensity::ALL,
                    UiDensity::label,
                )?
            }
            "header_style" | "header" => {
                self.header_style = choice(
                    "header_style",
                    raw,
                    HeaderStyle::parse,
                    HeaderStyle::ALL,
                    HeaderStyle::label,
                )?
            }
            "spinner_style" | "spinner" => {
                self.spinner_style = choice(
                    "spinner_style",
                    raw,
                    SpinnerStyle::parse,
                    SpinnerStyle::ALL,
                    SpinnerStyle::label,
                )?
            }
            "prompt_symbol" => {
                self.prompt_symbol = label_text("prompt_symbol", raw, MAX_PROMPT_SYMBOL_CHARS)?
            }
            "user_label" => self.user_label = label_text("user_label", raw, MAX_LABEL_CHARS)?,
            "assistant_label" => {
                self.assistant_label = label_text("assistant_label", raw, MAX_LABEL_CHARS)?
            }
            "show_footer_hints" => self.show_footer_hints = boolean("show_footer_hints", raw)?,
            "show_timestamps" => self.show_timestamps = boolean("show_timestamps", raw)?,
            "show_token_bar" => self.show_token_bar = boolean("show_token_bar", raw)?,
            other => {
                let Some(slot) = self.hex_slot(other) else {
                    return Err(format!(
                        "unknown theme field '{field}' (valid: {})",
                        Self::FIELD_NAMES.join(", ")
                    ));
                };
                if raw.is_empty()
                    || raw.eq_ignore_ascii_case("none")
                    || raw.eq_ignore_ascii_case("default")
                {
                    *slot = None;
                } else {
                    let color = parse_hex_rgb(raw).ok_or_else(|| {
                        format!("{other}: invalid color '{raw}' (expected #RRGGBB)")
                    })?;
                    *slot = Some(color.to_hex());
                }
            }
        }
        Ok(())
    }

    /// String form of one field (`none` for an unset hex override).
    pub fn get_field(&self, field: &str) -> Option<String> {
        let key = normalize_key(field);
        let hex = |v: &Option<String>| v.clone().unwrap_or_else(|| "none".into());
        Some(match key.as_str() {
            "preset" => self.preset.slug().into(),
            "hue" => self.hue.to_string(),
            "saturation" => self.saturation.to_string(),
            "lightness" => self.lightness.to_string(),
            "contrast_boost" | "contrast" => self.contrast_boost.to_string(),
            "appearance" => self.appearance.label().into(),
            "border_style" | "border" => self.border_style.label().into(),
            "density" => self.density.label().into(),
            "header_style" | "header" => self.header_style.label().into(),
            "spinner_style" | "spinner" => self.spinner_style.label().into(),
            "prompt_symbol" => self.prompt_symbol.clone(),
            "user_label" => self.user_label.clone(),
            "assistant_label" => self.assistant_label.clone(),
            "show_footer_hints" => self.show_footer_hints.to_string(),
            "show_timestamps" => self.show_timestamps.to_string(),
            "show_token_bar" => self.show_token_bar.to_string(),
            "accent_hex" => hex(&self.accent_hex),
            "surface_hex" => hex(&self.surface_hex),
            "text_hex" => hex(&self.text_hex),
            "muted_hex" => hex(&self.muted_hex),
            "border_hex" => hex(&self.border_hex),
            "success_hex" => hex(&self.success_hex),
            "warning_hex" => hex(&self.warning_hex),
            "error_hex" => hex(&self.error_hex),
            _ => return None,
        })
    }

    /// Clamp numeric ranges, restore invalid labels to defaults, and drop invalid hex overrides.
    pub fn normalized(mut self) -> Self {
        self.hue = self.hue.min(360);
        self.saturation = self.saturation.min(100);
        self.lightness = self.lightness.min(100);
        self.contrast_boost = self.contrast_boost.min(50);
        let valid = |s: &str, max: usize| {
            let s = s.trim();
            !s.is_empty() && s.chars().count() <= max && !s.chars().any(char::is_control)
        };
        if !valid(&self.prompt_symbol, MAX_PROMPT_SYMBOL_CHARS) {
            self.prompt_symbol = default_prompt_symbol();
        }
        if !valid(&self.user_label, MAX_LABEL_CHARS) {
            self.user_label = default_user_label();
        }
        if !valid(&self.assistant_label, MAX_LABEL_CHARS) {
            self.assistant_label = default_assistant_label();
        }
        for field in Self::HEX_FIELDS {
            if let Some(slot) = self.hex_slot(field) {
                *slot = slot
                    .as_deref()
                    .and_then(parse_hex_rgb)
                    .map(RgbColor::to_hex);
            }
        }
        self
    }

    /// Validation problems as `field: message` strings (empty when valid).
    pub fn validation_issues(&self) -> Vec<String> {
        let mut issues = Vec::new();
        let count = self.prompt_symbol.trim().chars().count();
        if count == 0 || count > MAX_PROMPT_SYMBOL_CHARS {
            issues.push(format!(
                "theme.prompt_symbol: must be 1..={MAX_PROMPT_SYMBOL_CHARS} characters"
            ));
        }
        for field in Self::HEX_FIELDS {
            if let Some(Some(raw)) = self.clone().hex_slot(field).map(|slot| slot.clone()) {
                if parse_hex_rgb(&raw).is_none() {
                    issues.push(format!(
                        "theme.{field}: invalid color '{raw}' (expected #RRGGBB)"
                    ));
                }
            }
        }
        issues
    }

    /// Derive a full semantic palette from the HSL slider values plus any hex overrides.
    pub fn to_palette(&self) -> ThemePalette {
        let h = (self.hue % 360) as f32;
        let s = (self.saturation.min(100) as f32) / 100.0;
        let l = (self.lightness.min(100) as f32) / 100.0;
        let boost = (self.contrast_boost.min(50) as f32) / 100.0;

        let mut palette = ThemePalette {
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
            surface: None,
        };
        self.apply_overrides(&mut palette);
        palette
    }

    /// Apply the `*_hex` overrides to an already-derived palette.
    pub fn apply_overrides(&self, palette: &mut ThemePalette) {
        let parse = |v: &Option<String>| v.as_deref().and_then(parse_hex_rgb);
        if let Some(c) = parse(&self.accent_hex) {
            palette.accent = c;
        }
        if let Some(c) = parse(&self.text_hex) {
            palette.text_primary = c;
        }
        if let Some(c) = parse(&self.muted_hex) {
            palette.text_muted = c;
        }
        if let Some(c) = parse(&self.border_hex) {
            palette.border = c;
            palette.border_focused = c;
        }
        if let Some(c) = parse(&self.success_hex) {
            palette.success = c;
        }
        if let Some(c) = parse(&self.warning_hex) {
            palette.warning = c;
        }
        if let Some(c) = parse(&self.error_hex) {
            palette.error = c;
        }
        if let Some(c) = parse(&self.surface_hex) {
            palette.surface = Some(c);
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
    /// Explicit background override (`surface_hex`); `None` lets the TUI derive one.
    pub surface: Option<RgbColor>,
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
        assert_eq!(palette.surface, None);
        assert_eq!(cfg.prompt_symbol, "❯");
        assert_eq!(cfg.assistant_label, "Meow");
        assert!(cfg.show_footer_hints && cfg.show_token_bar && !cfg.show_timestamps);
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

    #[test]
    fn parses_hex_colors() {
        assert_eq!(parse_hex_rgb("#ff8800"), Some(RgbColor::new(255, 136, 0)));
        assert_eq!(parse_hex_rgb("00AAff"), Some(RgbColor::new(0, 170, 255)));
        for bad in [
            "", "#fff", "#12345", "#1234567", "#GGGGGG", "red", "#12 456",
        ] {
            assert_eq!(parse_hex_rgb(bad), None, "{bad}");
        }
        assert_eq!(RgbColor::new(255, 136, 0).to_hex(), "#FF8800");
    }

    #[test]
    fn presets_parse_round_trip() {
        assert_eq!(ThemePreset::all_named().len(), 9);
        assert!(!ThemePreset::all_named().contains(&ThemePreset::Custom));
        for preset in ThemePreset::all_named() {
            assert_eq!(ThemePreset::parse(preset.slug()), Some(*preset));
            assert_eq!(ThemePreset::parse(preset.label()), Some(*preset));
            assert_eq!(
                ThemePreset::parse(&preset.slug().replace('-', "_")),
                Some(*preset)
            );
        }
        assert_eq!(ThemePreset::parse("Matcha"), Some(ThemePreset::MatchaCream));
        assert_eq!(ThemePreset::parse("mono"), Some(ThemePreset::Monochrome));
        assert_eq!(ThemePreset::parse("nope"), None);
        assert_eq!(BorderStyle::parse("Double"), Some(BorderStyle::Double));
        assert_eq!(HeaderStyle::ALL.len(), 3);
        assert_eq!(SpinnerStyle::Sakura.frames().len(), 4);
    }

    #[test]
    fn set_field_validates_and_marks_custom() {
        let mut cfg = ThemeConfig::default();
        cfg.set_field("border-style", "double").unwrap();
        cfg.set_field("density", "compact").unwrap();
        cfg.set_field("show_token_bar", "off").unwrap();
        cfg.set_field("prompt_symbol", "λ>").unwrap();
        cfg.set_field("accent_hex", "#ff00aa").unwrap();
        assert_eq!(cfg.border_style, BorderStyle::Double);
        assert_eq!(cfg.density, UiDensity::Compact);
        assert!(!cfg.show_token_bar);
        assert_eq!(cfg.accent_hex.as_deref(), Some("#FF00AA"));
        assert_eq!(cfg.preset, ThemePreset::SakuraBlush);

        cfg.set_field("hue", "200").unwrap();
        assert_eq!(cfg.preset, ThemePreset::Custom);

        assert!(cfg.set_field("hue", "361").is_err());
        assert!(cfg.set_field("saturation", "-1").is_err());
        assert!(cfg.set_field("contrast_boost", "51").is_err());
        assert!(cfg
            .set_field("density", "huge")
            .unwrap_err()
            .contains("comfortable"));
        assert!(cfg.set_field("prompt_symbol", "123456789").is_err());
        assert!(cfg.set_field("user_label", "").is_err());
        assert!(cfg.set_field("accent_hex", "#xyz").is_err());
        assert!(cfg.set_field("bogus", "1").unwrap_err().contains("valid:"));

        cfg.set_field("accent_hex", "none").unwrap();
        assert_eq!(cfg.accent_hex, None);
        assert_eq!(cfg.get_field("accent_hex").as_deref(), Some("none"));
        assert_eq!(cfg.get_field("border_style").as_deref(), Some("double"));
    }

    #[test]
    fn preset_keeps_style_fields() {
        let mut cfg = ThemeConfig::default();
        cfg.set_field("border_style", "thick").unwrap();
        cfg.set_field("assistant_label", "Neko").unwrap();
        cfg.set_field("preset", "ocean").unwrap();
        assert_eq!(cfg.preset, ThemePreset::OceanBreeze);
        assert_eq!(cfg.hue, 195);
        assert_eq!(cfg.border_style, BorderStyle::Thick);
        assert_eq!(cfg.assistant_label, "Neko");
        assert_eq!(
            ThemeConfig::from_preset(ThemePreset::OceanBreeze).border_style,
            BorderStyle::Rounded
        );
    }

    #[test]
    fn hex_overrides_apply_to_palette_and_normalize() {
        let cfg = ThemeConfig {
            accent_hex: Some("#010203".into()),
            surface_hex: Some("101010".into()),
            error_hex: Some("bogus".into()),
            ..ThemeConfig::default()
        };
        let palette = cfg.to_palette();
        assert_eq!(palette.accent, RgbColor::new(1, 2, 3));
        assert_eq!(palette.surface, Some(RgbColor::new(16, 16, 16)));
        assert_eq!(palette.error, ThemeConfig::default().to_palette().error);
        assert_eq!(cfg.validation_issues().len(), 1);
        let normalized = cfg.normalized();
        assert_eq!(normalized.surface_hex.as_deref(), Some("#101010"));
        assert_eq!(normalized.error_hex, None);
        assert!(normalized.validation_issues().is_empty());
    }
}
