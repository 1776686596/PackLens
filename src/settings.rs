use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

use crate::i18n::Language;

#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Settings {
    pub language: Option<String>,
}

impl Settings {
    pub fn load() -> Self {
        let Some(path) = settings_path() else {
            return Self::default();
        };
        Self::load_from_path(&path)
    }

    pub fn save(&self) {
        let Some(path) = settings_path() else {
            return;
        };
        if let Err(e) = self.save_to_path(&path) {
            warn!("failed to save settings to {}: {e}", path.display());
        }
    }

    pub fn preferred_language(&self) -> Language {
        self.language
            .as_deref()
            .and_then(Language::from_code)
            .unwrap_or_else(Language::detect_default)
    }

    pub fn set_language(&mut self, lang: Language) {
        self.language = Some(lang.code().to_string());
    }

    fn load_from_path(path: &Path) -> Self {
        let raw = match fs::read_to_string(path) {
            Ok(content) => content,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                debug!("settings file not found, using defaults");
                return Self::default();
            }
            Err(e) => {
                warn!("failed to read settings file {}: {e}", path.display());
                return Self::default();
            }
        };

        serde_json::from_str(&raw).unwrap_or_else(|e| {
            warn!("failed to parse settings file {}: {e}", path.display());
            Self::default()
        })
    }

    fn save_to_path(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let body = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        fs::write(path, body)
    }
}

fn settings_path() -> Option<PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        let trimmed = xdg.trim();
        if !trimmed.is_empty() {
            return Some(
                PathBuf::from(trimmed)
                    .join("packlens")
                    .join("settings.json"),
            );
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let trimmed = home.trim();
        if !trimmed.is_empty() {
            return Some(
                PathBuf::from(trimmed)
                    .join(".config")
                    .join("packlens")
                    .join("settings.json"),
            );
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_roundtrip_language() {
        let mut settings = Settings::default();
        settings.set_language(Language::En);
        assert_eq!(settings.preferred_language(), Language::En);

        let serialized = serde_json::to_string(&settings).expect("serialize");
        let parsed: Settings = serde_json::from_str(&serialized).expect("deserialize");
        assert_eq!(parsed, settings);
        assert_eq!(parsed.preferred_language(), Language::En);

        let mut zh = Settings::default();
        zh.set_language(Language::ZhCn);
        assert_eq!(zh.preferred_language(), Language::ZhCn);
    }
}
