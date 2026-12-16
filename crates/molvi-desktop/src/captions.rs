//! Captions share Rewind's system-loopback source. No clipboard, history or window context.
mod diarization;
mod meeting;

use crate::{CaptionsWindow, SettingsWindow};
use molvi_core::{
    caption_buffer::SpeechSegments,
    capture::{AudioSubscription, CaptureService},
    session::{SessionCoordinator, SessionState},
    HistoryStore, LocalEngine, Settings, TARGET_SAMPLE_RATE,
};
use slint::ComponentHandle;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Mutex,
};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

type Segment = (u64, Vec<f32>);

fn timed_segment(end: Duration, audio: Vec<f32>) -> Segment {
    let length = Duration::from_secs_f64(audio.len() as f64 / TARGET_SAMPLE_RATE as f64);
    (end.saturating_sub(length).as_secs(), audio)
}

/// Run on the capture reader, never in the audio callback or on the UI thread.
fn read_audio(
    subscription: AudioSubscription,
    tx: &mpsc::Sender<anyhow::Result<Segment>>,
    generation: &AtomicU64,
    finish: &AtomicU64,
    epoch: u64,
) -> anyhow::Result<()> {
    let start = Instant::now();
    let mut last_packet = Duration::ZERO;
    let mut buffer = SpeechSegments::new(4);
    while generation.load(Ordering::Acquire) == epoch && !tx.is_closed() {
        if finish.load(Ordering::Acquire) == epoch {
            drop(subscription);
            if let Some(tail) = buffer.finish() {
                let _ = tx.blocking_send(Ok(timed_segment(last_packet, tail)));
            }
            return Ok(());
        }
        let segments = match subscription.recv_timeout(Duration::from_millis(100))? {
            Some(frame) => {
                if finish.load(Ordering::Acquire) == epoch {
                    continue;
                }
                last_packet = start.elapsed();
                buffer.push(&frame)
            }
            None if start.elapsed().saturating_sub(last_packet) >= Duration::from_millis(400) => {
                buffer.finish().into_iter().collect()
            }
            None => continue,
        };
        for segment in segments {
            tx.try_send(Ok(timed_segment(last_packet, segment)))
                .map_err(|_| {
                    anyhow::anyhow!("Распознавание не успевает за звуком. Захват остановлен.")
                })?;
        }
    }
    Ok(())
}

fn speech(result: anyhow::Result<String>) -> anyhow::Result<Option<String>> {
    match result {
        Err(err) if err.is::<crate::coordinator::NoSpeech>() => Ok(None),
        Ok(text) if text.trim().is_empty() => Ok(None),
        other => other.map(Some),
    }
}

async fn transcribe(
    audio: Vec<f32>,
    sessions: &SessionCoordinator,
    config: &Settings,
    engine: Arc<Option<LocalEngine>>,
) -> anyhow::Result<Option<String>> {
    let ticket = sessions
        .begin(config.clone())
        .ok_or_else(|| anyhow::anyhow!("Распознавание занято"))?;
    ticket.transition(SessionState::Snapshotting);
    ticket.transition(SessionState::Transcribing);
    let result = crate::coordinator::process(
        &ticket,
        audio,
        "CAPTIONS",
        "",
        engine,
        String::new(),
        Default::default(),
    )
    .await;
    if result.is_ok() {
        ticket.transition(SessionState::Outputting);
        ticket.transition(SessionState::Complete);
    } else {
        ticket.transition(SessionState::Error);
    }
    speech(result.map(|v| v.text))
}

