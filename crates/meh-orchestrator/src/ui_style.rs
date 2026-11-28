//! Live terminal UI style changes requested through the `update_ui_style` tool.
//!
//! The patch logic here is pure: it turns a JSON partial update into a new [`ThemeConfig`].
//! The host supplies a [`UiStyleSink`] that persists the theme and refreshes the TUI.

use meh_core::ThemeConfig;
use serde_json::Value;

/// Host-side access to the active theme.
pub trait UiStyleSink: Send + Sync {
    /// Theme currently in effect.
    fn current(&self) -> ThemeConfig;
    /// Persist and activate `theme`.
    fn apply(&self, theme: ThemeConfig) -> Result<(), String>;
}

/// Patch key that restarts from [`ThemeConfig::default`] before other keys apply.
const RESET_KEY: &str = "reset";

fn is_known_key(key: &str) -> bool {
    key == RESET_KEY || ThemeConfig::FIELD_NAMES.contains(&key)
}

/// Convert one JSON patch value into the string form accepted by `ThemeConfig::set_field`.
fn patch_value_text(field: &str, value: &Value) -> Result<String, String> {
    match value {
        Value::String(text) => Ok(text.clone()),
        Value::Number(number) => Ok(number.to_string()),
        Value::Bool(flag) => Ok(flag.to_string()),
        Value::Null if ThemeConfig::HEX_FIELDS.contains(&field) => Ok("none".into()),
        Value::Null => Err(format!(
            "{field}: null is only allowed for *_hex fields (use a value to set it)"
        )),
        Value::Array(_) | Value::Object(_) => {
            Err(format!("{field}: expected a string, number, or boolean"))
        }
    }
}

/// Build the theme described by a partial style patch on top of `current`.
///
/// Order: `reset` (when `true`) restarts from defaults, then `preset` applies its colors, then
/// every other field in [`ThemeConfig::FIELD_NAMES`] order, so explicit values in the same
/// patch win over a preset. Any invalid field fails the whole patch and nothing is returned.
///
/// The returned list names each field whose value differs from `current`, e.g.
/// `border_style: rounded → double`, in field order.
pub fn apply_ui_style_patch(
    current: &ThemeConfig,
    args: &Value,
) -> Result<(ThemeConfig, Vec<String>), String> {
    let object = args
        .as_object()
        .ok_or_else(|| "style patch must be a JSON object".to_string())?;
    if let Some(unknown) = object.keys().find(|key| !is_known_key(key)) {
        return Err(format!(
            "unknown style field '{unknown}' (valid: {RESET_KEY}, {})",
            ThemeConfig::FIELD_NAMES.join(", ")
        ));
    }
    let reset = match object.get(RESET_KEY) {
        None => false,
        Some(Value::Bool(flag)) => *flag,
        Some(_) => return Err("reset: expected true or false".into()),
    };
    let preset_first = std::iter::once("preset").chain(
        ThemeConfig::FIELD_NAMES
            .iter()
            .copied()
            .filter(|field| *field != "preset"),
    );
    let fields: Vec<&str> = preset_first
        .filter(|field| object.contains_key(*field))
        .collect();
    if fields.is_empty() && !reset {
        return Err("no style fields provided".into());
    }

    let mut theme = if reset {
        ThemeConfig::default()
    } else {
        current.clone()
    };
    for field in fields {
        let text = patch_value_text(field, &object[field])?;
        theme.set_field(field, &text)?;
    }

    let changes = ThemeConfig::FIELD_NAMES
        .iter()
        .filter_map(|field| {
            let before = current.get_field(field);
            let after = theme.get_field(field);
            (before != after).then(|| {
                format!(
                    "{field}: {} → {}",
                    before.unwrap_or_default(),
                    after.unwrap_or_default()
                )
            })
        })
        .collect();
    Ok((theme, changes))
}

/// In-memory sink that records applied themes.
#[cfg(test)]
pub(crate) struct MemoryUiStyleSink {
    theme: std::sync::Mutex<ThemeConfig>,
    applied: std::sync::Mutex<Vec<ThemeConfig>>,
}

#[cfg(test)]
impl MemoryUiStyleSink {
    pub(crate) fn new(theme: ThemeConfig) -> Self {
        Self {
            theme: std::sync::Mutex::new(theme),
            applied: std::sync::Mutex::new(Vec::new()),
        }
    }

    pub(crate) fn applied(&self) -> Vec<ThemeConfig> {
        self.applied.lock().unwrap().clone()
    }
}

#[cfg(test)]
impl UiStyleSink for MemoryUiStyleSink {
    fn current(&self) -> ThemeConfig {
        self.theme.lock().unwrap().clone()
    }

