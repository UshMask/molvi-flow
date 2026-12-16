//! Voice Activity Detection (VAD)
//!
//! Provides high-precision speech/silence discrimination using Silero VAD (ONNX Runtime)
//! with transparent fallback to dynamic energy/spectral analysis.

use anyhow::{anyhow, Result};
use ort::session::builder::GraphOptimizationLevel;
use ort::session::Session;
use ort::value::Tensor;
use std::path::{Path, PathBuf};

pub const VAD_SAMPLE_RATE: u32 = 16000;
pub const VAD_FRAME_SIZE: usize = 512; // 32 ms at 16 kHz

#[derive(Debug, Clone, PartialEq)]
pub enum VadEvent {
    Silence,
    SpeechStarted,
    Speaking { probability: f32, is_speech: bool },
    SpeechEnded,
}

#[derive(Debug, Clone)]
pub struct VadConfig {
    pub sample_rate: u32,
    pub frame_size: usize,
    pub threshold: f32,
    pub min_speech_frames: usize,
    pub min_silence_frames: usize,
    pub model_path: Option<PathBuf>,
}

impl Default for VadConfig {
    fn default() -> Self {
        Self {
            sample_rate: VAD_SAMPLE_RATE,
            frame_size: VAD_FRAME_SIZE,
            threshold: 0.5,
            min_speech_frames: 3,   // ~96 ms to filter out transient pops/clicks
            min_silence_frames: 16, // ~512 ms to declare end of speech
            model_path: None,
        }
    }
}

enum Backend {
    Silero {
        session: Session,
        state: Vec<f32>,
        is_v5: bool,
    },
    Energy {
        noise_floor: f32,
    },
}

pub struct VoiceActivityDetector {
    config: VadConfig,
    backend: Backend,
    buffer: Vec<f32>,
    speech_frame_count: usize,
    silence_frame_count: usize,
    is_speaking: bool,
}

/// A steady fan or an isolated click is not an utterance. Measure the
/// variations within this window rather than imposing a microphone gain.
/// This also protects very quiet short replies missed by the neural VAD.
fn acoustic_bounds(samples: &[f32]) -> Option<(usize, usize)> {
    const FRAME: usize = VAD_FRAME_SIZE;
    let levels: Vec<f32> = samples
        .as_chunks::<FRAME>()
        .0
        .iter()
        .map(|frame| {
            let mean = frame.iter().sum::<f32>() / FRAME as f32;
            (frame.iter().map(|x| (x - mean).powi(2)).sum::<f32>() / FRAME as f32).sqrt()
        })
        .collect();
    if levels.len() < 3 {
        return None;
    }
    let mut sorted = levels.clone();
    sorted.sort_unstable_by(f32::total_cmp);
    let floor = sorted[sorted.len() / 8];
    let threshold = (floor * 2.5).max(0.00015);
    let sustained = |window: &[f32]| window.iter().all(|&x| x >= threshold);
    let start = levels.windows(3).position(sustained)?;
    let end = levels.windows(3).rposition(sustained)? + 3;
    Some((start * FRAME, end * FRAME))
}

impl VoiceActivityDetector {
    /// Attempts to create a VAD detector, auto-discovering Silero VAD or using Energy fallback.
    pub fn auto() -> Self {
        let mut config = VadConfig::default();
        if let Ok(path) = Self::discover_silero_model() {
            config.model_path = Some(path);
        }
        Self::new(config)
    }

    /// Creates a detector with the specified configuration.
    pub fn new(config: VadConfig) -> Self {
        let backend = if let Some(path) = &config.model_path {
            match Self::init_silero(path) {
                Ok(s) => s,
                Err(e) => {
                    tracing::warn!(
                        "Failed to load Silero VAD from {:?}: {e}; using Energy VAD fallback",
                        path
                    );
                    Backend::Energy { noise_floor: 0.01 }
                }
            }
        } else {
            Backend::Energy { noise_floor: 0.01 }
        };

        Self {
            config,
            backend,
            buffer: Vec::with_capacity(VAD_FRAME_SIZE * 2),
            speech_frame_count: 0,
            silence_frame_count: 0,
            is_speaking: false,
        }
    }

    /// Discovers Silero VAD model in standard paths
    pub fn discover_silero_model() -> Result<PathBuf> {
        let search_dirs = [
            std::env::var("APPDATA")
                .map(|p| PathBuf::from(p).join("Molviflow").join("models"))
                .ok(),
            std::env::var("APPDATA")
                .map(|p| PathBuf::from(p).join("VoiceTranslate").join("models"))
                .ok(),
            std::env::var("USERPROFILE")
                .map(|p| {
                    PathBuf::from(p)
                        .join("Documents")
                        .join("VoiceTranslate")
                        .join("models")
                })
                .ok(),
            Some(PathBuf::from("models")),
        ];

        for dir in search_dirs.into_iter().flatten() {
            let candidate = dir.join("silero_vad.onnx");
            if candidate.exists() {
                return Ok(candidate);
            }
        }

        Err(anyhow!("silero_vad.onnx not found in standard directories"))
    }

