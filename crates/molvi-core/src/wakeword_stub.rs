//! Cloud-only stub of [`crate::wakeword`].
//!
//! Compiled when the `local-ai` cargo feature is disabled. The public API is
//! kept identical so the desktop UI compiles unchanged; model-directory probing
//! still works (plain file system), but starting the listener or creating a
//! detector fails with a clear "not available in this build" error.

use anyhow::{anyhow, Result};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::time::Duration;

pub const WAKE_WORD_SAMPLE_RATE: u32 = 16000;

const DISABLED: &str = "Wake Word (локальный AI) не включён в эту сборку. \
                       Установите полную версию приложения, чтобы использовать офлайн-распознавание.";

#[derive(Debug, Clone, PartialEq)]
pub enum WakeWordEvent {
    SpeechStarted,
    SpeechActivity,
    SpeechEnded,
    WordDetected { keyword: String, score: f32 },
}

#[derive(Debug, Clone)]
pub struct WakeWordConfig {
    pub models_dir: Option<PathBuf>,
    pub keywords: Vec<String>,
    pub threshold: f32,
    pub patience: usize,
    pub cooldown: Duration,
    pub vad_enabled: bool,
    pub vad_threshold: f32,
    pub energy_gate_rms: f32,
}

impl Default for WakeWordConfig {
    fn default() -> Self {
        Self {
            models_dir: None,
            keywords: Vec::new(),
            threshold: 0.5,
            patience: 2,
            cooldown: Duration::from_secs(2),
            vad_enabled: true,
            vad_threshold: 0.5,
            energy_gate_rms: 0.004,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum WakeWordStatus {
    Ready { keywords: Vec<String> },
    ModelsMissing { missing: Vec<String> },
}

/// Resolves the default model directory (%APPDATA%\Molviflow\models, then profile fallbacks).
pub fn model_dir() -> PathBuf {
    if let Ok(appdata) = std::env::var("APPDATA") {
        if !appdata.trim().is_empty() {
            return PathBuf::from(appdata).join("Molviflow").join("models");
        }
    }
    if let Ok(profile) = std::env::var("USERPROFILE") {
        if !profile.trim().is_empty() {
            return PathBuf::from(profile).join(".molviflow").join("models");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.trim().is_empty() {
            return PathBuf::from(home).join(".molviflow").join("models");
        }
    }
    PathBuf::from("models")
}

/// Normalises a keyword model name: strips `.onnx` and a trailing `_v<version>`.
pub fn keyword_display_name(stem: &str) -> String {
    let stem = stem.strip_suffix(".onnx").unwrap_or(stem);
    if let Some(pos) = stem.rfind("_v") {
        let suffix = &stem[pos + 2..];
        let looks_like_version = !suffix.is_empty()
            && suffix.chars().next().is_some_and(|c| c.is_ascii_digit())
            && suffix.chars().all(|c| c.is_ascii_digit() || c == '.');
        if looks_like_version {
            return stem[..pos].to_string();
        }
    }
    stem.to_string()
}

#[derive(Debug, Clone)]
pub struct WakeWordDetector {
    _private: (),
}

#[allow(dead_code)]
impl WakeWordDetector {
    pub fn new(_config: WakeWordConfig) -> Result<Self> {
        Err(anyhow!(DISABLED))
    }

    pub fn status(&self) -> WakeWordStatus {
        WakeWordStatus::ModelsMissing {
            missing: vec!["локальный движок не входит в эту сборку".to_string()],
        }
    }

    pub fn is_ready(&self) -> bool {
        false
    }

    pub fn available_keywords(&self) -> Vec<String> {
        Vec::new()
    }

    pub fn reset(&mut self) {}

    pub fn take_diagnostics(&mut self) -> (u64, bool, bool, f32) {
        (0, false, false, 0.0)
    }

    pub fn discover_models(_models_dir: Option<&Path>) -> (Vec<PathBuf>, Vec<(String, PathBuf)>) {
        (Vec::new(), Vec::new())
    }

    pub fn process_samples(&mut self, _samples: &[f32]) -> Vec<WakeWordEvent> {
        Vec::new()
    }
}

pub struct WakeWordListener {
    _private: (),
}

impl WakeWordListener {
    pub fn start(_config: WakeWordConfig) -> Result<(Self, Receiver<WakeWordEvent>)> {
        Err(anyhow!(DISABLED))
    }

    pub fn stop(&mut self) {}

    pub fn is_running(&self) -> bool {
        false
    }
}
