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

// Pause only speculative inference. Keep every sample for final recognition.
// After speech, finish one revision with the VAD's 320 ms of right padding.
// Low but nonzero input gets a periodic probe so faint voices cannot stall.
#[derive(Default)]
struct DraftActivity {
    scanned: usize,
    last_signal: usize,
    last_nonzero: usize,
}
impl DraftActivity {
    fn needs_update(&mut self, audio: &VecDeque<f32>, count: usize, published: usize) -> bool {
        for (i, &v) in audio.range(self.scanned..count).enumerate() {
            if v != 0.0 {
                self.last_nonzero = self.scanned + i + 1;
                if v.abs() > 16.0 / 32768.0 {
                    self.last_signal = self.last_nonzero;
                }
            }
        }
        self.scanned = count;
        published == 0
            || (self.last_signal != 0 && published < self.last_signal + 5120)
            || (self.last_nonzero > published
                && (count == DRAFT_WINDOW || count - published >= 16000))
    }
}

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

// Accelerate cheap revisions only. Keep the existing backoff for slow
// devices, silence and the first probe in each new window.
fn next_update(step: Duration, elapsed: Duration, has_text: bool) -> Duration {
    let normal = step.saturating_sub(elapsed).max(elapsed / 2);
    if has_text {
        let fast = Duration::from_millis(220)
            .saturating_sub(elapsed)
            .max(elapsed);
        fast.min(normal)
    } else {
        normal
    }
}

