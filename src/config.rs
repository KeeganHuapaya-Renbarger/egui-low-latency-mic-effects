//! Single-profile configuration persistence in `%LOCALAPPDATA%\egui-low-latency-mic-effects\config.json`.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::dsp::DspConfig;
use crate::i18n::Language;

/// Persisted application configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub input_device: Option<String>,
    pub output_device: Option<String>,
    pub monitor_device: Option<String>,
    pub live_monitor_enabled: bool,
    pub smooth_meters: bool,
    pub language: Language,
    pub window_size: [f32; 2],
    pub dsp: DspConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            input_device: None,
            output_device: None,
            monitor_device: None,
            live_monitor_enabled: true,
            smooth_meters: true,
            language: Language::English,
            window_size: [920.0, 640.0],
            dsp: DspConfig::default(),
        }
    }
}

impl AppConfig {
    /// Parse from JSON string cleanly without panicking.
    pub fn from_json_str(json: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(json)
    }

    /// Default configuration file path on Windows (`%LOCALAPPDATA%\egui-low-latency-mic-effects\config.json`).
    pub fn default_path() -> PathBuf {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        base.join("egui-low-latency-mic-effects").join("config.json")
    }
}

/// Manages `saved` vs `active` configuration with Save / Revert / Reset-to-Default transitions.
pub struct ConfigManager {
    pub saved: AppConfig,
    pub active: AppConfig,
    path: PathBuf,
}

impl ConfigManager {
    /// Load configuration from disk, falling back to defaults if missing or unreadable.
    pub fn load_or_default() -> Self {
        let path = AppConfig::default_path();
        let cfg = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| AppConfig::from_json_str(&s).ok())
            .unwrap_or_default();
        Self {
            saved: cfg.clone(),
            active: cfg,
            path,
        }
    }

    /// Create an in-memory `ConfigManager` (useful for deterministic unit/UI tests).
    pub fn from_config(config: AppConfig) -> Self {
        Self {
            saved: config.clone(),
            active: config,
            path: AppConfig::default_path(),
        }
    }

    /// Create a `ConfigManager` backed by an explicit path (for persistence tests).
    pub fn from_path_for_test(path: PathBuf, config: AppConfig) -> Self {
        Self {
            saved: config.clone(),
            active: config,
            path,
        }
    }

    /// True if `active` differs from `saved`.
    pub fn is_dirty(&self) -> bool {
        self.active != self.saved
    }

    /// Immediately persist `language` to disk without overwriting previously saved audio settings
    /// or clearing `is_dirty()` on unsaved audio edits.
    pub fn save_language_only(&mut self, lang: Language) -> Result<(), String> {
        self.active.language = lang;
        self.saved.language = lang;
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let json = serde_json::to_string_pretty(&self.saved).map_err(|e| e.to_string())?;
        std::fs::write(&self.path, json).map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Persist `active` to disk and update `saved`.
    pub fn save(&mut self) -> Result<(), String> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let json = serde_json::to_string_pretty(&self.active).map_err(|e| e.to_string())?;
        std::fs::write(&self.path, json).map_err(|e| e.to_string())?;
        self.saved = self.active.clone();
        Ok(())
    }

    /// Mark `active` as saved in memory without disk I/O (used in tests).
    pub fn mark_saved(&mut self) {
        self.saved = self.active.clone();
    }

    /// Immediately persist `live_monitor_enabled` to disk without overwriting previously saved
    /// audio settings or clearing `is_dirty()` on unsaved audio edits.
    pub fn save_live_monitor_only(&mut self, enabled: bool) -> Result<(), String> {
        self.active.live_monitor_enabled = enabled;
        self.saved.live_monitor_enabled = enabled;
        self.write_saved_only()
    }

    /// Immediately persist `smooth_meters` to disk without overwriting previously saved audio settings.
    pub fn save_smooth_meters_only(&mut self, smooth: bool) -> Result<(), String> {
        self.active.smooth_meters = smooth;
        self.saved.smooth_meters = smooth;
        self.write_saved_only()
    }

    /// Immediately persist selected device names to disk without overwriting previously saved DSP settings.
    pub fn save_devices_only(
        &mut self,
        input: Option<String>,
        output: Option<String>,
        monitor: Option<String>,
    ) -> Result<(), String> {
        self.active.input_device = input.clone();
        self.active.output_device = output.clone();
        self.active.monitor_device = monitor.clone();
        self.saved.input_device = input;
        self.saved.output_device = output;
        self.saved.monitor_device = monitor;
        self.write_saved_only()
    }

    fn write_saved_only(&self) -> Result<(), String> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let json = serde_json::to_string_pretty(&self.saved).map_err(|e| e.to_string())?;
        std::fs::write(&self.path, json).map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Discard unsaved edits and restore `saved`.
    pub fn revert(&mut self) {
        self.active = self.saved.clone();
    }

    /// Reset `active` DSP & language/window defaults while preserving selected audio device names if desired.
    pub fn reset_to_default(&mut self) {
        self.active.dsp = DspConfig::default();
    }
}