    fn init_silero(path: &Path) -> Result<Backend> {
        // All sessions in the process must share one ONNX Runtime environment.
        let env = crate::ort_runtime::shared_environment()
            .map_err(|e| anyhow!("Failed to init ORT environment for VAD: {e}"))?;

        let session = Session::builder(&env)
            .map_err(|e| anyhow!("Failed to create SessionBuilder: {e}"))?
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(|e| anyhow!("Failed to set optimization: {e}"))?
            .with_intra_threads(1)
            .map_err(|e| anyhow!("Failed to set intra threads: {e}"))?
            .commit_from_file(path)
            .map_err(|e| anyhow!("Failed to load Silero ONNX model: {e}"))?;

        let input_names: Vec<String> = session
            .inputs()
            .iter()
            .map(|i| i.name().to_string())
            .collect();
        let is_v5 = input_names.iter().any(|n| n == "state");
        // v5 stores [2, 1, 128], v4 stores two [2, 1, 64] tensors (h and c).
        let state = vec![0.0f32; 256];

        tracing::info!(
            "Loaded Silero VAD ({}) successfully from {:?}",
            if is_v5 { "v5/v6" } else { "v4" },
            path
        );
        Ok(Backend::Silero {
            session,
            state,
            is_v5,
        })
    }

    /// Whether this instance is powered by Silero ONNX (true) or Energy fallback (false).
    pub fn is_neural(&self) -> bool {
        matches!(self.backend, Backend::Silero { .. })
    }

    /// Resets internal buffer, state machine, and recurrent hidden state.
    pub fn reset(&mut self) {
        self.buffer.clear();
        self.speech_frame_count = 0;
        self.silence_frame_count = 0;
        self.is_speaking = false;
        if let Backend::Silero { ref mut state, .. } = self.backend {
            state.fill(0.0);
        }
    }

    /// Ingests audio samples (16 kHz mono) and produces all triggered VAD events.
    pub fn process_samples(&mut self, samples: &[f32]) -> Vec<VadEvent> {
        self.buffer.extend_from_slice(samples);
        let mut events = Vec::new();

        while self.buffer.len() >= self.config.frame_size {
            let frame: Vec<f32> = self.buffer.drain(..self.config.frame_size).collect();
            let prob = self.eval_frame(&frame);
            let is_speech_frame = prob >= self.config.threshold;

            if is_speech_frame {
                self.speech_frame_count += 1;
                self.silence_frame_count = 0;

                if self.speech_frame_count >= self.config.min_speech_frames && !self.is_speaking {
                    self.is_speaking = true;
                    events.push(VadEvent::SpeechStarted);
                }

                events.push(VadEvent::Speaking {
                    probability: prob,
                    is_speech: self.is_speaking,
                });
            } else {
                self.silence_frame_count += 1;

                if self.is_speaking {
                    if self.silence_frame_count >= self.config.min_silence_frames {
                        self.is_speaking = false;
                        self.speech_frame_count = 0;
                        events.push(VadEvent::SpeechEnded);
                    } else {
                        events.push(VadEvent::Speaking {
                            probability: prob,
                            is_speech: true,
                        });
                    }
                } else {
                    self.speech_frame_count = 0;
                    events.push(VadEvent::Silence);
                }
            }
        }

        events
    }

