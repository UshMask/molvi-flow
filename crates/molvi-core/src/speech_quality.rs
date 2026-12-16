//! Optional local final-pass processing. Drafts never open a language model.
use anyhow::{Context, Result};
use kenlm::Model;
use std::path::PathBuf;

pub fn model_path(path: &str) -> Result<PathBuf> {
    let path = path.trim().trim_matches('"');
    let file = if path.is_empty() {
        std::env::current_exe()?.with_file_name("ru.arpa")
    } else {
        PathBuf::from(path)
    };
    anyhow::ensure!(
        file.is_absolute()
            && !file.to_string_lossy().starts_with("\\")
            && !file.to_string_lossy().starts_with("//"),
        "KenLM требует локальный абсолютный путь"
    );
    Ok(file)
}

pub(crate) struct LanguageModel {
    file: PathBuf,
    stamp: std::time::SystemTime,
    model: Model,
}
impl LanguageModel {
    pub fn prepare(cache: &mut Option<Self>, path: &str) -> Result<()> {
        let file = model_path(path)?;
        let info = file
            .metadata()
            .with_context(|| format!("Файл KenLM не найден: {}", file.display()))?;
        let stamp = info.modified()?;
        if cache
            .as_ref()
            .is_some_and(|m| m.file == file && m.stamp == stamp)
        {
            return Ok(());
        }
        anyhow::ensure!(info.is_file() && info.len() > 0, "Нужен файл модели KenLM");
        let model = Model::with_config(
            &file,
            kenlm::Config {
                show_progress: false,
                arpa_complain: kenlm::ArpaLoadComplain::None,
                ..Default::default()
            },
        )
        .context("Не удалось загрузить модель KenLM")?;
        *cache = Some(Self { file, stamp, model });
        Ok(())
    }
    // Only re-rank near ties with identical word counts. Preserve numbers,
    // foreign terms, negations and unknown words in the acoustic winner.
    pub fn choose(&self, beam: &[(String, f32)]) -> Result<usize> {
        let normalize = |s: &str| {
            s.to_lowercase()
                .replace('ё', "е")
                .split(|c: char| !c.is_alphanumeric())
                .filter(|w| !w.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        let original = normalize(&beam[0].0);
        let mut best = 0;
        let mut score = beam[0].1;
        if original.len() < 2 {
            return Ok(0);
        }
        let base = self
            .model
            .full_scores_words(original.iter().map(String::as_str), true, true)?;
        for (i, (text, acoustic)) in beam.iter().enumerate().skip(1) {
            if beam[0].1 - acoustic > 1.5 {
                continue;
            }
            let words = normalize(text);
            if words.len() != original.len() || words == original {
                continue;
            }
            let mutable = |w: &str| {
                w.chars().all(|c| ('а'..='я').contains(&c))
                    && !matches!(w, "не" | "ни" | "нет" | "без" | "нельзя")
            };
            let alt = self
                .model
                .full_scores_words(words.iter().map(String::as_str), true, true)?;
            if words.iter().zip(&original).enumerate().any(|(j, (a, b))| {
                a != b && (!mutable(a) || !mutable(b) || base[j].oov || alt[j].oov)
            }) {
                continue;
            }
            let delta: f32 = alt
                .iter()
                .zip(&base)
                .map(|(a, b)| a.log_prob - b.log_prob)
                .sum();
            let combined = acoustic + 0.35 * std::f32::consts::LN_10 * delta;
            if combined > score {
                score = combined;
                best = i;
            }
        }
        Ok(best)
    }
}

// RNNoise expects 48 kHz PCM and delays output by one 10 ms frame.
// Flush the final frame, preserve duration and mix back some dry audio.
pub(crate) fn denoise(audio: &[f32]) -> Vec<f32> {
    use nnnoiseless::DenoiseState;
    const N: usize = DenoiseState::FRAME_SIZE;
    let input = crate::AudioRecorder::resample_linear(audio, 16000, 48000);
    let mut state = DenoiseState::new();
    let mut result = Vec::with_capacity(audio.len());
    for (i, frame) in input.chunks(N).chain(std::iter::once(&[][..])).enumerate() {
        let mut pcm = [0.; N];
        let mut out = [0.; N];
        for (v, x) in pcm.iter_mut().zip(frame) {
            *v = x.clamp(-1., 1.) * 32767.;
        }
        state.process_frame(&mut out, &pcm);
        if i == 0 {
            continue;
        }
        for samples in out.chunks_exact(3) {
            let Some(&dry) = audio.get(result.len()) else {
                break;
            };
            let wet = (samples[0] + 2. * samples[1] + samples[2]) / (4. * 32767.);
            result.push(if wet.is_finite() {
                (0.75 * wet + 0.25 * dry).clamp(-1., 1.)
            } else {
                dry
            });
        }
    }
    result
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn suppression_keeps_length_and_silence() {
        for n in [1, 159, 160, 161, 3201] {
            assert_eq!(denoise(&vec![0.; n]), vec![0.; n]);
        }
    }
    #[test]
    fn missing_file_does_not_activate_a_model() {
        let mut cache = None;
        assert!(LanguageModel::prepare(&mut cache, "not-a-local-path").is_err());
        assert!(cache.is_none());
    }
    #[test]
    #[ignore = "Requires MOLVI_KENLM pointing to Russian ARPA"]
    fn real_model_checks_near_ties_and_guards() -> Result<()> {
        let mut cache = None;
        LanguageModel::prepare(&mut cache, &std::env::var("MOLVI_KENLM")?)?;
        let model = cache.unwrap();
        let pick = |a: &str, b: &str| model.choose(&[(a.into(), 0.), (b.into(), -0.01)]);
        assert_eq!(pick("я книга тебя", "я люблю тебя")?, 1);
        assert_eq!(pick("я не хочу", "я очень хочу")?, 0);
        assert_eq!(pick("код 123", "код 124")?, 0);
        assert_eq!(pick("проект Fanbaza", "проект другой")?, 0);
        Ok(())
    }
}
