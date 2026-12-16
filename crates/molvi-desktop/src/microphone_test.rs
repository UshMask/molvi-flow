//! Onboarding owns only its microphone test, never a dictation's capture.
use crate::WizardWindow;
use molvi_core::capture::{CaptureHandle, CaptureService};
use molvi_core::{AudioLevelState, LocalEngine, Settings};
use std::time::{Duration, Instant};

#[derive(Default)]
struct SignalCheck {
    started: Option<Instant>,
    peak: f32,
}

impl SignalCheck {
    fn message(&self, done: bool) -> &'static str {
        if self.peak >= 0.025 {
            "Сигнал есть. Можно продолжать."
        } else if self.peak > 0.0 {
            "Тихий сигнал. Поднесите микрофон ближе или увеличьте громкость входа."
        } else if done {
            "Нет сигнала. Проверьте кнопку отключения звука и устройство ввода в Windows."
        } else {
            "Скажите несколько слов. Проверка завершится через 8 секунд."
        }
    }
}

use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Mutex,
};

pub fn display_level(peak: f32) -> f32 {
    if peak.is_nan() {
        return 0.0;
    }
    (peak.clamp(0.0, 1.0).sqrt() * 1.3).min(1.0)
}

pub struct MicrophoneTest {
    capture: CaptureService,
    level: AudioLevelState,
    signal: Mutex<SignalCheck>,
    current: Mutex<Option<CaptureHandle>>,
    generation: AtomicU64,
    window: slint::Weak<WizardWindow>,
}
impl MicrophoneTest {
    pub fn new(
        capture: CaptureService,
        level: AudioLevelState,
        window: slint::Weak<WizardWindow>,
    ) -> Arc<Self> {
        Arc::new(Self {
            capture,
            level,
            signal: Mutex::default(),
            current: Mutex::new(None),
            generation: AtomicU64::new(0),
            window,
        })
    }
    pub fn tick(&self, ui: &WizardWindow) {
        let mut check = self.signal.lock().unwrap();
        let Some(started) = check.started else {
            return;
        };
        let peak = self.level.take_signal_peak();
        if peak > check.peak {
            let previous = check.message(false);
            check.peak = peak;
            if previous != check.message(false) {
                ui.set_mic_status(check.message(false).into());
            }
        }
        let done = started.elapsed() >= Duration::from_secs(8);
        drop(check);
        if done {
            self.finish_check();
        }
    }

    fn finish_check(&self) {
        let message = self.signal.lock().unwrap().message(true);
        self.cancel();
        if let Some(ui) = self.window.upgrade() {
            ui.set_mic_status(message.into());
        }
    }

