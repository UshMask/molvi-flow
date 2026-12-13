//! Bounded local draft, independent of final transcript and never sent to a provider.
use crate::PreviewWindow;
use molvi_core::{
    capture::CaptureService,
    local_engine::{EMPTY_DRAFT_RETRY_MS, FIRST_DRAFT_MS},
    session::{SessionState, SessionTicket},
    LocalAsrModel, LocalEngine, Settings,
};
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

const DRAFT_WINDOW: usize = 12 * 16_000;
const MIN_NEW_SAMPLES: usize = 5_600; // 350 ms at 16 kHz.
const DRAFT_STEP: Duration = Duration::from_millis(400);
const RETRY_DELAY: Duration = Duration::from_millis(80);

/// Only preload an installed local model. No recording, provider calls,
/// credential lookup or downloads. The coordinator never queues speculative
/// work when final recognition is using the model.
pub fn preload(engine: &Option<LocalEngine>, settings: &Settings) {
    if settings.live_preview
        && settings.microphone_enabled
        && engine
            .as_ref()
            .is_some_and(|e| e.for_model(settings.local_asr_model).is_installed())
    {
        crate::coordinator::warm_preview(engine, settings);
    }
}

fn draft_schedule(empty_attempts: usize, published: bool) -> (Duration, usize) {
    let ms = match (published, empty_attempts) {
        (false, 0) => FIRST_DRAFT_MS,
        (false, 1..=2) => EMPTY_DRAFT_RETRY_MS,
        _ => return (DRAFT_STEP, MIN_NEW_SAMPLES),
    };
    (Duration::from_millis(ms), (ms * 16) as usize)
}

/// Keep only a few screens of text in the overlay. Compare before trimming so
/// scrolling an old line away does not highlight all remaining words.
fn visible_revision<'a>(previous: &str, next: &'a str) -> (&'a str, &'a str) {
    let matched = previous
        .chars()
        .zip(next.chars())
        .take_while(|(a, b)| a == b)
        .map(|(_, ch)| ch.len_utf8())
        .sum::<usize>();
    let stable = if next[matched..].starts_with(char::is_whitespace) || matched == next.len() {
        matched
    } else {
        next[..matched]
            .trim_end_matches(|c: char| !c.is_whitespace())
            .len()
    };
    let start = next.char_indices().rev().nth(600).map_or(0, |(cut, ch)| {
        let start = cut + ch.len_utf8();
        next[start..]
            .find(char::is_whitespace)
            .map_or(start, |offset| {
                next.len() - next[start + offset..].trim_start().len()
            })
    });
    let stable = stable.max(start);
    (&next[start..stable], &next[stable..])
}

