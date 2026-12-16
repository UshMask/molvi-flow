//! Background keyword inference over the shared microphone capture subscription.

use anyhow::{anyhow, Result};
use molvi_core::capture::CaptureService;
use molvi_core::wakeword::{model_dir, WakeWordConfig, WakeWordDetector, WakeWordEvent};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc::UnboundedSender;

/// Files in the wake-word model directory that are not keyword classifiers.
const FEATURE_MODELS: [&str; 3] = [
    "melspectrogram.onnx",
    "embedding_model.onnx",
    "silero_vad.onnx",
];

/// Normalizes a keyword model file stem to a human readable keyword:
/// 'hey_jarvis_v0.1' -> 'hey_jarvis', 'molvi' -> 'molvi'.
pub fn keyword_name(stem: &str) -> String {
    let mut name = stem;
    if let Some(pos) = name.rfind("_v") {
        let suffix = &name[pos + 2..];
        if !suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_digit() || c == '.') {
            name = &name[..pos];
        }
    }
    name.to_string()
}

/// Inspects the model directory without loading ONNX sessions.
/// Returns (ready, keywords, human_status).
pub fn probe_models() -> (bool, Vec<String>, String) {
    let dir = model_dir();
    let has_mel = dir.join("melspectrogram.onnx").exists();
    let has_embedding = dir.join("embedding_model.onnx").exists();

    let mut keywords: Vec<String> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let file_name = entry.file_name().to_string_lossy().to_string();
            if !file_name.ends_with(".onnx") || FEATURE_MODELS.contains(&file_name.as_str()) {
                continue;
            }
            keywords.push(keyword_name(file_name.trim_end_matches(".onnx")));
        }
    }
    keywords.sort();
    keywords.dedup();

    let ready = has_mel && has_embedding && !keywords.is_empty();
    let status = if ready {
        format!("Готово: {}", keywords.join(", "))
    } else {
        let mut missing = Vec::new();
        if !has_mel {
            missing.push("melspectrogram.onnx");
        }
        if !has_embedding {
            missing.push("embedding_model.onnx");
        }
        if keywords.is_empty() {
            missing.push("модель ключевого слова (*.onnx)");
        }
        format!("Нет моделей ({}): {}", dir.display(), missing.join(", "))
    };

    (ready, keywords, status)
}

/// Builds the detector config for a keyword selected in the UI.
pub fn config_for_keyword(keyword: &str) -> WakeWordConfig {
    WakeWordConfig {
        // Never silently enable unrelated classifiers when the selected model is absent.
        keywords: vec![molvi_core::Settings::validate_wake_keyword(keyword)],
        ..WakeWordConfig::default()
    }
}

/// Every event carries its listener epoch; already queued events cannot restart dictation after Stop.
pub struct WakeEvent {
    pub event: Result<WakeWordEvent, String>,
    pub cancelled: Arc<AtomicBool>,
}

/// Model inference owns a subscription, never a second microphone or a UI-thread join.
pub struct WakeWordService {
    tx: UnboundedSender<WakeEvent>,
    capture: CaptureService,
    active: Mutex<Option<Arc<AtomicBool>>>,
    status: Arc<Mutex<String>>,
}
impl WakeWordService {
    pub fn new(tx: UnboundedSender<WakeEvent>, capture: CaptureService) -> Self {
        Self {
            tx,
            capture,
            active: Mutex::new(None),
            status: Arc::new(Mutex::new("Wake Word выключен".into())),
        }
    }
    pub fn status(&self) -> String {
        self.status.lock().unwrap().clone()
    }
    pub fn start(&self, config: WakeWordConfig, pre: bool) -> Result<()> {
        self.stop();
        let cancelled = Arc::new(AtomicBool::new(false));
        *self.active.lock().unwrap() = Some(cancelled.clone());
        *self.status.lock().unwrap() = "Загрузка Wake Word…".into();
        let status = self.status.clone();
        let tx = self.tx.clone();
        let capture = self.capture.clone();
        std::thread::Builder::new()
            .name("molvi-wakeword".into())
            .spawn(move || {
                let result = (|| -> Result<()> {
                    let mut detector = WakeWordDetector::new(config)?;
                    if !detector.is_ready() {
                        let molvi_core::wakeword::WakeWordStatus::ModelsMissing { missing } =
                            detector.status()
                        else {
                            return Err(anyhow!("Модели Wake Word не готовы"));
                        };
                        return Err(anyhow!(
                            "Wake Word: нет модели или не удалось загрузить: {}",
                            missing.join(", ")
                        ));
                    }
                    if cancelled.load(Ordering::Acquire) {
                        return Ok(());
                    }
                    let (subscription, ready) = capture.subscribe_with_context(pre)?;
                    ready.wait_blocking()?;
                    {
                        let mut status = status.lock().unwrap();
                        if cancelled.load(Ordering::Acquire) {
                            return Ok(());
                        }
                        *status = "Wake Word слушает микрофон".into();
                    }
                    let mut diagnostic_at = std::time::Instant::now();
                    let mut last_samples = 0;
                    while !cancelled.load(Ordering::Acquire) {
                        if let Some(frame) = subscription.recv_timeout(Duration::from_millis(50))? {
                            for event in detector.process_samples(&frame) {
                                if cancelled.load(Ordering::Acquire) {
                                    return Ok(());
                                }
                                if tx
                                    .send(WakeEvent {
                                        event: Ok(event),
                                        cancelled: cancelled.clone(),
                                    })
                                    .is_err()
                                {
                                    return Ok(());
                                }
                            }
                        }
                        if diagnostic_at.elapsed() >= Duration::from_secs(2) {
                            let (samples, energy, speech, score) = detector.take_diagnostics();
                            tracing::info!(
                                samples,
                                energy,
                                speech,
                                peak_score = score,
                                "Wake Word audio diagnostics"
                            );
                            let mut status = status.lock().unwrap();
                            if !cancelled.load(Ordering::Acquire) {
                                *status = if samples == last_samples {
                                    "Wake Word: микрофон не передаёт звук".into()
                                } else {
                                    "Wake Word слушает микрофон".into()
                                };
                            }
                            last_samples = samples;
                            diagnostic_at = std::time::Instant::now();
                        }
                    }
                    Ok(())
                })();
                let mut status = status.lock().unwrap();
                if !cancelled.load(Ordering::Acquire) {
                    if let Err(error) = result {
                        *status = format!("Wake Word: {error}");
                        let _ = tx.send(WakeEvent {
                            event: Err(error.to_string()),
                            cancelled: cancelled.clone(),
                        });
                    }
                    cancelled.store(true, Ordering::Release);
                }
            })
            .map_err(|error| {
                self.stop();
                *self.status.lock().unwrap() = format!("Wake Word: {error}");
                error
            })?;
        Ok(())
    }
    pub fn is_current(&self, epoch: &Arc<AtomicBool>) -> bool {
        self.active
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|active| Arc::ptr_eq(active, epoch))
    }
    pub fn stop(&self) {
        // Take the same lock as worker status updates: an old worker cannot overwrite a new status.
        let mut status = self.status.lock().unwrap();
        if let Some(cancelled) = self.active.lock().unwrap().take() {
            cancelled.store(true, Ordering::Release);
        }
        *status = "Wake Word выключен".into();
    }
}
impl Drop for WakeWordService {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selected_keyword_never_becomes_all_available_models() {
        assert_eq!(config_for_keyword("molvi").keywords, vec!["molvi"]);
        assert_eq!(config_for_keyword("").keywords, vec!["hey_jarvis"]);
    }
}