    pub fn cancel(&self) {
        *self.signal.lock().unwrap() = SignalCheck::default();
        self.generation.fetch_add(1, Ordering::AcqRel);
        if let Some(handle) = self.current.lock().unwrap().take() {
            handle.cancel();
        }
        if let Some(ui) = self.window.upgrade() {
            ui.set_is_testing_mic(false);
            ui.set_mic_level(0.0);
            ui.set_mic_status("".into());
            ui.set_trial_busy(false);
            ui.set_trial_status("".into());
        }
    }
    pub fn toggle(self: &Arc<Self>) {
        if self
            .current
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|h| !h.is_finished())
        {
            self.finish_check();
            return;
        }
        self.start(false);
    }

    pub fn start_trial(self: &Arc<Self>) {
        let Some(ui) = self.window.upgrade() else {
            return;
        };
        if ui.get_trial_busy() || ui.get_is_testing_mic() {
            return;
        }
        if !ui.get_local_model_ready() {
            ui.set_trial_status("Вернитесь к подготовке и установите модель.".into());
            return;
        }
        ui.set_trial_text("".into());
        self.start(true);
    }

    fn start(self: &Arc<Self>, trial: bool) {
        let Some(ui) = self.window.upgrade() else {
            return;
        };
        ui.set_mic_device("".into());
        let (handle, ready) = match self.capture.begin() {
            Ok(value) => value,
            Err(error) => {
                if trial {
                    ui.set_trial_status(error.to_string().into());
                } else {
                    ui.set_mic_status(error.to_string().into());
                }
                return;
            }
        };
        *self.current.lock().unwrap() = Some(handle);
        let generation = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        ui.set_is_testing_mic(true);
        ui.set_mic_status("Включаю микрофон…".into());
        if trial {
            ui.set_trial_status("Включаю микрофон…".into());
        }
        let controller = self.clone();
        tokio::spawn(async move {
            let result = ready.wait().await;
            let _ = slint::invoke_from_event_loop(move || {
                if controller.generation.load(Ordering::Acquire) != generation {
                    return;
                }
                if let Some(ui) = controller.window.upgrade() {
                    match result {
                        Ok(()) => {
                            ui.set_mic_device(controller.level.device_name().into());
                            if !trial {
                                controller.level.take_signal_peak();
                                let mut check = controller.signal.lock().unwrap();
                                check.started = Some(Instant::now());
                                ui.set_mic_status(check.message(false).into());
                            }
                            if trial {
                                ui.set_trial_status("Запись…".into());
                            }
                        }
                        Err(error) => {
                            ui.set_is_testing_mic(false);
                            ui.set_mic_status(error.to_string().into());
                            if trial {
                                ui.set_trial_status(error.to_string().into());
                            }
                        }
                    }
                }
            });
        });
    }

    pub fn stop_trial(self: &Arc<Self>, engine: Option<LocalEngine>, settings: Settings) {
        let Some(ui) = self.window.upgrade() else {
            return;
        };
        let Some(handle) = self.current.lock().unwrap().take() else {
            return;
        };
        ui.set_is_testing_mic(false);
        let generation = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        let reply = match handle.stop() {
            Ok(reply) => reply,
            Err(error) => {
                ui.set_trial_status(error.to_string().into());
                return;
            }
        };
        ui.set_trial_busy(true);
        ui.set_trial_status("Распознаю фразу локально…".into());
        let controller = self.clone();
        tokio::spawn(async move {
            let result = async {
                let samples = reply.wait().await?;
                drop(handle);
                recognize_trial(engine, samples, &settings).await
            }
            .await;
            let _ = slint::invoke_from_event_loop(move || {
                if controller.generation.load(Ordering::Acquire) != generation {
                    return;
                }
                if let Some(ui) = controller.window.upgrade() {
                    ui.set_trial_busy(false);
                    match result {
                        Ok(text) => {
                            ui.set_trial_status(trial_feedback(&text).into());
                            ui.set_trial_text(text.into());
                        }
                        Err(error) => ui.set_trial_status(error.to_string().into()),
                    }
                }
            });
        });
    }
}

pub(super) const TRIAL_PHRASE: &str = "Встреча в пятницу в десять утра";

/// Compare only the suggested sentence. Do not assign an accuracy score to
/// arbitrary dictation, or rewrite the user's transcript to make it match.
pub(super) fn trial_feedback(text: &str) -> &'static str {
    let normalized = text.trim().trim_end_matches(['.', '!', '?']).to_lowercase();
    let same = normalized
        .split_whitespace()
        .map(|word| match word {
            "10" | "10:00" => "десять",
            word => word,
        })
        .eq(TRIAL_PHRASE.to_lowercase().split_whitespace());
    if same {
        "Все слова совпали с примером"
    } else {
        "Сверьте с тем, что сказали. Можно повторить запись."
    }
}

/// Trials always stay local. They bypass history, output and cloud processing.
pub(super) async fn recognize_trial(
    engine: Option<LocalEngine>,
    samples: Vec<f32>,
    settings: &Settings,
) -> anyhow::Result<String> {
    anyhow::ensure!(
        samples.len() >= 3200,
        "Запись слишком короткая. Скажите целую фразу."
    );
    anyhow::ensure!(
        molvi_core::audio::has_audio_signal(&samples),
        "Нет сигнала. Проверьте микрофон и повторите запись."
    );
    let text = crate::coordinator::local_transcribe(engine, samples, settings).await?;
    anyhow::ensure!(
        !text.trim().is_empty(),
        "Речь не распознана. Попробуйте ещё раз."
    );
    Ok::<_, anyhow::Error>(text)
}