struct ReaderLifetime(Arc<AtomicBool>);
impl Drop for ReaderLifetime {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

pub fn start(
    ticket: SessionTicket,
    capture: CaptureService,
    engine: Arc<Option<LocalEngine>>,
    ui: slint::Weak<PreviewWindow>,
) {
    if !ticket.settings.live_preview {
        return;
    }
    if !engine.as_ref().as_ref().is_some_and(|engine| {
        engine
            .for_model(ticket.settings.local_asr_model)
            .is_installed()
    }) {
        if let Some(ui) = ui.upgrade() {
            ui.set_status(
                "Запись идёт. Для текста во время записи установите локальную модель.".into(),
            );
        }
        return;
    }
    // Overlap cold model loading with the first audio frames.
    crate::coordinator::warm_preview(&engine, &ticket.settings);
    let samples = Arc::new(Mutex::new(VecDeque::<f32>::new()));
    let (subscription, ready) = match capture.subscribe() {
        Ok(value) => value,
        Err(error) => {
            tracing::warn!("Cannot subscribe to live preview audio: {error}");
            if let Some(ui) = ui.upgrade() {
                ui.set_status("Черновик недоступен. Полный текст появится после записи.".into());
            }
            return;
        }
    };
    let alive = Arc::new(AtomicBool::new(true));
    let reader_alive = alive.clone();
    let collecting = ticket.clone();
    let buffer = samples.clone();
    let reader = std::thread::Builder::new()
        .name("molvi-preview-audio".into())
        .spawn(move || {
            let _lifetime = ReaderLifetime(reader_alive);
            if ready.wait_blocking().is_err() {
                return;
            }
            while collecting.state() == Some(SessionState::Recording) {
                match subscription.recv_timeout(Duration::from_millis(100)) {
                    Ok(Some(frame)) => {
                        let mut samples = buffer.lock().unwrap();
                        if samples.len() + frame.len() > 2 * DRAFT_WINDOW {
                            // Stop the draft rather than silently omit audio from it.
                            break;
                        }
                        samples.extend(frame);
                    }
                    Ok(None) => {}
                    Err(_) => break,
                }
            }
        });
    if let Err(error) = reader {
        tracing::warn!("Cannot start live preview reader: {error}");
        if let Some(ui) = ui.upgrade() {
            ui.set_status("Черновик недоступен. Полный текст появится после записи.".into());
        }
        return;
    }
    tokio::spawn(async move {
        let mut committed = String::new();
        let mut last_preview_len = 0;
        let mut previous = String::new();
        let mut empty_attempts = 0;
        // The short prefix was evaluated against the v4 CTC frontend only.
        let early = ticket.settings.local_asr_model == LocalAsrModel::GigaAmV4;
        let mut interval = draft_schedule(0, !early).0;
        loop {
            tokio::time::sleep(interval).await;
            if ticket.state() != Some(SessionState::Recording) {
                break;
            }
            let started = Instant::now();
            let audio = {
                let buffer = samples.lock().unwrap();
                let mut count = buffer.len().min(DRAFT_WINDOW);
                let first = early && empty_attempts == 0 && previous.is_empty();
                if first && count < 8_000 {
                    // Bound the first v4 input to a reproducible acoustic
                    // window. Leave all samples in the buffer for refinement.
                    count = count.min(FIRST_DRAFT_MS as usize * 16);
                }
                if alive.load(Ordering::Acquire)
                    && count != DRAFT_WINDOW
                    && count.saturating_sub(last_preview_len)
                        < draft_schedule(empty_attempts, !early || !previous.is_empty()).1
                {
                    interval = if first {
                        Duration::from_millis(10)
                    } else {
                        RETRY_DELAY
                    };
                    continue;
                }
                buffer.iter().take(count).copied().collect::<Vec<_>>()
            };
            let count = audio.len();
            let result = if !alive.load(Ordering::Acquire) {
                Err(anyhow::anyhow!("Поток черновика остановлен"))
            } else {
                crate::coordinator::preview_transcribe(engine.clone(), audio, &ticket.settings)
                    .await
            };
            let elapsed = started.elapsed();
            let failed = result.is_err();
            let text = match result {
                Ok(Some(text)) => {
                    let text = text.trim();
                    // Bound extra probes on silence. Once text appears the
                    // full 12-second window returns to its normal cadence.
                    if previous.is_empty() && text.is_empty() {
                        empty_attempts += 1;
                    }
                    let step = draft_schedule(
                        empty_attempts,
                        !early || !previous.is_empty() || !text.is_empty(),
                    )
                    .0;
                    interval = step.saturating_sub(elapsed).max(elapsed / 2);
                    let draft = if text.is_empty() {
                        committed.clone()
                    } else if committed.is_empty() {
                        text.to_owned()
                    } else {
                        format!("{committed} {text}")
                    };
                    if count == DRAFT_WINDOW {
                        samples.lock().unwrap().drain(..count);
                        committed = draft.clone();
                        last_preview_len = 0;
                    } else {
                        last_preview_len = count;
                    }
                    if draft.is_empty() || draft == previous {
                        continue;
                    }
                    draft
                }
                Ok(None) => {
                    interval = RETRY_DELAY;
                    continue;
                }
                Err(error) => {
                    tracing::warn!("Live preview recognition stopped: {error:#}");
                    "Черновик остановлен. Полный текст появится после записи.".to_owned()
                }
            };
            let (prefix, suffix) = visible_revision(&previous, &text);
            let (prefix, suffix) = (prefix.to_owned(), suffix.to_owned());
            if !failed {
                previous.clone_from(&text);
            }
            let current = ticket.clone();
            let ui = ui.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if current.state() == Some(SessionState::Recording) {
                    if let Some(ui) = ui.upgrade() {
                        if failed {
                            ui.set_status(text.into());
                        } else {
                            ui.set_status("".into());
                            ui.invoke_show_revision(prefix.into(), suffix.into());
                            current.first_draft();
                        }
                    }
                }
            });
            if failed {
                break;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn early_probes_stop_after_first_result_or_two_retries() {
        let (first, minimum) = draft_schedule(0, false);
        assert!(first < DRAFT_STEP && minimum == 5920);
        for attempt in 1..=2 {
            assert!(draft_schedule(attempt, false).0 < DRAFT_STEP);
        }
        assert_eq!(draft_schedule(3, false), (DRAFT_STEP, MIN_NEW_SAMPLES));
        assert_eq!(draft_schedule(0, true), (DRAFT_STEP, MIN_NEW_SAMPLES));
    }

    #[test]
    fn only_new_or_corrected_words_change_colour() {
        assert_eq!(
            visible_revision("На связи", "На связи Андрей"),
            ("На связи", " Андрей")
        );
        assert_eq!(visible_revision("На связь", "На связи"), ("На ", "связи"));
        assert_eq!(visible_revision("", "Привет"), ("", "Привет"));
        let previous = "фраза ".repeat(160);
        let next = format!("{previous}конец");
        let (prefix, suffix) = visible_revision(&previous, &next);
        assert!(prefix.starts_with("фраза") && prefix.chars().count() < 600);
        assert_eq!(suffix, "конец");
    }
}