/// Measure literal text with the overlay font. Lay out forward so appending
/// a word does not move earlier line breaks. Only retain the last four rows.
pub(crate) fn preview_lines(
    prefix: &str,
    suffix: &str,
    mut fits: impl FnMut(&str) -> bool,
) -> Vec<crate::PreviewLine> {
    let full = format!("{prefix}{suffix}");
    let mut rows = VecDeque::new();
    let mut start = full
        .char_indices()
        .rev()
        .nth(600)
        .map_or(0, |(i, c)| i + c.len_utf8());
    while start < full.len() {
        let rest = full[start..].trim_start();
        if rest.is_empty() {
            break;
        }
        start = full.len() - rest.len();
        let paragraph = rest.split(['\r', '\n']).next().unwrap();
        let ends: Vec<_> = paragraph
            .char_indices()
            .take(128)
            .map(|(i, c)| i + c.len_utf8())
            .collect();
        let count = ends.partition_point(|&n| fits(&paragraph[..n])).max(1);
        let mut len = ends[count - 1];
        if len < paragraph.len() && !paragraph[len..].starts_with(char::is_whitespace) {
            if let Some(space) = paragraph[..len].rfind(char::is_whitespace) {
                len = space;
            }
        }
        let line = paragraph[..len].trim_end();
        let split = prefix.len().saturating_sub(start).min(line.len());
        if rows.len() == 4 {
            rows.pop_front();
        }
        rows.push_back(crate::PreviewLine {
            prefix: line[..split].into(),
            suffix: line[split..].into(),
        });
        start += len;
    }
    rows.into()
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
        let mut activity = DraftActivity::default();
        let mut last_preview_len = 0;
        let mut quick_update = false;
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
                let mut buffer = samples.lock().unwrap();
                let mut count = buffer.len().min(DRAFT_WINDOW);
                let first = early && empty_attempts == 0 && previous.is_empty();
                if first && count < 8_000 {
                    // Bound the first v4 input to a reproducible acoustic
                    // window. Leave all samples in the buffer for refinement.
                    count = count.min(FIRST_DRAFT_MS as usize * 16);
                }
                let minimum = if quick_update {
                    3_040 // 190 ms, allowing for capture jitter.
                } else {
                    draft_schedule(empty_attempts, !early || !previous.is_empty()).1
                };
                if alive.load(Ordering::Acquire)
                    && count != DRAFT_WINDOW
                    && count.saturating_sub(last_preview_len) < minimum
                {
                    interval = if first {
                        Duration::from_millis(10)
                    } else {
                        RETRY_DELAY
                    };
                    continue;
                }
                if alive.load(Ordering::Acquire)
                    && !activity.needs_update(&buffer, count, last_preview_len)
                {
                    if count == DRAFT_WINDOW {
                        // Keep the last settled text and release this silent tail.
                        buffer.drain(..count);
                        committed.clone_from(&previous);
                        last_preview_len = 0;
                        quick_update = false;
                        activity = DraftActivity::default();
                    }
                    interval = RETRY_DELAY;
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
                    quick_update = !text.is_empty() && count != DRAFT_WINDOW;
                    interval = next_update(step, elapsed, quick_update);
                    let draft = if text.is_empty() {
                        committed.clone()
                    } else if committed.is_empty() {
                        text.to_owned()
                    } else {
                        format!("{committed} {text}")
                    };
                    if count == DRAFT_WINDOW {
                        samples.lock().unwrap().drain(..count);
                        activity = DraftActivity::default();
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
    fn updates_speed_up_after_text_and_back_off_on_slow_inference() {
        let ms = Duration::from_millis;
        assert_eq!(next_update(DRAFT_STEP, ms(30), true), ms(190));
        assert_eq!(next_update(DRAFT_STEP, ms(180), true), ms(180));
        assert_eq!(next_update(DRAFT_STEP, ms(450), true), ms(225));
        assert_eq!(next_update(DRAFT_STEP, ms(30), false), ms(370));
        assert_eq!(next_update(ms(120), ms(30), false), ms(90));
    }

    #[test]
    fn pause_waits_for_tail_and_resumes_on_new_speech() {
        let mut gate = DraftActivity::default();
        let mut audio = VecDeque::from(vec![0.1; 6000]);
        assert!(gate.needs_update(&audio, 6000, 0));
        audio.extend([0.0; 12000]);
        assert!(gate.needs_update(&audio, 12000, 6000));
        assert!(!gate.needs_update(&audio, 18000, 12000));
        audio.extend([0.005; 3200]);
        assert!(gate.needs_update(&audio, audio.len(), 12000));
        // Busy inference must not consume the pending update.
        assert!(gate.needs_update(&audio, audio.len(), 12000));
    }

    #[test]
    fn silent_window_skips_repeats_but_faint_audio_is_rechecked() {
        let mut gate = DraftActivity::default();
        let mut audio = VecDeque::from(vec![0.0; DRAFT_WINDOW]);
        assert!(gate.needs_update(&audio, 6000, 0));
        assert!(!gate.needs_update(&audio, 30000, 6000));
        audio[31000] = 0.0001;
        assert!(gate.needs_update(&audio, 32000, 6000));
        assert!(!gate.needs_update(&audio, DRAFT_WINDOW, 32000));
    }

    /// Replay one 16 kHz mono PCM16 clip on a virtual capture clock.
    /// Include actual model time, exclude UI rendering and driver latency.
    #[cfg(feature = "local-ai")]
    #[tokio::test]
    #[ignore = "requires installed GigaAM v4 and MOLVI_TEST_PCM"]
    async fn compare_draft_cadence() -> anyhow::Result<()> {
        let pcm = std::fs::read(std::env::var("MOLVI_TEST_PCM")?)?;
        let audio: Vec<_> = pcm
            .chunks_exact(2)
            .take(DRAFT_WINDOW)
            .map(|pair| i16::from_le_bytes([pair[0], pair[1]]) as f32 / 32768.0)
            .collect();
        let settings = Settings {
            local_asr_model: LocalAsrModel::GigaAmV4,
            local_device: molvi_core::settings::LocalDevice::Cpu,
            ..Default::default()
        };
        let engine = Arc::new(Some(
            LocalEngine::new()?.for_model(settings.local_asr_model),
        ));
        let infer = |n| {
            crate::coordinator::preview_transcribe(engine.clone(), audio[..n].to_vec(), &settings)
        };
        let first = FIRST_DRAFT_MS as usize * 16;
        assert!(audio.len() >= first);
        assert!(!infer(first).await?.unwrap().trim().is_empty());
        let buffer = VecDeque::from(audio.clone());
        let final_text = infer(audio.len()).await?.unwrap();
        for (adaptive, pause) in [(false, false), (true, false), (true, true)] {
            let mut gate = DraftActivity::default();
            let mut published = 0;
            let mut calls = 0;
            let mut at = Duration::from_millis(FIRST_DRAFT_MS);
            let mut previous = String::new();
            let mut revisions = Vec::new();
            let mut busy = Duration::ZERO;
            while at.as_millis() as usize * 16 <= audio.len() {
                let started = Instant::now();
                let count = at.as_millis() as usize * 16;
                if pause && !gate.needs_update(&buffer, count, published) {
                    at += RETRY_DELAY;
                    continue;
                }
                let text = infer(count).await?.unwrap();
                published = count;
                calls += 1;
                let elapsed = started.elapsed();
                busy += elapsed;
                at += elapsed;
                if !text.trim().is_empty() && previous != text {
                    revisions.push(at.as_millis());
                    previous.clone_from(&text);
                }
                at += next_update(DRAFT_STEP, elapsed, adaptive && !text.trim().is_empty());
            }
            let last_matches_full = previous.trim() == final_text.trim();
            println!(
                "adaptive={adaptive} pause={pause} calls={calls} last_matches_full={last_matches_full} busy_ms={} revisions_ms={revisions:?}",
                busy.as_millis()
            );
        }
        Ok(())
    }

    #[test]
    fn overlay_tracks_the_end_across_windows_and_unbroken_words() {
        for words in [60, 120, 480, 2000] {
            let prefix = "пример ".repeat(words);
            let rows = preview_lines(&prefix, "последнее слово", |s| {
                s.chars().count() <= 16
            });
            assert_eq!(rows.len(), 4);
            assert_eq!(rows.last().unwrap().suffix, "последнее слово");
        }
        let rows = preview_lines("", &format!("{}XYZ", "я".repeat(900)), |s| {
            s.chars().count() <= 10
        });
        assert!(rows.last().unwrap().suffix.ends_with("XYZ"));
        assert!(preview_lines("", "", |_| true).is_empty());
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