#[cfg(test)]
mod tests {
    #[test]
    fn trial_compares_the_example_without_grading_other_speech() {
        let matched = super::trial_feedback(super::TRIAL_PHRASE);
        assert!(matched.contains("совпали"));
        for text in [
            "встреча В пятницу в 10 утра!",
            "Встреча  в пятницу в 10:00 утра.",
        ] {
            assert_eq!(super::trial_feedback(text), matched);
        }
        for text in [
            "Встреча в пятницу в 11 утра.",
            "Встреча в пятницу в 10:30 утра",
            "Другая фраза",
            "",
        ] {
            assert_ne!(super::trial_feedback(text), matched);
        }
    }

    /// Manual QA only. Use a disposable QA profile with GigaAM v4 installed.
    /// Say "Завтра утром проверим программу". Never log the transcript.
    #[cfg(feature = "local-ai")]
    #[tokio::test]
    #[ignore = "requires explicit consent, the default microphone and an isolated QA profile"]
    async fn live_local_trial() -> anyhow::Result<()> {
        use super::*;
        use molvi_core::LocalAsrModel;
        use std::{env, path::PathBuf};
        anyhow::ensure!(env::var("MOLVI_ALLOW_MIC_TEST").as_deref() == Ok("7s"));
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/qa")
            .canonicalize()?;
        let profile = PathBuf::from(env::var("APPDATA")?).canonicalize()?;
        anyhow::ensure!(profile.starts_with(&root) && profile != root);
        let model = LocalAsrModel::GigaAmV4;
        let engine = LocalEngine::new()?.for_model(model);
        anyhow::ensure!(engine.is_installed());
        let store = molvi_core::HistoryStore::open_in_memory()?;
        crate::onboarding::apply_quick_setup(
            &store,
            model,
            "F8",
            false,
            false,
            Default::default(),
        )?;
        let settings = Settings::load(&store);

        let capture = CaptureService::new(AudioLevelState::new())?;
        let (handle, ready) = capture.begin()?;
        tokio::time::timeout(Duration::from_secs(5), ready.wait()).await??;
        println!("Recording for 7 seconds");
        tokio::time::sleep(Duration::from_secs(7)).await;
        let samples = tokio::time::timeout(Duration::from_secs(5), handle.stop()?.wait()).await??;
        drop(handle);
        drop(capture);
        println!("Capture stopped, {} samples at 16 kHz", samples.len());
        let text = recognize_trial(Some(engine), samples, &settings).await?;
        let words = text.to_lowercase();
        let hits = ["завтра", "утром", "проверим", "программу"]
            .iter()
            .filter(|word| {
                words
                    .split(|c: char| !c.is_alphabetic())
                    .any(|w| w == **word)
            })
            .count();
        println!("Recognized speech, expected words matched: {hits}/4");
        anyhow::ensure!(store.history_count()? == 0);
        anyhow::ensure!(hits == 4, "Expected test phrase was not fully recognized");
        Ok(())
    }

    #[tokio::test]
    async fn trial_rejects_silence_before_inference() {
        let error = recognize_trial(None, vec![0.0; 16000], &Settings::default())
            .await
            .unwrap_err();
        assert!(error.to_string().contains("Нет сигнала"));
    }

    use super::*;
    #[test]
    fn microphone_feedback_distinguishes_waiting_silence_quiet_and_signal() {
        let mut check = SignalCheck::default();
        assert_ne!(check.message(true), check.message(false));
        assert!(check.message(true).contains("Нет сигнала"));
        check.peak = 0.001;
        assert!(check.message(false).contains("Тихий"));
        check.peak = 0.12;
        assert!(check.message(true).contains("Сигнал есть"));
    }
}
