//! Lightweight experimental, per-meeting speaker grouping. No enrollment,
//! identities, saved embeddings, remote services, or assumptions about turn order.
//! Similar voices, changes in intonation and overlapping voices can confuse it.
const SAMPLE_RATE: usize = 16_000;
const BLOCK: usize = SAMPLE_RATE / 50;
const FRAME: usize = BLOCK * 2;
const FEATURES: usize = 5;
const FIRST_LAG: usize = 6;
const MAX_GROUPS: usize = 8;

#[derive(Clone, Copy)]
pub(super) struct Voice {
    // Median pitch in semitones, plus short-lag, level-independent
    // autocorrelations of the pre-emphasized signal (spectral shape).
    pitch: f32,
    shape: [f32; FEATURES],
}

impl Voice {
    fn distance(self, other: Self) -> f32 {
        let pitch = (self.pitch - other.pitch) / 5.0;
        let spectral = self
            .shape
            .iter()
            .zip(other.shape)
            .map(|(a, b)| (a - b) * (a - b))
            .sum::<f32>()
            / FEATURES as f32;
        (pitch * pitch + spectral / (0.19 * 0.19)).sqrt()
    }

    fn update(&mut self, voice: Self, weight: f32) {
        self.pitch += weight * (voice.pitch - self.pitch);
        for (old, value) in self.shape.iter_mut().zip(voice.shape) {
            *old += weight * (value - *old);
        }
    }
}

#[derive(Default)]
pub(super) struct Diarizer {
    groups: Vec<(Voice, usize)>,
}

impl Diarizer {
    /// Called only after ASR has confirmed speech. Unknown and ambiguous
    /// speakers get no automatic label. Numbering starts over for each session.
    pub(super) fn assign(&mut self, voice: Option<Voice>) -> Option<usize> {
        let voice = voice?;
        let mut matches: Vec<_> = self
            .groups
            .iter()
            .enumerate()
            .map(|(id, (centroid, _))| (id, centroid.distance(voice)))
            .collect();
        matches.sort_unstable_by(|a, b| a.1.total_cmp(&b.1));
        if let Some(&(id, distance)) = matches.first() {
            if distance <= 1.0 {
                if matches
                    .get(1)
                    .is_some_and(|(_, next)| next - distance < 0.12)
                {
                    return None;
                }
                if distance < 0.8 {
                    let (centroid, observations) = &mut self.groups[id];
                    *observations += 1;
                    centroid.update(voice, 1.0 / (*observations).min(12) as f32);
                }
                return Some(id + 1);
            }
            if distance < 1.15 {
                return None;
            }
        }
        if self.groups.len() >= MAX_GROUPS {
            return None;
        }
        self.groups.push((voice, 1));
        Some(self.groups.len())
    }
}

fn frame_voice(frame: &[f32]) -> Option<Voice> {
    // Downsample to 8 kHz, removing DC and ignoring invalid or silent frames.
    let mean = frame.iter().sum::<f32>() / FRAME as f32;
    let x: [f32; FRAME / 2] =
        std::array::from_fn(|i| 0.5 * (frame[i * 2] + frame[i * 2 + 1]) - mean);
    let energy = x.iter().map(|s| s * s).sum::<f32>();
    if !energy.is_finite() || energy < 0.00001 * x.len() as f32 {
        return None;
    }

    // Normalized autocorrelation over ~70–380 Hz. Prefer the earliest
    // strong local peak to avoid mistaking period multiples for the pitch.
    let mut scores = [0f32; 117];
    let mut best = 0f32;
    for (lag, score) in scores.iter_mut().enumerate().skip(20) {
        let mut sum = 0.;
        let mut norm = 0.;
        for i in lag..x.len() {
            let a = x[i];
            let b = x[i - lag];
            sum += a * b;
            norm += a * a + b * b;
        }
        *score = 2. * sum / norm.max(f32::EPSILON);
        best = best.max(*score);
    }
    let lag = (21..=115).find(|&i| {
        scores[i] >= (best * 0.9).max(0.60)
            && scores[i] >= scores[i - 1]
            && scores[i] > scores[i + 1]
    })?;
    let pitch = 12. * (8000. / (lag as f32 * 110.)).log2();
    let emphasized: [f32; FRAME / 2 - 1] = std::array::from_fn(|i| x[i + 1] - 0.95 * x[i]);
    let power = emphasized
        .iter()
        .map(|s| s * s)
        .sum::<f32>()
        .max(f32::EPSILON);
    // At 8 kHz the first five lags are particularly sensitive to vowel
    // changes. Lags 6..10 better distinguish similar pitches in the TTS check.
    let shape = std::array::from_fn(|i| {
        let shifted = &emphasized[i + FIRST_LAG..];
        shifted
            .iter()
            .zip(&emphasized)
            .map(|(a, b)| a * b)
            .sum::<f32>()
            / power
    });
    Some(Voice { pitch, shape })
}