    fn apply(&self, theme: ThemeConfig) -> Result<(), String> {
        *self.theme.lock().unwrap() = theme.clone();
        self.applied.lock().unwrap().push(theme);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use meh_core::{BorderStyle, ThemePreset, UiDensity};
    use serde_json::json;

    fn changed(current: &ThemeConfig, patch: Value) -> (ThemeConfig, Vec<String>) {
        apply_ui_style_patch(current, &patch).unwrap()
    }

    #[test]
    fn partial_patch_changes_only_named_fields() {
        let current = ThemeConfig::default();
        let (theme, changes) = changed(&current, json!({"border_style": "double"}));
        assert_eq!(theme.border_style, BorderStyle::Double);
        assert_eq!(
            ThemeConfig {
                border_style: BorderStyle::Rounded,
                ..theme.clone()
            },
            current
        );
        assert_eq!(changes, vec!["border_style: rounded → double".to_string()]);
    }

    #[test]
    fn preset_applies_before_explicit_hue() {
        let current = ThemeConfig::default();
        let (theme, changes) = changed(
            &current,
            json!({"hue": 100, "preset": "ocean-breeze", "border_style": "thick"}),
        );
        // The preset sets hue 195 first; the explicit hue in the same patch must win.
        assert_eq!(theme.hue, 100);
        assert_eq!(theme.preset, ThemePreset::Custom);
        assert_eq!(theme.border_style, BorderStyle::Thick);
        assert_eq!(theme.saturation, 64);
        assert!(changes.contains(&"hue: 342 → 100".to_string()));
        assert!(changes.contains(&"preset: sakura-blush → custom".to_string()));
    }

    #[test]
    fn preset_alone_keeps_style_fields() {
        let current = ThemeConfig {
            density: UiDensity::Compact,
            ..ThemeConfig::default()
        };
        let (theme, _) = changed(&current, json!({"preset": "lavender"}));
        assert_eq!(theme.preset, ThemePreset::LavenderMist);
        assert_eq!(theme.hue, 265);
        assert_eq!(theme.density, UiDensity::Compact);
    }

    #[test]
    fn reset_starts_from_defaults() {
        let current = ThemeConfig {
            border_style: BorderStyle::Thick,
            user_label: "Neko".into(),
            ..ThemeConfig::from_preset(ThemePreset::OceanBreeze)
        };
        let (theme, changes) = changed(&current, json!({"reset": true, "density": "compact"}));
        assert_eq!(
            theme,
            ThemeConfig {
                density: UiDensity::Compact,
                ..ThemeConfig::default()
            }
        );
        assert!(changes.contains(&"user_label: Neko → You".to_string()));
        assert!(changes.contains(&"density: comfortable → compact".to_string()));
        assert!(changes.contains(&"border_style: thick → rounded".to_string()));

        let (reset_only, _) = changed(&current, json!({"reset": true}));
        assert_eq!(reset_only, ThemeConfig::default());
    }

    #[test]
    fn null_clears_hex_override() {
        let current = ThemeConfig {
            accent_hex: Some("#FF00AA".into()),
            ..ThemeConfig::default()
        };
        let (theme, changes) = changed(&current, json!({"accent_hex": null}));
        assert_eq!(theme.accent_hex, None);
        assert_eq!(changes, vec!["accent_hex: #FF00AA → none".to_string()]);

        let (theme, _) = changed(&theme, json!({"surface_hex": "#101010"}));
        assert_eq!(theme.surface_hex.as_deref(), Some("#101010"));
    }

    #[test]
    fn null_is_rejected_for_non_hex_fields() {
        let err =
            apply_ui_style_patch(&ThemeConfig::default(), &json!({"density": null})).unwrap_err();
        assert!(err.starts_with("density:"), "{err}");
    }

    #[test]
    fn invalid_value_leaves_current_untouched() {
        let current = ThemeConfig::default();
        // `border_style` is valid and would apply, but `hue` is out of range.
        let patch = json!({"border_style": "double", "hue": 400});
        let err = apply_ui_style_patch(&current, &patch).unwrap_err();
        assert!(err.contains("hue"), "{err}");

        // Mirror the tool flow: a rejected patch never reaches the sink.
        let sink = MemoryUiStyleSink::new(current.clone());
        if let Ok((theme, _)) = apply_ui_style_patch(&sink.current(), &patch) {
            sink.apply(theme).unwrap();
        }
        assert!(sink.applied().is_empty());
        assert_eq!(sink.current(), current);
    }

    #[test]
    fn unknown_key_is_rejected_with_valid_list() {
        let err = apply_ui_style_patch(&ThemeConfig::default(), &json!({"bogus": 1})).unwrap_err();
        assert!(err.contains("bogus"), "{err}");
        assert!(err.contains("border_style"), "{err}");
        assert!(err.contains("reset"), "{err}");
    }

    #[test]
    fn numeric_and_boolean_values_convert_to_text() {
        let (theme, changes) = changed(
            &ThemeConfig::default(),
            json!({"hue": 200, "contrast_boost": 20, "show_timestamps": true, "show_token_bar": false}),
        );
        assert_eq!(theme.hue, 200);
        assert_eq!(theme.contrast_boost, 20);
        assert!(theme.show_timestamps);
        assert!(!theme.show_token_bar);
        assert!(changes.contains(&"show_timestamps: false → true".to_string()));

        // Numeric strings are accepted too; fractions and out-of-range numbers are not.
        let (theme, _) = changed(&ThemeConfig::default(), json!({"lightness": "50"}));
        assert_eq!(theme.lightness, 50);
        assert!(apply_ui_style_patch(&ThemeConfig::default(), &json!({"hue": 200.5})).is_err());
        assert!(
            apply_ui_style_patch(&ThemeConfig::default(), &json!({"saturation": 101})).is_err()
        );
    }

    #[test]
    fn empty_and_non_object_patches_are_rejected() {
        for patch in [json!({}), json!({"reset": false})] {
            let err = apply_ui_style_patch(&ThemeConfig::default(), &patch).unwrap_err();
            assert_eq!(err, "no style fields provided");
        }
        assert!(apply_ui_style_patch(&ThemeConfig::default(), &json!("hue")).is_err());
        assert!(apply_ui_style_patch(&ThemeConfig::default(), &json!({"reset": "yes"})).is_err());
    }
}
