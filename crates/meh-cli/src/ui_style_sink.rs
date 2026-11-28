//! Persists `update_ui_style` changes to a `config.toml` and tells the TUI to repaint.

use meh_config::AppConfig;
use meh_core::ThemeConfig;
use meh_orchestrator::ui_style::UiStyleSink;
use meh_tui::TuiEvent;
use std::path::PathBuf;
use std::sync::{mpsc::Sender, Mutex, MutexGuard, PoisonError};

/// Theme sink backed by one TOML config file (the global `~/.meh/config.toml` in the CLI).
pub struct ConfigFileUiStyleSink {
    path: PathBuf,
    events: Mutex<Option<Sender<TuiEvent>>>,
    /// Serializes read-modify-write cycles so concurrent tool calls cannot drop each other.
    lock: Mutex<()>,
}

impl ConfigFileUiStyleSink {
    pub fn new(path: PathBuf, events: Option<Sender<TuiEvent>>) -> Self {
        Self {
            path,
            events: Mutex::new(events),
            lock: Mutex::new(()),
        }
    }

    fn events(&self) -> MutexGuard<'_, Option<Sender<TuiEvent>>> {
        self.events.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl UiStyleSink for ConfigFileUiStyleSink {
    fn current(&self) -> ThemeConfig {
        AppConfig::load_from_path(&self.path)
            .map(|config| config.theme)
            .unwrap_or_default()
    }

    fn apply(&self, theme: ThemeConfig) -> Result<(), String> {
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        let mut config = match AppConfig::load_from_path(&self.path) {
            Ok(config) => config,
            Err(_) if !self.path.exists() => AppConfig::default(),
            Err(error) => return Err(format!("could not read {}: {error}", self.path.display())),
        };
        let theme = theme.normalized();
        config.theme = theme.clone();
        config
            .save_to_path(&self.path)
            .map_err(|error| format!("could not save {}: {error}", self.path.display()))?;
        if let Some(events) = self.events().as_ref() {
            // The TUI may already be gone; a dropped repaint notification is harmless.
            let _ = events.send(TuiEvent::ThemeUpdated(Box::new(theme)));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use meh_core::{BorderStyle, ThemePreset};
    use std::sync::mpsc;

    fn sink_in(dir: &tempfile::TempDir, events: Option<Sender<TuiEvent>>) -> ConfigFileUiStyleSink {
        ConfigFileUiStyleSink::new(dir.path().join("config.toml"), events)
    }

    #[test]
    fn missing_file_reads_defaults_and_apply_creates_it() {
        let dir = tempfile::tempdir().unwrap();
        let sink = sink_in(&dir, None);
        assert_eq!(sink.current(), ThemeConfig::default());

        let theme = ThemeConfig {
            border_style: BorderStyle::Double,
            ..ThemeConfig::from_preset(ThemePreset::OceanBreeze)
        };
        sink.apply(theme.clone()).unwrap();
        assert!(dir.path().join("config.toml").exists());
        assert_eq!(sink.current(), theme);
    }

    #[test]
    fn apply_keeps_other_config_sections_and_normalizes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let mut original = AppConfig::default();
        original.general.default_permission_mode = "plan".into();
        original.save_to_path(&path).unwrap();

        let sink = ConfigFileUiStyleSink::new(path.clone(), None);
        let theme = ThemeConfig {
            prompt_symbol: "  ".into(),
            accent_hex: Some("not-a-color".into()),
            ..ThemeConfig::default()
        };
        sink.apply(theme).unwrap();

        let saved = AppConfig::load_from_path(&path).unwrap();
        assert_eq!(saved.general.default_permission_mode, "plan");
        assert_eq!(saved.theme.prompt_symbol, "❯");
        assert_eq!(saved.theme.accent_hex, None);
    }

    #[test]
    fn apply_sends_theme_update_to_tui() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, rx) = mpsc::channel();
        let sink = sink_in(&dir, Some(tx));
        let theme = ThemeConfig {
            border_style: BorderStyle::Thick,
            ..ThemeConfig::default()
        };
        sink.apply(theme.clone()).unwrap();
        assert!(matches!(
            rx.try_recv(),
            Ok(TuiEvent::ThemeUpdated(sent)) if *sent == theme
        ));
    }

    #[test]
    fn apply_succeeds_when_tui_receiver_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, rx) = mpsc::channel();
        drop(rx);
        let sink = sink_in(&dir, Some(tx));
        sink.apply(ThemeConfig::default()).unwrap();
        assert!(dir.path().join("config.toml").exists());
    }

    #[test]
    fn corrupt_file_is_reported_and_left_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "this is = not [valid toml").unwrap();
        let sink = ConfigFileUiStyleSink::new(path.clone(), None);
        assert_eq!(sink.current(), ThemeConfig::default());
        assert!(sink.apply(ThemeConfig::default()).is_err());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "this is = not [valid toml"
        );
    }

    #[test]
    fn sink_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<ConfigFileUiStyleSink>();
    }
}