fn profile(audio: &[f32]) -> Option<Voice> {
    let frames: Vec<_> = audio.chunks_exact(FRAME).filter_map(frame_voice).collect();
    if frames.len() < 6 {
        return None;
    }
    let median = |mut values: Vec<f32>| {
        values.sort_unstable_by(f32::total_cmp);
        values[values.len() / 2]
    };
    let pitch = median(frames.iter().map(|v| v.pitch).collect());
    // Avoid confidently assigning mixed or unstable voiced material.
    if median(frames.iter().map(|v| (v.pitch - pitch).abs()).collect()) > 4.0 {
        return None;
    }
    Some(Voice {
        pitch,
        shape: std::array::from_fn(|i| median(frames.iter().map(|v| v.shape[i]).collect())),
    })
}

pub(super) struct Turn {
    pub offset: usize,
    pub audio: Vec<f32>,
    pub voice: Option<Voice>,
}

impl Turn {
    pub(super) fn unlabelled(audio: Vec<f32>) -> Self {
        Self {
            offset: 0,
            audio,
            voice: None,
        }
    }
}

/// Preserve timing and sample ownership. Split a short pause skipped by
/// the main caption segmenter only when voices on both sides differ.
pub(super) fn turns(audio: Vec<f32>) -> Vec<Turn> {
    let mut boundaries = vec![0];
    let mut quiet = 0;
    for (index, chunk) in audio.chunks_exact(BLOCK).enumerate() {
        if chunk.iter().map(|s| s * s).sum::<f32>() < 0.00001 * BLOCK as f32 {
            quiet += 1;
            continue;
        }
        if quiet >= 7 {
            let split = (index - quiet / 2) * BLOCK;
            if split - boundaries.last().copied().unwrap() >= SAMPLE_RATE / 2
                && audio.len() - split >= SAMPLE_RATE / 2
            {
                boundaries.push(split);
            }
        }
        quiet = 0;
    }
    if boundaries.len() == 1 {
        return vec![Turn {
            offset: 0,
            voice: profile(&audio),
            audio,
        }];
    }
    boundaries.push(audio.len());
    let mut turns: Vec<Turn> = Vec::new();
    for pair in boundaries.windows(2) {
        let samples = &audio[pair[0]..pair[1]];
        let voice = profile(samples);
        if let Some(last) = turns.last_mut() {
            let changed = last
                .voice
                .zip(voice)
                .is_some_and(|(a, b)| a.distance(b) >= 1.15);
            if !changed {
                last.audio.extend_from_slice(samples);
                if last.voice.is_none() {
                    last.voice = voice;
                }
                continue;
            }
        }
        turns.push(Turn {
            offset: pair[0],
            audio: samples.to_vec(),
            voice,
        });
    }
    turns
}

#[cfg(test)]
mod tests {
    use super::*;
    fn tone(frequency: f32, gain: f32) -> Vec<f32> {
        (0..SAMPLE_RATE)
            .map(|i| {
                let phase = i as f32 * std::f32::consts::TAU * frequency / SAMPLE_RATE as f32;
                gain * (phase.sin() + 0.4 * (2. * phase).sin() + 0.2 * (3. * phase).sin())
            })
            .collect()
    }

    #[test]
    fn groups_reappearing_voice_without_alternating_speaker_assumptions() {
        let mut speakers = Diarizer::default();
        for (hz, gain, expected) in [
            (114., 0.3, 1),
            (119., 0.04, 1),
            (205., 0.1, 2),
            (199., 0.25, 2),
            (111., 0.1, 1),
        ] {
            assert_eq!(speakers.assign(profile(&tone(hz, gain))), Some(expected));
        }
        assert_eq!(
            Diarizer::default().assign(profile(&tone(205., 0.2))),
            Some(1)
        );
    }

    #[test]
    fn silence_noise_invalid_and_short_input_do_not_create_speakers() {
        let noise: Vec<_> = (0..SAMPLE_RATE as u32)
            .map(|i| {
                let x = i.wrapping_mul(2654435761);
                ((x ^ (x >> 16)).wrapping_mul(2246822519) as i32 as f32) / i32::MAX as f32
            })
            .collect();
        assert!(profile(&noise).is_none());
        assert!(profile(&[0.; FRAME * 8]).is_none());
        assert!(profile(&[f32::NAN; FRAME * 8]).is_none());
        assert!(profile(&tone(110., 0.2)[..FRAME * 4]).is_none());
    }

    #[test]
    fn short_gap_splits_only_different_voices_and_keeps_all_audio() {
        let mut samples = tone(113., 0.1);
        samples.extend([0.; BLOCK * 9]);
        samples.extend(tone(220., 0.25));
        let parts = turns(samples.clone());
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[1].offset, parts[0].audio.len());
        assert_eq!(
            parts
                .iter()
                .flat_map(|p| p.audio.clone())
                .collect::<Vec<_>>(),
            samples
        );
        samples.truncate(SAMPLE_RATE + BLOCK * 9);
        samples.extend(tone(117., 0.05));
        assert_eq!(turns(samples).len(), 1);
    }
}
