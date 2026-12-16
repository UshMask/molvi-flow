//! Offline paired CPU/Auto evaluation, with no database access or text in the report.
//! See docs/ASR-BENCHMARK.md.
use anyhow::{ensure, Context, Result};
use molvi_core::local_engine::{EMPTY_DRAFT_RETRY_MS, FIRST_DRAFT_MS};
use molvi_core::{
    LocalAsrModel, LocalDevice, LocalEngine, TextRuleOptions, TextRules, LOCAL_ASR_LANGUAGES,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::{Component, Path};
use std::time::{Duration, Instant};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    #[serde(default)]
    vocabulary: String,
    clips: Vec<Clip>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Clip {
    wav: String,
    reference: String,
}

struct Sample {
    audio: Vec<f32>,
    reference: String,
}

fn wav(bytes: &[u8]) -> Result<Vec<f32>> {
    ensure!(
        bytes.len() >= 44 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WAVE",
        "Expected WAV"
    );
    let length = u32::from_le_bytes(bytes[4..8].try_into()?) as usize;
    ensure!(length == bytes.len() - 8, "Invalid RIFF length");
    let mut chunks = &bytes[12..];
    let mut pcm = None;
    let mut format = false;
    while !chunks.is_empty() {
        ensure!(chunks.len() >= 8, "Short WAV header");
        let length = u32::from_le_bytes(chunks[4..8].try_into()?) as usize;
        let padded = length + (length % 2);
        ensure!(padded <= chunks.len() - 8, "Truncated WAV chunk");
        let data = &chunks[8..8 + length];
        match &chunks[..4] {
            b"fmt " => {
                // PCM, mono, 16000 Hz, 32000 B/s, two bytes per frame, 16 bits.
                ensure!(
                    !format
                        && data
                            .starts_with(&[1, 0, 1, 0, 128, 62, 0, 0, 0, 125, 0, 0, 2, 0, 16, 0]),
                    "Use 16 kHz mono PCM16"
                );
                format = true;
            }
            b"data" => {
                ensure!(
                    pcm.is_none() && length > 0 && length.is_multiple_of(2),
                    "Invalid PCM data"
                );
                pcm = Some(data);
            }
            _ => {}
        }
        chunks = &chunks[8 + padded..];
    }
    ensure!(format, "Missing fmt chunk");
    let data = pcm.context("Missing PCM data")?;
    let audio: Vec<_> = data
        .chunks_exact(2)
        .map(|p| i16::from_le_bytes([p[0], p[1]]) as f32 / 32768.)
        .collect();
    ensure!(
        molvi_core::audio::has_audio_signal(&audio),
        "No audio signal"
    );
    Ok(audio)
}

fn load(path: &Path) -> Result<(Vec<Sample>, String)> {
    ensure!(
        std::fs::metadata(path)?.len() <= 2_000_000,
        "Manifest exceeds 2 MB"
    );
    let input = std::fs::read_to_string(path)?;
    let manifest: Manifest =
        serde_json::from_str(input.trim_start_matches('\u{feff}')).map_err(|e| {
            anyhow::anyhow!(
                "Invalid manifest at line {}, column {}",
                e.line(),
                e.column()
            )
        })?;
    ensure!(!manifest.clips.is_empty(), "No clips");
    let base = path
        .parent()
        .context("Invalid manifest path")?
        .canonicalize()?;
    let mut bytes = 0;
    let mut samples = Vec::new();
    for (index, clip) in manifest.clips.into_iter().enumerate() {
        let read = || -> Result<Sample> {
            let filename = Path::new(&clip.wav);
            ensure!(
                filename
                    .components()
                    .all(|c| matches!(c, Component::Normal(_) | Component::CurDir)),
                "Use relative paths within the dataset"
            );
            let file = base.join(filename).canonicalize()?;
            ensure!(file.starts_with(&base) && file.is_file(), "Invalid file");
            let size = file.metadata()?.len();
            ensure!(
                size <= 10_000_000 && bytes + size <= 128_000_000,
                "Audio exceeds 10 MB per clip or 128 MB in total"
            );
            bytes += size;
            ensure!(
                clip.reference.chars().any(char::is_alphanumeric)
                    && clip.reference.chars().count() <= 8_000,
                "Invalid reference"
            );
            Ok(Sample {
                audio: wav(&std::fs::read(file)?)?,
                reference: clip.reference,
            })
        };
        samples.push(read().with_context(|| format!("Clip {}", index + 1))?);
    }
    Ok((samples, manifest.vocabulary))
}

use molvi_core::accuracy::Metrics;
fn distribution(mut times: Vec<f64>) -> Value {
    times.sort_by(f64::total_cmp);
    let at = |percent: usize| times[(times.len() * percent).div_ceil(100) - 1];
    json!({"p50_ms":at(50),"p95_ms":at(95)})
}

fn elapsed(started: Instant) -> f64 {
    started.elapsed().as_secs_f64() * 1000.
}

#[derive(Default)]
struct Drafts {
    times: Vec<f64>,
    prefix_matches: usize,
    no_result: usize,
    calls: usize,
}

fn normalized(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect()
}

fn prefix_sweep(engine: &LocalEngine, language: &str, samples: &[Sample]) -> Result<Value> {
    let transcribe =
        |audio: &[f32]| engine.transcribe_samples_with_language(audio, LocalDevice::Cpu, language);
    let final_texts = samples
        .iter()
        .map(|clip| transcribe(&clip.audio).map(|s| normalized(&s)))
        .collect::<Result<Vec<_>>>()?;
    let mut rows = Vec::new();
    for ms in [
        240, 280, 300, 320, 340, 350, 360, 370, 380, 390, 400, 420, 440, 460, 480, 520, 560, 600,
        640,
    ] {
        let mut matched = 0;
        let mut missing = 0;
        let mut wrong = 0;
        for (clip, complete) in samples.iter().zip(&final_texts) {
            let Some(prefix) = clip.audio.get(..16 * ms) else {
                missing += 1;
                continue;
            };
            let text = normalized(&transcribe(prefix)?);
            if text.is_empty() {
                missing += 1;
            } else if complete.starts_with(&text) {
                matched += 1;
            } else {
                wrong += 1;
            }
        }
        rows.push(json!({"ms":ms, "matched":matched, "wrong":wrong, "missing":missing}));
    }
    Ok(json!(rows))
}

impl Drafts {
    fn report(self) -> Value {
        let count = self.times.len();
        let latency = (!self.times.is_empty()).then(|| distribution(self.times));
        json!({"latency":latency, "nonempty":count, "missing":self.no_result,
            "matching_final_prefix": self.prefix_matches,"calls":self.calls})
    }

    // Pace the replay by the clock and expose only samples available at each
    // tick. The clock stops at a nonempty hypothesis, not an engine call.
    fn replay(
        &mut self,
        audio: &[f32],
        final_text: &str,
        early: bool,
        infer: impl Fn(&[f32]) -> Result<String>,
    ) -> Result<()> {
        let start = Instant::now();
        let mut delay = Duration::from_millis(if early { FIRST_DRAFT_MS } else { 400 });
        for attempt in 0..10 {
            std::thread::sleep(delay);
            let started = Instant::now();
            let mut count = (start.elapsed().as_millis() as usize) * 16;
            if early && attempt == 0 && count < 8_000 {
                count = count.min(FIRST_DRAFT_MS as usize * 16);
            }
            if count > audio.len() {
                break;
            }
            let text = infer(&audio[..count])?;
            self.calls += 1;
            if !text.trim().is_empty() {
                self.times.push(elapsed(start));
                let prefix = normalized(&text);
                self.prefix_matches +=
                    usize::from(!prefix.is_empty() && normalized(final_text).starts_with(&prefix));
                return Ok(());
            }
            let step = if early && attempt < 2 {
                EMPTY_DRAFT_RETRY_MS
            } else {
                400
            };
            let inference = started.elapsed();
            delay = Duration::from_millis(step)
                .saturating_sub(inference)
                .max(inference / 2);
        }
        self.no_result += 1;
        Ok(())
    }
}

fn measure(
    engine: &LocalEngine,
    device: LocalDevice,
    language: &str,
    samples: &[Sample],
    vocabulary: &str,
    replay: bool,
) -> Result<Value> {
    engine.unload();
    let start = Instant::now();
    engine.ensure_loaded_on(device)?;
    let load_ms = elapsed(start);
    let infer =
        |clip: &Sample| engine.transcribe_samples_with_language(&clip.audio, device, language);
    let start = Instant::now();
    infer(&samples[0])?;
    let warmup_ms = elapsed(start);

    let mut raw = Metrics::default();
    let mut rules = Metrics::default();
    let mut dictionary = Metrics::default();
    let mut times = Vec::new();
    let mut rules_times = Vec::new();
    let mut dictionary_times = Vec::new();
    let mut baseline = Drafts::default();
    let mut revised = Drafts::default();
    for (index, clip) in samples.iter().enumerate() {
        let start = Instant::now();
        let text = infer(clip).with_context(|| format!("Clip {}", index + 1))?;
        times.push(elapsed(start));
        let start = Instant::now();
        let fixed = TextRules::apply(&text);
        rules_times.push(elapsed(start));
        raw.add(&clip.reference, &text);
        rules.add(&clip.reference, &fixed);
        if !vocabulary.trim().is_empty() {
            let start = Instant::now();
            let custom = TextRules::apply_full(&text, TextRuleOptions::default(), vocabulary);
            dictionary_times.push(elapsed(start));
            dictionary.add(&clip.reference, &custom);
        }
        if replay {
            for early in [index % 2 == 0, index % 2 != 0] {
                let drafts = if early { &mut revised } else { &mut baseline };
                drafts.replay(&clip.audio, &text, early, |samples| {
                    engine.transcribe_samples_with_language(samples, device, language)
                })?;
            }
        }
    }
    let dict = (!dictionary_times.is_empty()).then(
        || json!({"quality":dictionary.result(),"postprocessing":distribution(dictionary_times)}),
    );
    Ok(json!({
        "requested":format!("{device:?}"), "provider":engine.execution_provider(),
        "load_ms":load_ms, "warmup_ms":warmup_ms,
        "asr":distribution(times), "raw":raw.result(),
        "rules":{"quality":rules.result(),"postprocessing":distribution(rules_times)},
        "rules_plus_dictionary":dict,
        "first_draft":replay.then(|| json!({"original":baseline.report(),"revised":revised.report(),
            "first_ms":FIRST_DRAFT_MS,"retry_ms":EMPTY_DRAFT_RETRY_MS})),
    }))
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let manifest = args.next().context("Expected a JSON manifest")?;
    let model = match args.next().as_deref().unwrap_or("v3") {
        "v3" => LocalAsrModel::GigaAmV3,
        "v4" => LocalAsrModel::GigaAmV4,
        "v4-rnnt" => LocalAsrModel::V4Rnnt,
        "v4-fp32" => LocalAsrModel::V4Fp32,
        "multilingual-v2" => LocalAsrModel::MultilingualV2,
        _ => anyhow::bail!("Unknown model"),
    };
    let language = args.next().unwrap_or_else(|| "auto".into());
    ensure!(
        LOCAL_ASR_LANGUAGES
            .iter()
            .any(|(code, _)| *code == language),
        "Unknown language"
    );
    let (samples, vocabulary) = load(Path::new(&manifest))?;
    let duration = samples.iter().map(|s| s.audio.len()).sum::<usize>() as f64 / 16_000.;
    let mut report =
        json!({"clips": samples.len(),"seconds":duration,"model":model.id(),"language":language});
    let mode = args.next();
    match mode.as_deref() {
        None | Some("--compare") | Some("--hybrid") | Some("--strict") => {
            let engine = LocalEngine::new()?.for_model(model);
            ensure!(engine.is_installed(), "Install this model in the app first");
            match mode.as_deref() {
                Some("--hybrid") => {
                    report["hybrid"] = measure(
                        &engine.for_hybrid_benchmark(),
                        LocalDevice::Auto,
                        &language,
                        &samples,
                        &vocabulary,
                        true,
                    )?;
                    report["hybrid"]["requested"] = json!("DirectML + CPU");
                }
                Some("--strict") => {
                    report["strict"] = measure(
                        &engine,
                        LocalDevice::DirectMl,
                        &language,
                        &samples,
                        &vocabulary,
                        true,
                    )?;
                }
                _ => {
                    for (name, device) in [("cpu", LocalDevice::Cpu), ("auto", LocalDevice::Auto)] {
                        report[name] = measure(
                            &engine,
                            device,
                            &language,
                            &samples,
                            &vocabulary,
                            mode.is_some(),
                        )?;
                    }
                }
            }
        }
        Some("--decoders" | "--quality") => {
            let quality = mode.as_deref() == Some("--quality");
            let path = args.next().unwrap_or_default();
            let engine = LocalEngine::new()?.for_model(model);
            engine.transcribe_samples_on(&samples[0].audio, LocalDevice::Cpu)?;
            let mut modes = vec![("greedy", None)];
            if matches!(model, LocalAsrModel::GigaAmV4 | LocalAsrModel::V4Fp32) {
                modes.extend([("beam", Some("")), ("context", Some(vocabulary.as_str()))]);
            }
            if quality {
                modes.push(("rnnoise", None));
                if matches!(model, LocalAsrModel::GigaAmV4 | LocalAsrModel::V4Fp32) {
                    modes.push(("kenlm", Some("")));
                    modes.push(("context_kenlm", Some(vocabulary.as_str())));
                    modes.push(("both", Some(vocabulary.as_str())));
                }
            }
            for (label, terms) in modes {
                let opts = molvi_core::FinalOptions {
                    terms,
                    kenlm: matches!(label, "kenlm" | "context_kenlm" | "both")
                        .then_some(path.as_str()),
                    denoise: matches!(label, "rnnoise" | "both"),
                };
                if opts.kenlm.is_some() {
                    engine.transcribe_options(
                        &samples[0].audio,
                        LocalDevice::Cpu,
                        &language,
                        opts,
                    )?;
                }
                let mut raw = Metrics::default();
                let mut fixed = Metrics::default();
                let mut times = Vec::new();
                for sample in &samples {
                    let start = Instant::now();
                    let text = engine.transcribe_options(
                        &sample.audio,
                        LocalDevice::Cpu,
                        &language,
                        opts,
                    )?;
                    times.push(elapsed(start));
                    raw.add(&sample.reference, &text);
                    fixed.add(
                        &sample.reference,
                        &TextRules::apply_full(&text, TextRuleOptions::default(), &vocabulary),
                    );
                }
                report[label] = json!({"raw":raw.result(),"dictionary":fixed.result(),"asr":distribution(times)});
            }
        }
        Some("--prefix-sweep") => {
            report["prefixes"] =
                prefix_sweep(&LocalEngine::new()?.for_model(model), &language, &samples)?;
        }
        Some("--validate") => report["validation_only"] = json!(true),
        _ => anyhow::bail!("Unknown argument"),
    }
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_hypothesis_has_no_latency_and_normalization_keeps_letters() {
        let report = Drafts {
            no_result: 2,
            ..Default::default()
        }
        .report();
        assert_eq!(report["missing"], 2);
        assert_eq!(report["nonempty"], 0);
        assert!(report["latency"].is_null());
        assert_eq!(normalized("  Ёж, а? 42!"), "ёжа42");
    }

    #[test]
    fn wav_requires_mono_pcm16_16000_and_complete_samples() {
        let tone = [0.4, -0.4].repeat(800);
        let mut good = molvi_core::encode_wav(&tone, 16000);
        assert_eq!(wav(&good).unwrap().len(), 1600);
        assert!(wav(&good[..good.len() - 1]).is_err());
        good[22] = 2;
        assert!(wav(&good).is_err());
        assert!(wav(&molvi_core::encode_wav(&tone, 8000)).is_err());
        assert!(wav(&molvi_core::encode_wav(&[0.; 1600], 16000)).is_err());
    }
    #[test]
    fn normalized_corpus_error_is_weighted_by_reference_length() {
        let mut metrics = Metrics::default();
        metrics.add("А, б в", "а б В!");
        metrics.add("я", "");
        let report = metrics.result();
        assert_eq!(report["wer"], 0.25);
        assert_eq!(report["cer"], 0.25);
        assert!(!report.to_string().contains("я"));
        assert_eq!(
            molvi_core::accuracy::distance(&['е', 'ж'], &['ё', 'ж', 'и']),
            2
        );
    }
    #[test]
    fn latency_uses_nearest_ranks() {
        let times = distribution((1..=20).rev().map(f64::from).collect());
        assert_eq!(times["p50_ms"], 10.);
        assert_eq!(times["p95_ms"], 19.);
    }
}