    /// Bounds for an independent ASR window. Never reuse speech state across
    /// overlapping drafts, or an earlier utterance can open a silent window.
    pub(crate) fn speech_slice<'a>(&mut self, audio: &'a [f32]) -> &'a [f32] {
        if !crate::audio::has_audio_signal(audio) {
            return &[];
        }
        // A neural session is reused, but reset for each independent window.
        let bounds = if self.is_neural() {
            self.neural_bounds(audio)
        } else {
            None
        };
        let Some((first, last)) = bounds.or_else(|| acoustic_bounds(audio)) else {
            return &[];
        };
        // Include quiet consonants either side of the voiced part. A growing
        // silent tail must not keep changing the input seen by the decoder.
        let pad = 10 * VAD_FRAME_SIZE;
        &audio[first.saturating_sub(pad)..audio.len().min(last + pad)]
    }

    fn neural_bounds(&mut self, audio: &[f32]) -> Option<(usize, usize)> {
        self.reset();
        let size = self.config.frame_size;
        let mut first = None;
        let mut last = 0;
        let mut run = 0;
        for (i, frame) in audio.chunks_exact(size).enumerate() {
            if self.eval_frame(frame) >= self.config.threshold {
                run += 1;
                if run >= 2 {
                    first.get_or_insert((i + 1 - run) * size);
                    last = (i + 1) * size;
                }
            } else {
                run = 0;
            }
        }
        first.map(|start| (start, last))
    }

    fn eval_frame(&mut self, frame: &[f32]) -> f32 {
        match &mut self.backend {
            Backend::Silero {
                session,
                state,
                is_v5,
            } => {
                if *is_v5 {
                    Self::run_silero_v5(session, state, frame).unwrap_or_else(|e| {
                        tracing::warn!("Silero v5 inference error: {e}");
                        Self::eval_energy(frame, &mut 0.01)
                    })
                } else {
                    Self::run_silero_v4(session, state, frame).unwrap_or_else(|e| {
                        tracing::warn!("Silero v4 inference error: {e}");
                        Self::eval_energy(frame, &mut 0.01)
                    })
                }
            }
            Backend::Energy {
                ref mut noise_floor,
            } => Self::eval_energy(frame, noise_floor),
        }
    }

    fn eval_energy(frame: &[f32], noise_floor: &mut f32) -> f32 {
        let sum_sq: f32 = frame.iter().map(|&s| s * s).sum();
        let rms = (sum_sq / frame.len() as f32).sqrt();

        // Update noise floor estimation on quiet signals
        if rms < *noise_floor * 1.5 {
            *noise_floor = *noise_floor * 0.95 + rms * 0.05;
        }

        let threshold = (*noise_floor * 3.0).clamp(0.015, 0.20);
        (rms / (threshold * 2.0)).clamp(0.0, 1.0)
    }

    fn run_silero_v5(session: &mut Session, state: &mut [f32], frame: &[f32]) -> Result<f32> {
        let input_tensor =
            Tensor::from_array(([1usize, frame.len()], frame.to_vec().into_boxed_slice()))
                .map_err(|e| anyhow!("Failed to build input tensor: {e}"))?;
        let sr_tensor = Tensor::from_array(([1usize], vec![16000i64].into_boxed_slice()))
            .map_err(|e| anyhow!("Failed to build sr tensor: {e}"))?;
        let state_tensor = Tensor::from_array((
            [2usize, 1usize, 128usize],
            state.to_vec().into_boxed_slice(),
        ))
        .map_err(|e| anyhow!("Failed to build state tensor: {e}"))?;

        let inputs = ort::inputs![input_tensor, sr_tensor, state_tensor];
        let outputs = session
            .run(inputs)
            .map_err(|e| anyhow!("VAD inference failed: {e}"))?;

        let (_, prob_slice) = outputs[0].try_extract_tensor::<f32>()?;
        let (_, new_state_slice) = outputs[1].try_extract_tensor::<f32>()?;

        let copy_len = state.len().min(new_state_slice.len());
        state[..copy_len].copy_from_slice(&new_state_slice[..copy_len]);
        Ok(prob_slice[0])
    }

    fn run_silero_v4(session: &mut Session, state: &mut [f32], frame: &[f32]) -> Result<f32> {
        let input_tensor =
            Tensor::from_array(([1usize, frame.len()], frame.to_vec().into_boxed_slice()))
                .map_err(|e| anyhow!("Failed to build input tensor: {e}"))?;
        let sr_tensor = Tensor::from_array(([1usize], vec![16000i64].into_boxed_slice()))
            .map_err(|e| anyhow!("Failed to build sr tensor: {e}"))?;

        let (h_state, c_state) = state.split_at(state.len() / 2);
        let h_tensor = Tensor::from_array((
            [2usize, 1usize, 64usize],
            h_state.to_vec().into_boxed_slice(),
        ))?;
        let c_tensor = Tensor::from_array((
            [2usize, 1usize, 64usize],
            c_state.to_vec().into_boxed_slice(),
        ))?;

        let inputs = ort::inputs![input_tensor, sr_tensor, h_tensor, c_tensor];
        let outputs = session
            .run(inputs)
            .map_err(|e| anyhow!("VAD inference failed: {e}"))?;

        let (_, prob_slice) = outputs[0].try_extract_tensor::<f32>()?;
        let (_, new_h) = outputs[1].try_extract_tensor::<f32>()?;
        let (_, new_c) = outputs[2].try_extract_tensor::<f32>()?;

        let half = state.len() / 2;
        state[..half].copy_from_slice(new_h);
        state[half..].copy_from_slice(new_c);
        Ok(prob_slice[0])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognition_gate_rejects_background_and_single_click_without_silero() {
        let mut detector = VoiceActivityDetector::new(VadConfig::default());
        let mut fan: Vec<f32> = (0..16000)
            .map(|i| (i as f32 * std::f32::consts::TAU * 50. / 16000.).sin() * 0.008)
            .collect();
        assert!(detector.speech_slice(&fan).is_empty());
        fan[5_000] = 0.9;
        assert!(detector.speech_slice(&fan).is_empty());
        assert!(detector.speech_slice(&[0.0; 16000]).is_empty());
        assert!(detector.speech_slice(&[0.1; 16000]).is_empty());
    }

    #[test]
    fn quiet_short_reply_keeps_context_and_stops_growing_during_pause() {
        let mut detector = VoiceActivityDetector::new(VadConfig::default());
        let mut audio = vec![0.0; 20 * VAD_FRAME_SIZE];
        audio.extend((0..4 * VAD_FRAME_SIZE).map(|i| 0.0008 * (i as f32 * 0.13).sin()));
        audio.resize(50 * VAD_FRAME_SIZE, 0.0);
        let short = detector.speech_slice(&audio);
        assert_eq!(short, &audio[10 * VAD_FRAME_SIZE..34 * VAD_FRAME_SIZE]);
        let short = short.to_vec();
        audio.resize(100 * VAD_FRAME_SIZE, 0.0);
        assert_eq!(detector.speech_slice(&audio), short);
    }

    #[test]
    fn test_vad_silence_produces_silence() {
        let mut vad = VoiceActivityDetector::new(VadConfig::default());
        let silence = vec![0.0f32; 1024]; // 2 frames of silence
        let events = vad.process_samples(&silence);
        assert!(!events.is_empty());
        for ev in events {
            assert!(matches!(ev, VadEvent::Silence));
        }
    }

    #[test]
    fn test_silero_model_loads_when_installed() {
        if VoiceActivityDetector::discover_silero_model().is_err() {
            eprintln!("silero_vad.onnx not installed; skipping neural backend test");
            return;
        }
        let vad = VoiceActivityDetector::auto();
        assert!(
            vad.is_neural(),
            "silero_vad.onnx is installed but the detector fell back to energy VAD"
        );
    }

    #[test]
    fn test_silero_hc_inference_runs() {
        let Ok(path) = VoiceActivityDetector::discover_silero_model() else {
            eprintln!("silero_vad.onnx not installed; skipping");
            return;
        };
        let mut backend = match VoiceActivityDetector::init_silero(&path) {
            Ok(backend) => backend,
            Err(err) => {
                eprintln!("Silero init failed ({err}); skipping");
                return;
            }
        };
        if let Backend::Silero {
            session,
            state,
            is_v5,
        } = &mut backend
        {
            if *is_v5 {
                eprintln!("installed model uses the v5 state tensor; skipping h/c test");
                return;
            }
            let frame = vec![0.01f32; 512];
            let prob = VoiceActivityDetector::run_silero_v4(session, state, &frame)
                .expect("Silero h/c inference must succeed for the installed v5 model");
            assert!(
                (0.0..=1.0).contains(&prob),
                "probability out of range: {prob}"
            );
            eprintln!("Silero h/c inference OK, prob={prob}");
        } else {
            panic!("expected Silero backend");
        }
    }

    #[test]
    fn test_vad_speech_start_and_end_lifecycle() {
        let config = VadConfig {
            min_speech_frames: 2,
            min_silence_frames: 3,
            threshold: 0.3,
            ..Default::default()
        };
        let mut vad = VoiceActivityDetector::new(config);

        // 1. Initial silence
        let silence = vec![0.001f32; 512];
        let ev1 = vad.process_samples(&silence);
        assert_eq!(ev1[0], VadEvent::Silence);

        // 2. Synthetic speech signal (loud 440Hz sine wave)
        let mut speech_frame = Vec::with_capacity(512);
        for i in 0..512 {
            let sample = (2.0 * std::f32::consts::PI * 440.0 * (i as f32) / 16000.0).sin() * 0.5;
            speech_frame.push(sample);
        }

        // Send 3 frames of speech
        let mut speech_events = Vec::new();
        for _ in 0..3 {
            speech_events.extend(vad.process_samples(&speech_frame));
        }

        // Must have received SpeechStarted
        assert!(speech_events
            .iter()
            .any(|e| matches!(e, VadEvent::SpeechStarted)));

        // 3. Return to silence for 4 frames
        let mut silence_events = Vec::new();
        for _ in 0..4 {
            silence_events.extend(vad.process_samples(&silence));
        }

        // Must have received SpeechEnded
        assert!(silence_events
            .iter()
            .any(|e| matches!(e, VadEvent::SpeechEnded)));
    }
}