pub fn connect(
    ui: &CaptionsWindow,
    settings_ui: &SettingsWindow,
    capture: CaptureService,
    engine: Arc<Option<LocalEngine>>,
    settings: Arc<Mutex<Settings>>,
    store: Arc<HistoryStore>,
) {
    meeting::connect(ui);
    let generation = Arc::new(AtomicU64::new(0));
    let finish = Arc::new(AtomicU64::new(0));
    let task = Arc::new(Mutex::new(None::<tokio::task::AbortHandle>));
    let stop: Arc<dyn Fn()> = Arc::new({
        let weak = ui.as_weak();
        let generation = generation.clone();
        let finish = finish.clone();
        let task = task.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            if !ui.get_running() {
                return;
            }
            // Only a local meeting may finish transcribing after Stop. Never
            // submit queued packets to a remote service after stopping captions.
            if ui.get_meeting() && !ui.get_stopping() {
                finish.store(generation.load(Ordering::Acquire), Ordering::Release);
                ui.set_stopping(true);
                ui.set_status("Завершаю распознавание последних фраз…".into());
                return;
            }
            generation.fetch_add(1, Ordering::AcqRel);
            if let Some(task) = task.lock().unwrap().take() {
                task.abort();
            }
            ui.set_running(false);
            ui.set_stopping(false);
            ui.set_status(
                if ui.get_meeting() {
                    "Обработка прервана. Последние фразы могли не попасть в стенограмму."
                } else {
                    "Субтитры остановлены"
                }
                .into(),
            );
        }
    });
    ui.on_stop({
        let stop = stop.clone();
        move || stop()
    });
    ui.window().on_close_requested({
        let weak = ui.as_weak();
        move || {
            if weak.upgrade().is_some_and(|ui| !ui.get_stopping()) {
                stop();
            }
            slint::CloseRequestResponse::HideWindow
        }
    });
    let open = |meeting: bool| {
        let weak = ui.as_weak();
        let state = settings.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                ui.invoke_select_mode(meeting);
                if !ui.get_running() {
                    ui.set_translate(state.lock().unwrap().captions_translate);
                    ui.set_confirm_clear(false);
                }
                ui.window().set_minimized(false);
                let _ = ui.show();
            }
        }
    };
    settings_ui.on_open_captions(open(false));
    settings_ui.on_open_meeting(open(true));
    ui.on_save_options({
        let store = store.clone();
        let weak = ui.as_weak();
        let state = settings.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                let mut next = state.lock().unwrap().clone();
                next.captions_translate = ui.get_translate();
                match next.save(&store) {
                    Ok(()) => *state.lock().unwrap() = next,
                    Err(e) => ui.set_status(e.to_string().into()),
                }
            }
        }
    });
    ui.on_start({
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let meeting = ui.get_meeting();
            let group_voices = meeting && ui.get_auto_speakers();
            if ui.get_running()
                || ui.get_exporting()
                || (meeting && slint::Model::row_count(&ui.get_lines()) > 0)
            {
                return;
            }
            let config = match caption_settings(
                settings.lock().unwrap().clone(),
                ui.get_translate(),
                meeting,
                &store,
            ) {
                Ok(config) => config,
                Err(error) => {
                    ui.set_status(error.to_string().into());
                    return;
                }
            };
            if config.use_local_engine
                && !engine
                    .as_ref()
                    .as_ref()
                    .is_some_and(|e| e.for_model(config.local_asr_model).is_installed())
            {
                ui.set_status("Установите локальную модель в настройках распознавания".into());
                return;
            }
            let (subscription, ready) = match capture.subscribe() {
                Ok(pair) => pair,
                Err(error) => {
                    ui.set_status(error.to_string().into());
                    return;
                }
            };
            let epoch = generation.fetch_add(1, Ordering::AcqRel) + 1;
            ui.set_running(true);
            ui.set_transcript("".into());
            ui.set_notice("".into());
            ui.set_status(
                if meeting {
                    "Встреча • системный звук • только локально"
                } else if config.use_local_engine {
                    if config.translate_enabled {
                        "Локальное распознавание • перевод выбранным сервисом"
                    } else {
                        "Локальное распознавание"
                    }
                } else {
                    "Системный звук обрабатывает выбранный сервис распознавания"
                }
                .into(),
            );
            let gen_reader = generation.clone();
            let finish = finish.clone();
            let (tx, mut rx) = mpsc::channel(6);
            let reader = std::thread::Builder::new()
                .name("molvi-captions".into())
                .spawn(move || {
                    let result = ready
                        .wait_blocking()
                        .and_then(|_| read_audio(subscription, &tx, &gen_reader, &finish, epoch));
                    if let Err(error) = result {
                        let _ = tx.blocking_send(Err(error));
                    }
                });
            if let Err(error) = reader {
                ui.set_running(false);
                ui.set_status(error.to_string().into());
                return;
            }
            let weak = weak.clone();
            let engine = engine.clone();
            let generation = generation.clone();
            let job = tokio::spawn(async move {
                let sessions = SessionCoordinator::default();
                let mut speakers = diarization::Diarizer::default();
                let mut lines = std::collections::VecDeque::new();
                let mut count = 0;
                let mut status = if meeting {
                    "Встреча завершена"
                } else {
                    "Субтитры остановлены"
                }
                .to_owned();
                'session: while let Some(packet) = rx.recv().await {
                    let (seconds, audio) = match packet {
                        Ok(packet) => packet,
                        Err(err) => {
                            status = err.to_string();
                            break;
                        }
                    };
                    let turns = if group_voices {
                        match tokio::task::spawn_blocking(move || diarization::turns(audio)).await {
                            Ok(turns) => turns,
                            Err(_) => {
                                status =
                                    "Не удалось разделить голоса. Отключите группировку.".into();
                                break;
                            }
                        }
                    } else {
                        vec![diarization::Turn::unlabelled(audio)]
                    };
                    for turn in turns {
                        let seconds = seconds + (turn.offset / TARGET_SAMPLE_RATE as usize) as u64;
                        let text = match transcribe(turn.audio, &sessions, &config, engine.clone())
                            .await
                        {
                            Ok(Some(text)) => text,
                            Ok(None) => continue,
                            Err(err) => {
                                status = err.to_string();
                                break 'session;
                            }
                        };
                        let voice = speakers.assign(turn.voice).unwrap_or_default();
                        lines.push_back(if voice > 0 {
                            format!("Голос {voice} · {text}")
                        } else {
                            text.clone()
                        });
                        if lines.len() > 4 {
                            lines.pop_front();
                        }
                        let message = lines.iter().cloned().collect::<Vec<_>>().join("\n");
                        let current = generation.clone();
                        if weak
                            .upgrade_in_event_loop(move |ui| {
                                if current.load(Ordering::Acquire) != epoch {
                                    return;
                                }
                                if meeting {
                                    ui.invoke_received(seconds as i32, text.into(), voice as i32);
                                }
                                ui.set_transcript(message.into());
                            })
                            .is_err()
                        {
                            return;
                        }
                        count += 1;
                        if meeting && count >= meeting::MAX_LINES {
                            status =
                            "Достигнут лимит в 12 000 реплик. Сохраните встречу и начните новую."
                                .into();
                            break 'session;
                        }
                    }
                }
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    if generation.load(Ordering::Acquire) == epoch {
                        ui.set_running(false);
                        ui.set_stopping(false);
                        ui.set_status(status.into());
                    }
                });
            });
            *task.lock().unwrap() = Some(job.abort_handle());
        }
    });
}

fn caption_settings(
    mut settings: Settings,
    translate: bool,
    meeting: bool,
    store: &HistoryStore,
) -> anyhow::Result<Settings> {
    if meeting {
        settings.use_local_engine = true;
        settings.pass_vocab_to_llm = false;
        settings.remove_fillers = false;
    } else if !settings.active_scenario.is_empty() {
        let scenario = store
            .scenarios()?
            .into_iter()
            .find(|s| s.id == settings.active_scenario)
            .ok_or_else(|| anyhow::anyhow!("Выбранный сценарий не найден"))?;
        scenario.apply_privacy(&mut settings)?;
        anyhow::ensure!(
            !(scenario.local_only && translate && !settings.translation_backend.is_local()),
            "Локальные субтитры требуют локальный сервер перевода"
        );
    }
    settings.translate_enabled = translate && !meeting;
    settings.ai_polish_enabled = false;
    settings.active_scenario.clear();
    Ok(settings)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn captions_preserve_local_scenario_privacy() {
        let store = HistoryStore::open_in_memory().unwrap();
        let mut s = Settings {
            active_scenario: "local".into(),
            use_local_engine: false,
            ..Settings::default()
        };
        assert!(
            caption_settings(s.clone(), false, false, &store)
                .unwrap()
                .use_local_engine
        );
        assert!(caption_settings(s.clone(), true, false, &store).is_err());
        s.translation_backend = molvi_core::TranslationBackend::Local;
        assert!(
            caption_settings(s, true, false, &store)
                .unwrap()
                .translate_enabled
        );
    }

    #[test]
    fn meeting_refuses_cloud_even_with_configured_provider() {
        let store = HistoryStore::open_in_memory().unwrap();
        let settings = Settings {
            active_scenario: "polish".into(),
            ai_polish_enabled: true,
            use_local_engine: false,
            stt_url: "https://example.test".into(),
            pass_vocab_to_llm: true,
            ..Settings::default()
        };
        let s = caption_settings(settings, true, true, &store).unwrap();
        assert!(!s.ai_polish_enabled && !s.translate_enabled && !s.pass_vocab_to_llm);
        assert!(s.active_scenario.is_empty());
        assert_eq!(
            s.resolve_stt_engine(false, true),
            molvi_core::EngineResolution::LocalModelMissing
        );
    }

    #[test]
    fn speech_noise_speech_continues_but_actual_errors_stop() {
        let lines = [
            Ok("Речь".into()),
            Err(crate::coordinator::NoSpeech.into()),
            Ok("  ".into()),
            Ok("Продолжение".into()),
        ]
        .into_iter()
        .map(speech)
        .collect::<anyhow::Result<Vec<_>>>()
        .unwrap();
        assert_eq!(
            lines.into_iter().flatten().collect::<Vec<_>>(),
            ["Речь", "Продолжение"]
        );
        assert!(speech(Err(anyhow::anyhow!("real error"))).is_err());
    }
}
