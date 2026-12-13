//! Wake-word (keyword spotting) cascade for Molviflow.
//!
//! The cascade is intentionally layered so that an idle microphone costs almost nothing:
//!
//! 16 kHz mono -> RMS energy pre-gate (32 ms frame, hold) -> VoiceActivityDetector
//! (speech events + second gate) -> openWakeWord ONNX (mel -> embedding -> keyword).
//!
//! * The energy pre-gate is a cheap RMS over 32 ms frames with a short hold. While it is closed
//!   no neural inference happens at all — this is the under-0.1%-CPU idle path.
//! * The VoiceActivityDetector runs on every 32 ms frame and drives WakeWordEvent::SpeechStarted
//!   / WakeWordEvent::SpeechEnded. It is also the second gate in front of the keyword classifier.
//! * The openWakeWord ONNX cascade (melspectrogram.onnx -> embedding_model.onnx -> keyword
//!   classifier) only runs while the energy gate is open. A wake word starts before the gate
//!   opens, so the last 2 seconds of audio live in a RAM ring buffer and the cascade is re-primed
//!   from that ring as soon as speech is confirmed by the VAD.
//!
//! Model files are auto-discovered in model_dir() (%APPDATA%\Molviflow\models, falling back to
//! %USERPROFILE%\.molviflow\models):
//!
//! * melspectrogram.onnx  — openWakeWord mel frontend;
//! * embedding_model.onnx — Google speech embedding;
//! * one or more keyword models, e.g. hey_jarvis_v0.1.onnx (the file stem, minus a trailing
//!   _v0.1 version suffix, is the keyword name shown to the user).
//!
//! The ONNX I/O contract used here was verified against the shipped models:
//!
//!   melspectrogram : input  [1, N] f32 (int16 scale)   -> output [1, 1, F, 32] f32, F = (N - 512) / 160 + 1
//!   embedding      : input  [1, 76, 32, 1] f32        -> output [1, 1, 1, 96] f32
//!   keyword        : input  [1, 16, 96] f32           -> output [1, 1] f32 sigmoid score
//!
//! The actual input/output names and shapes are read from the sessions at load time; a shape
//! mismatch logs a warning and degrades gracefully (the detector reports
//! WakeWordStatus::ModelsMissing instead of panicking).
//!
//! Typical desktop usage: call WakeWordListener::start(WakeWordConfig::default()), then poll the
//! returned receiver and react to WakeWordEvent::WordDetected.

use anyhow::{anyhow, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Sample, SampleFormat, Stream};
use ort::environment::Environment;
use ort::session::builder::GraphOptimizationLevel;
use ort::session::Session;
use ort::value::{Tensor, ValueType};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TrySendError};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use crate::audio::{AudioRecorder, TARGET_SAMPLE_RATE};
use crate::vad::{VadConfig, VadEvent, VoiceActivityDetector};

/// Sample rate expected by the whole wake-word cascade (openWakeWord, VAD, cpal stream).
pub const WAKE_WORD_SAMPLE_RATE: u32 = 16000;

/// Number of mel bins produced by the openWakeWord mel frontend.
const MEL_BINS: usize = 32;
/// Hop between mel frames: 10 ms at 16 kHz.
const MEL_HOP_SAMPLES: usize = 160;
/// New audio consumed per cascade step: 1280 samples = 80 ms = 8 mel frames.
const MEL_STEP_SAMPLES: usize = 1280;
/// Extra look-back context the mel model needs in front of every step: 480 samples = 3 hops.
const MEL_LOOKBACK_SAMPLES: usize = 480;
/// Full audio window fed to the mel model on each step: 1280 + 480 = 1760 samples.
const MEL_WINDOW_SAMPLES: usize = MEL_STEP_SAMPLES + MEL_LOOKBACK_SAMPLES;
/// Mel frames produced by one 1760 sample window (upstream: F = (N - 512) / 160 + 1).
const MEL_FRAMES_PER_STEP: usize = MEL_STEP_SAMPLES / MEL_HOP_SAMPLES;
/// Number of past mel frames the embedding model consumes (760 ms).
const EMBEDDING_WINDOW_FRAMES: usize = 76;
/// Dimension of one speech embedding vector.
const EMBEDDING_DIM: usize = 96;
/// Number of past embeddings the keyword classifier consumes (1.28 s).
const CLASSIFIER_WINDOW_FRAMES: usize = 16;
/// Length of the RAM ring buffer in seconds (one full cascade look-back window).
const RING_SECONDS: usize = 2;
/// Length of the RAM ring buffer in samples.
const RING_SAMPLES: usize = WAKE_WORD_SAMPLE_RATE as usize * RING_SECONDS;
/// Internal processing quantum: one VAD frame, so gates/VAD/steps stay sample aligned.
const PROCESS_CHUNK: usize = crate::vad::VAD_FRAME_SIZE;
/// How many frames the energy gate stays open after the last frame above threshold (~512 ms).
const ENERGY_HOLD_FRAMES: usize = 16;
/// "VAD was active recently" window for the classifier gate (~512 ms).
const VAD_ACTIVE_FRAMES: usize = 16;
/// Minimum buffered audio needed before the ring can seed the mel/embedding buffers
/// (one 76-frame embedding window + the mel look-back).
const MIN_PRIME_SAMPLES: usize = EMBEDDING_WINDOW_FRAMES * MEL_HOP_SAMPLES + 512;
/// Rolling mel buffer capacity in frames (10 * 97, matching upstream openWakeWord).
const MEL_BUFFER_MAX_FRAMES: usize = 970;
/// Rolling embedding buffer capacity in rows (10 * 97, matching upstream openWakeWord).
const FEATURE_BUFFER_MAX_FRAMES: usize = 970;

/// File name of the openWakeWord mel frontend.
const MODEL_MELSPECTROGRAM: &str = "melspectrogram.onnx";
/// File name of the openWakeWord speech embedding model.
const MODEL_EMBEDDING: &str = "embedding_model.onnx";
/// Silero VAD file name; never treated as a keyword model.
const MODEL_SILERO_VAD: &str = "silero_vad.onnx";

/// How many resampled microphone chunks may queue up in front of the inference worker.
const SAMPLE_QUEUE_DEPTH: usize = 128;

/// A single event produced by the wake-word cascade.
#[derive(Debug, Clone, PartialEq)]
pub enum WakeWordEvent {
    /// The VAD confirmed the beginning of speech.
    SpeechStarted,
    /// A subsequent frame still contains speech (not the VAD silence hangover).
    SpeechActivity,
    /// The VAD confirmed the end of speech.
    SpeechEnded,
    /// A keyword was confirmed by the classifier state machine.
    WordDetected { keyword: String, score: f32 },
}

/// Configuration of WakeWordDetector / WakeWordListener.
#[derive(Debug, Clone)]
pub struct WakeWordConfig {
    /// Directory holding the ONNX models. None auto-discovers model_dir().
    pub models_dir: Option<PathBuf>,
    /// Keyword names or file stems to load. Empty = every keyword model found in models_dir.
    pub keywords: Vec<String>,
    /// Minimum classifier score for one frame to count towards detection.
    pub threshold: f32,
    /// Number of consecutive frames >= threshold required to emit a detection.
    pub patience: usize,
    /// Suppression window after a detection (repeats are ignored).
    pub cooldown: Duration,
    /// Whether the VAD stage runs and gates the keyword classifier.
    pub vad_enabled: bool,
    /// Speech probability threshold of the VAD stage.
    pub vad_threshold: f32,
    /// RMS level (0..1) at which the cheap energy pre-gate opens.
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

/// Whether the detector has a usable openWakeWord cascade.
#[derive(Debug, Clone, PartialEq)]
pub enum WakeWordStatus {
    /// All required models are loaded; these keywords can be detected.
    Ready { keywords: Vec<String> },
    /// Some models are absent/unusable; the detector runs in degraded mode and emits no
    /// WakeWordEvent::WordDetected events.
    ModelsMissing { missing: Vec<String> },
}

/// Resolves the default model directory: %APPDATA%\Molviflow\models, falling back to
/// %USERPROFILE%\.molviflow\models (and $HOME/.molviflow/models on non-Windows hosts).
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

/// Normalises a keyword model name: strips an .onnx extension and a trailing _v<version>
/// suffix, e.g. hey_jarvis_v0.1.onnx -> hey_jarvis.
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

fn file_name_eq(path: &Path, expected: &str) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case(expected))
}

fn is_reserved_model(path: &Path) -> bool {
    file_name_eq(path, MODEL_MELSPECTROGRAM)
        || file_name_eq(path, MODEL_EMBEDDING)
        || file_name_eq(path, MODEL_SILERO_VAD)
}

/// Returns true when a keyword request (name, file stem or file name) matches a discovered model.
fn keyword_matches(requested: &str, display_name: &str, path: &Path) -> bool {
    let requested = requested.trim();
    if requested.is_empty() {
        return false;
    }
    let normalized = keyword_display_name(requested).to_ascii_lowercase();
    let display = display_name.to_ascii_lowercase();
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let file = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    normalized == display
        || requested.to_ascii_lowercase() == stem
        || requested.to_ascii_lowercase() == file
}

/// Rolling fixed-width frame buffer (mel frames of 32 bins, embeddings of 96 floats).
#[derive(Debug, Clone)]
struct FrameBuffer {
    frame_len: usize,
    max_frames: usize,
    data: Vec<f32>,
}

impl FrameBuffer {
    fn new(frame_len: usize, max_frames: usize) -> Self {
        Self {
            frame_len,
            max_frames,
            data: Vec::with_capacity(frame_len * max_frames.min(32)),
        }
    }

    fn clear(&mut self) {
        self.data.clear();
    }

    fn len(&self) -> usize {
        self.data.len().checked_div(self.frame_len).unwrap_or(0)
    }

    fn push_frame(&mut self, frame: &[f32]) {
        debug_assert_eq!(frame.len(), self.frame_len);
        self.push_frames(frame);
    }

    fn push_frames(&mut self, frames: &[f32]) {
        if self.frame_len == 0 || frames.is_empty() {
            return;
        }
        let usable = frames.len() - frames.len() % self.frame_len;
        self.data.extend_from_slice(&frames[..usable]);
        self.trim();
    }

    fn trim(&mut self) {
        let max_samples = self.frame_len * self.max_frames;
        if self.data.len() > max_samples {
            let overflow = self.data.len() - max_samples;
            self.data.drain(..overflow);
        }
    }

    /// Flat slice of the most recent count frames, oldest first.
    fn last_frames_flat(&self, count: usize) -> Option<&[f32]> {
        if count == 0 || self.len() < count {
            return None;
        }
        let start = self.data.len() - count * self.frame_len;
        Some(&self.data[start..])
    }

    /// Flat slice of count frames starting at frame index start.
    fn frames_range(&self, start: usize, count: usize) -> Option<&[f32]> {
        if count == 0 || start + count > self.len() {
            return None;
        }
        let begin = start * self.frame_len;
        Some(&self.data[begin..begin + count * self.frame_len])
    }

    #[cfg_attr(not(test), allow(dead_code))]
    fn first_frame(&self) -> Option<&[f32]> {
        if self.len() == 0 {
            None
        } else {
            Some(&self.data[..self.frame_len])
        }
    }
}

/// One ONNX session plus the input/output names and shapes read from it at load time.
struct OnnxModel {
    session: Session,
    label: String,
    input_name: String,
    input_shape: Vec<i64>,
    output_name: String,
    output_shape: Vec<i64>,
}

impl OnnxModel {
    fn load(env: &Environment, path: &Path, label: &str) -> Result<Self> {
        let session = Session::builder(env)
            .map_err(|e| anyhow!("{label}: cannot create ONNX session builder: {e}"))?
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(|e| anyhow!("{label}: cannot set optimisation level: {e}"))?
            .with_intra_threads(1)
            .map_err(|e| anyhow!("{label}: cannot set intra threads: {e}"))?
            .commit_from_file(path)
            .map_err(|e| anyhow!("{label}: cannot load {}: {e}", path.display()))?;

        let input = session
            .inputs()
            .first()
            .ok_or_else(|| anyhow!("{label}: model has no inputs"))?;
        let output = session
            .outputs()
            .first()
            .ok_or_else(|| anyhow!("{label}: model has no outputs"))?;

        let shape_of = |dtype: &ValueType| -> Option<Vec<i64>> {
            match dtype {
                ValueType::Tensor { shape, .. } => Some(shape.to_vec()),
                _ => None,
            }
        };

        let input_name = input.name().to_string();
        let output_name = output.name().to_string();
        let input_shape =
            shape_of(input.dtype()).ok_or_else(|| anyhow!("{label}: input is not a tensor"))?;
        let output_shape =
            shape_of(output.dtype()).ok_or_else(|| anyhow!("{label}: output is not a tensor"))?;

        Ok(Self {
            session,
            label: label.to_string(),
            input_name,
            input_shape,
            output_name,
            output_shape,
        })
    }

    /// Runs the model on a flat data buffer with the given shape and returns the flat output.
    fn run(&mut self, shape: Vec<usize>, data: Vec<f32>) -> Result<Vec<f32>> {
        let tensor = Tensor::from_array((shape, data.into_boxed_slice()))
            .map_err(|e| anyhow!("{}: cannot create input tensor: {e}", self.label))?;
        let input_name = self.input_name.clone();
        let output_name = self.output_name.clone();
        let outputs = self
            .session
            .run(ort::inputs![input_name => tensor])
            .map_err(|e| anyhow!("{}: inference failed: {e}", self.label))?;
        let value = outputs
            .get(output_name.as_str())
            .or_else(|| {
                if outputs.len() > 0 {
                    Some(&outputs[0])
                } else {
                    None
                }
            })
            .ok_or_else(|| anyhow!("{}: model produced no output", self.label))?;
        let (_, values) = value
            .try_extract_tensor::<f32>()
            .map_err(|e| anyhow!("{}: cannot extract output tensor: {e}", self.label))?;
        Ok(values.to_vec())
    }
}

/// Mel frontend wrapper: int16-scale input and the upstream mel/10 + 2 transform.
struct MelModel {
    model: OnnxModel,
}

impl MelModel {
    fn load(env: &Environment, path: &Path) -> Result<Self> {
        let model = OnnxModel::load(env, path, MODEL_MELSPECTROGRAM)?;
        if model.input_shape.len() != 2 {
            return Err(anyhow!(
                "{MODEL_MELSPECTROGRAM}: unsupported input shape {:?}, expected [1, samples]",
                model.input_shape
            ));
        }
        if model.output_shape.last().copied() != Some(MEL_BINS as i64) {
            return Err(anyhow!(
                "{MODEL_MELSPECTROGRAM}: unsupported output shape {:?}, expected [1, 1, frames, {MEL_BINS}]",
                model.output_shape
            ));
        }
        Ok(Self { model })
    }

    /// Returns frame_count * 32 mel values with the /10 + 2 transform applied.
    fn forward(&mut self, samples: &[f32]) -> Result<Vec<f32>> {
        if samples.len() < 512 {
            return Err(anyhow!(
                "{MODEL_MELSPECTROGRAM}: need at least 512 input samples, got {}",
                samples.len()
            ));
        }
        // openWakeWord feeds int16-scale floats into the mel model (i16 sample values, not /32768).
        let scaled: Vec<f32> = samples.iter().map(|&sample| sample * 32767.0).collect();
        let out = self.model.run(vec![1, scaled.len()], scaled)?;
        if out.len() % MEL_BINS != 0 {
            return Err(anyhow!(
                "{MODEL_MELSPECTROGRAM}: output length {} is not a multiple of {MEL_BINS}",
                out.len()
            ));
        }
        // Upstream openWakeWord transform: mel = mel / 10 + 2.
        Ok(out.into_iter().map(|value| value / 10.0 + 2.0).collect())
    }
}

/// Speech embedding model wrapper: 76 mel frames -> 96 floats.
struct EmbeddingModel {
    model: OnnxModel,
}

impl EmbeddingModel {
    fn load(env: &Environment, path: &Path) -> Result<Self> {
        let model = OnnxModel::load(env, path, MODEL_EMBEDDING)?;
        let shape = model.input_shape.clone();
        let input_ok = shape.len() == 4
            && (shape[0] == 1 || shape[0] == -1)
            && shape[1] == EMBEDDING_WINDOW_FRAMES as i64
            && shape[2] == MEL_BINS as i64
            && shape[3] == 1;
        if !input_ok {
            return Err(anyhow!(
                "{MODEL_EMBEDDING}: unsupported input shape {shape:?}, expected [1, {EMBEDDING_WINDOW_FRAMES}, {MEL_BINS}, 1]"
            ));
        }
        if model.output_shape.last().copied() != Some(EMBEDDING_DIM as i64) {
            return Err(anyhow!(
                "{MODEL_EMBEDDING}: unsupported output shape {:?}, expected [1, 1, 1, {EMBEDDING_DIM}]",
                model.output_shape
            ));
        }
        Ok(Self { model })
    }

    fn forward(&mut self, mel_frames: &[f32]) -> Result<Vec<f32>> {
        let expected = EMBEDDING_WINDOW_FRAMES * MEL_BINS;
        if mel_frames.len() != expected {
            return Err(anyhow!(
                "{MODEL_EMBEDDING}: expected {expected} mel values ({EMBEDDING_WINDOW_FRAMES} frames x {MEL_BINS} bins), got {}",
                mel_frames.len()
            ));
        }
        let out = self.model.run(
            vec![1, EMBEDDING_WINDOW_FRAMES, MEL_BINS, 1],
            mel_frames.to_vec(),
        )?;
        if out.len() < EMBEDDING_DIM {
            return Err(anyhow!(
                "{MODEL_EMBEDDING}: output has {} values, expected at least {EMBEDDING_DIM}",
                out.len()
            ));
        }
        Ok(out[out.len() - EMBEDDING_DIM..].to_vec())
    }
}

/// One loaded keyword classifier model.
struct KeywordModel {
    name: String,
    model: OnnxModel,
}

impl KeywordModel {
    fn load(env: &Environment, name: &str, path: &Path) -> Result<Self> {
        let label = format!("keyword '{name}'");
        let model = OnnxModel::load(env, path, &label)?;
        let shape = model.input_shape.clone();
        let input_ok = shape.len() == 3
            && (shape[0] == 1 || shape[0] == -1)
            && shape[1] == CLASSIFIER_WINDOW_FRAMES as i64
            && shape[2] == EMBEDDING_DIM as i64;
        if !input_ok {
            return Err(anyhow!(
                "{label}: unsupported input shape {shape:?}, expected [1, {CLASSIFIER_WINDOW_FRAMES}, {EMBEDDING_DIM}]"
            ));
        }
        if model.output_shape.last().copied() != Some(1) {
            return Err(anyhow!(
                "{label}: unsupported output shape {:?}, expected a [1, 1] score",
                model.output_shape
            ));
        }
        Ok(Self {
            name: name.to_string(),
            model,
        })
    }

    fn forward(&mut self, features: &[f32]) -> Result<f32> {
        let expected = CLASSIFIER_WINDOW_FRAMES * EMBEDDING_DIM;
        if features.len() != expected {
            return Err(anyhow!(
                "keyword '{}': expected {expected} feature values, got {}",
                self.name,
                features.len()
            ));
        }
        let out = self.model.run(
            vec![1, CLASSIFIER_WINDOW_FRAMES, EMBEDDING_DIM],
            features.to_vec(),
        )?;
        Ok(out.first().copied().unwrap_or(0.0).clamp(0.0, 1.0))
    }
}

/// Loaded openWakeWord feature pipeline plus keyword classifiers and its rolling buffers.
struct OwwCascade {
    mel: MelModel,
    embedding: EmbeddingModel,
    keywords: Vec<KeywordModel>,
    mel_buffer: FrameBuffer,
    feature_buffer: FrameBuffer,
}

impl OwwCascade {
    fn load(feature_models: &[PathBuf], keyword_models: &[(String, PathBuf)]) -> Result<Self> {
        // ort allows exactly one environment per process: always take the crate-wide shared one
        // so Silero VAD, GigaAM and this cascade can coexist. A failure here degrades to
        // WakeWordStatus::ModelsMissing instead of panicking.
        let env = crate::ort_runtime::shared_environment()
            .map_err(|e| anyhow!("cannot obtain the shared ONNX Runtime environment: {e}"))?;

        let mel_path = feature_models
            .iter()
            .find(|path| file_name_eq(path, MODEL_MELSPECTROGRAM))
            .ok_or_else(|| anyhow!("{MODEL_MELSPECTROGRAM} not found"))?;
        let embedding_path = feature_models
            .iter()
            .find(|path| file_name_eq(path, MODEL_EMBEDDING))
            .ok_or_else(|| anyhow!("{MODEL_EMBEDDING} not found"))?;

        let mel = MelModel::load(&env, mel_path)?;
        let embedding = EmbeddingModel::load(&env, embedding_path)?;

        let mut keywords = Vec::new();
        for (name, path) in keyword_models {
            match KeywordModel::load(&env, name, path) {
                Ok(model) => keywords.push(model),
                Err(err) => tracing::warn!("Skipping unusable wake-word model: {err:#}"),
            }
        }
        if keywords.is_empty() {
            return Err(anyhow!("no usable keyword model found"));
        }

        Ok(Self {
            mel,
            embedding,
            keywords,
            mel_buffer: FrameBuffer::new(MEL_BINS, MEL_BUFFER_MAX_FRAMES),
            feature_buffer: FrameBuffer::new(EMBEDDING_DIM, FEATURE_BUFFER_MAX_FRAMES),
        })
    }

    fn clear_buffers(&mut self) {
        self.mel_buffer.clear();
        self.feature_buffer.clear();
    }

    /// Runs the keyword classifiers on the 16 most recent embeddings, if available.
    fn classify(&mut self) -> Option<Vec<f32>> {
        let window = self
            .feature_buffer
            .last_frames_flat(CLASSIFIER_WINDOW_FRAMES)?
            .to_vec();
        let mut scores = Vec::with_capacity(self.keywords.len());
        for keyword in &mut self.keywords {
            match keyword.forward(&window) {
                Ok(score) => scores.push(score),
                Err(err) => {
                    tracing::warn!("Wake-word classifier error: {err:#}");
                    scores.push(0.0);
                }
            }
        }
        Some(scores)
    }

    /// One streaming step: 1760 recent samples -> 8 mel frames -> 1 embedding -> keyword scores.
    fn step(&mut self, window: &[f32]) -> Option<Vec<f32>> {
        let mel = match self.mel.forward(window) {
            Ok(mel) => mel,
            Err(err) => {
                tracing::warn!("Wake-word mel inference failed: {err:#}");
                return None;
            }
        };
        self.mel_buffer.push_frames(&mel);

        if let Some(mel_window) = self
            .mel_buffer
            .last_frames_flat(EMBEDDING_WINDOW_FRAMES)
            .map(|frames| frames.to_vec())
        {
            match self.embedding.forward(&mel_window) {
                Ok(embedding) => self.feature_buffer.push_frame(&embedding),
                Err(err) => tracing::warn!("Wake-word embedding inference failed: {err:#}"),
            }
        }

        self.classify()
    }

    /// Replays the whole 2 s RAM ring through the cascade, priming mel/embedding buffers so a
    /// wake word that started before the energy gate opened is still evaluated.
    fn prime(&mut self, ring: &[f32]) -> Option<Vec<f32>> {
        self.mel_buffer.clear();
        self.feature_buffer.clear();
        if ring.len() < 512 {
            return None;
        }
        let mel = match self.mel.forward(ring) {
            Ok(mel) => mel,
            Err(err) => {
                tracing::warn!("Wake-word mel priming failed: {err:#}");
                return None;
            }
        };
        self.mel_buffer.push_frames(&mel);
        let total_frames = self.mel_buffer.len();
        if total_frames < EMBEDDING_WINDOW_FRAMES {
            return None;
        }

        let mut end = EMBEDDING_WINDOW_FRAMES;
        while end <= total_frames {
            let window = match self
                .mel_buffer
                .frames_range(end - EMBEDDING_WINDOW_FRAMES, EMBEDDING_WINDOW_FRAMES)
            {
                Some(window) => window.to_vec(),
                None => break,
            };
            match self.embedding.forward(&window) {
                Ok(embedding) => self.feature_buffer.push_frame(&embedding),
                Err(err) => {
                    tracing::warn!("Wake-word embedding priming failed: {err:#}");
                    return None;
                }
            }
            end += MEL_FRAMES_PER_STEP;
        }

        self.classify()
    }
}

/// Per-keyword detection state machine (patience + cooldown).
#[derive(Debug, Clone, Default)]
struct KeywordState {
    consecutive: usize,
    cooldown_until_sample: u64,
}

/// openWakeWord wake-word detector with an energy pre-gate and a VAD stage.
pub struct WakeWordDetector {
    config: WakeWordConfig,
    cooldown_samples: u64,
    status: WakeWordStatus,
    cascade: Option<OwwCascade>,
    vad: Option<VoiceActivityDetector>,
    keyword_names: Vec<String>,
    states: Vec<KeywordState>,

    /// Samples received but not yet processed in PROCESS_CHUNK quanta.
    pending: Vec<f32>,
    /// Last RING_SAMPLES samples (2 s) used to prime the cascade when the gate opens.
    audio_ring: Vec<f32>,
    /// Total 16 kHz samples consumed; also the cooldown clock.
    total_samples: u64,
    /// Number of processed 32 ms VAD frames.
    chunk_index: u64,
    /// Number of cascade steps executed (regardless of the gate state).
    steps_done: u64,

    energy_gate_open: bool,
    gate_hold_frames: usize,
    /// Set on every closed -> open transition; the 2 s ring is replayed once it is long enough.
    needs_prime: bool,

    last_speech_chunk: u64,
    vad_ever_spoke: bool,

    /// Injected classifier scores used by unit tests for the pure state machine.
    #[cfg_attr(not(test), allow(dead_code))]
    injected_scores: VecDeque<f32>,
    /// Most recent classifier scores (diagnostics and the ignored integration test).
    #[cfg_attr(not(test), allow(dead_code))]
    last_scores: Vec<f32>,
    peak_score: f32,
}

impl WakeWordDetector {
    /// Creates a detector. Missing models are not an error: the detector degrades to
    /// WakeWordStatus::ModelsMissing so the desktop app can still run (and emit VAD events).
    pub fn new(config: WakeWordConfig) -> Result<Self> {
        let models_dir = config.models_dir.clone().unwrap_or_else(model_dir);
        let (feature_models, all_keyword_models) = Self::discover_models(Some(&models_dir));

        let keyword_models: Vec<(String, PathBuf)> = if config.keywords.is_empty() {
            all_keyword_models.clone()
        } else {
            all_keyword_models
                .iter()
                .filter(|(name, path)| {
                    config
                        .keywords
                        .iter()
                        .any(|requested| keyword_matches(requested, name, path))
                })
                .cloned()
                .collect()
        };

        let mut missing = Vec::new();
        for required in [MODEL_MELSPECTROGRAM, MODEL_EMBEDDING] {
            if !feature_models
                .iter()
                .any(|path| file_name_eq(path, required))
            {
                missing.push(required.to_string());
            }
        }
        if config.keywords.is_empty() {
            if all_keyword_models.is_empty() {
                missing.push("keyword model (*.onnx)".to_string());
            }
        } else {
            for requested in &config.keywords {
                let matched = all_keyword_models
                    .iter()
                    .any(|(name, path)| keyword_matches(requested, name, path));
                if !matched {
                    missing.push(requested.clone());
                }
            }
        }

        let mut detector = Self::base(config);

        if !missing.is_empty() {
            tracing::warn!(
                "Wake-word models unavailable in {:?}: {:?}; running in degraded mode",
                models_dir,
                missing
            );
            detector.status = WakeWordStatus::ModelsMissing { missing };
            detector.attach_vad();
            return Ok(detector);
        }

        match OwwCascade::load(&feature_models, &keyword_models) {
            Ok(cascade) => {
                detector.keyword_names =
                    cascade.keywords.iter().map(|kw| kw.name.clone()).collect();
                detector.states = (0..detector.keyword_names.len())
                    .map(|_| KeywordState::default())
                    .collect();
                detector.status = WakeWordStatus::Ready {
                    keywords: detector.keyword_names.clone(),
                };
                detector.cascade = Some(cascade);
                tracing::info!(
                    "Wake-word cascade ready ({} keyword model(s)) from {:?}",
                    detector.keyword_names.len(),
                    models_dir
                );
            }
            Err(err) => {
                tracing::warn!(
                    "Failed to initialise the wake-word cascade from {:?}: {err:#}; running in degraded mode",
                    models_dir
                );
                detector.status = WakeWordStatus::ModelsMissing {
                    missing: vec![format!("{err:#}")],
                };
            }
        }

        detector.attach_vad();
        Ok(detector)
    }

    /// Creates a detector whose classifier scores are injected instead of computed — pure
    /// state-machine tests (patience/cooldown) without ONNX models.
    #[cfg(test)]
    fn from_scorer(config: WakeWordConfig, scores: Vec<f32>) -> Self {
        let mut detector = Self::base(config);
        detector.keyword_names = vec!["test".to_string()];
        detector.states = vec![KeywordState::default()];
        detector.status = WakeWordStatus::ModelsMissing {
            missing: Vec::new(),
        };
        detector.injected_scores = scores.into();
        detector.attach_vad();
        detector
    }

    fn base(config: WakeWordConfig) -> Self {
        let cooldown_samples =
            (config.cooldown.as_secs_f64() * WAKE_WORD_SAMPLE_RATE as f64).round() as u64;
        Self {
            config,
            cooldown_samples,
            status: WakeWordStatus::ModelsMissing {
                missing: Vec::new(),
            },
            cascade: None,
            vad: None,
            keyword_names: Vec::new(),
            states: Vec::new(),
            pending: Vec::new(),
            audio_ring: Vec::with_capacity(RING_SAMPLES),
            total_samples: 0,
            chunk_index: 0,
            steps_done: 0,
            energy_gate_open: false,
            gate_hold_frames: 0,
            needs_prime: true,
            last_speech_chunk: 0,
            vad_ever_spoke: false,
            injected_scores: VecDeque::new(),
            last_scores: Vec::new(),
            peak_score: 0.0,
        }
    }

    /// Builds the VAD stage: Silero when a model can be discovered and loaded, with the
    /// deterministic energy backend as a graceful fallback (VoiceActivityDetector::new already
    /// falls back internally when the ONNX session cannot be created).
    fn attach_vad(&mut self) {
        if !self.config.vad_enabled {
            self.vad = None;
            return;
        }
        let model_path = self
            .config
            .models_dir
            .as_ref()
            .map(|dir| dir.join(MODEL_SILERO_VAD))
            .filter(|candidate| candidate.is_file())
            .or_else(|| VoiceActivityDetector::discover_silero_model().ok());
        let vad_config = VadConfig {
            threshold: self.config.vad_threshold,
            model_path,
            ..Default::default()
        };
        let vad = VoiceActivityDetector::new(vad_config);
        if !vad.is_neural() {
            tracing::info!(
                "Wake-word VAD stage running on the energy fallback (silero_vad.onnx unavailable)"
            );
        }
        self.vad = Some(vad);
    }

    /// Current detector status (ready or degraded).
    pub fn status(&self) -> WakeWordStatus {
        self.status.clone()
    }

    /// Samples, energy gate, VAD gate, and maximum score since the previous read.
    /// Contains no audio or transcription.
    pub fn take_diagnostics(&mut self) -> (u64, bool, bool, f32) {
        let peak = std::mem::take(&mut self.peak_score);
        (
            self.total_samples,
            self.energy_gate_open,
            self.vad_recent_active(),
            peak,
        )
    }

    /// True when the openWakeWord cascade is loaded and detections are possible.
    pub fn is_ready(&self) -> bool {
        matches!(self.status, WakeWordStatus::Ready { .. })
    }

    /// Keyword names that can currently be detected (empty in degraded mode).
    pub fn available_keywords(&self) -> Vec<String> {
        self.keyword_names.clone()
    }

    /// Clears every buffer, the VAD state, the patience counters and the cooldowns.
    pub fn reset(&mut self) {
        self.pending.clear();
        self.audio_ring.clear();
        self.total_samples = 0;
        self.chunk_index = 0;
        self.steps_done = 0;
        self.energy_gate_open = false;
        self.gate_hold_frames = 0;
        self.needs_prime = true;
        self.last_speech_chunk = 0;
        self.vad_ever_spoke = false;
        if let Some(vad) = self.vad.as_mut() {
            vad.reset();
        }
        if let Some(cascade) = self.cascade.as_mut() {
            cascade.clear_buffers();
        }
        for state in &mut self.states {
            *state = KeywordState::default();
        }
        self.last_scores.clear();
        self.peak_score = 0.0;
    }

    /// Discovers the openWakeWord models in models_dir (default model_dir()).
    ///
    /// Returns (feature_models, keyword_models) where feature_models contains the existing
    /// mel/embedding files and keyword_models contains (display_name, path) pairs. Discovery
    /// only lists files — it never opens or parses them, so dummy files are fine.
    pub fn discover_models(models_dir: Option<&Path>) -> (Vec<PathBuf>, Vec<(String, PathBuf)>) {
        let dir = models_dir.map(Path::to_path_buf).unwrap_or_else(model_dir);
        let mut feature_models = Vec::new();
        for required in [MODEL_MELSPECTROGRAM, MODEL_EMBEDDING] {
            let candidate = dir.join(required);
            if candidate.is_file() {
                feature_models.push(candidate);
            }
        }

        let mut keyword_models = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&dir) {
            let mut found: Vec<PathBuf> = entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.is_file())
                .filter(|path| {
                    path.extension()
                        .and_then(|extension| extension.to_str())
                        .is_some_and(|extension| extension.eq_ignore_ascii_case("onnx"))
                })
                .filter(|path| !is_reserved_model(path))
                .collect();
            found.sort();
            for path in found {
                let stem = path
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .unwrap_or_default();
                keyword_models.push((keyword_display_name(stem), path));
            }
        }

        (feature_models, keyword_models)
    }

    /// Ingests arbitrary 16 kHz mono samples and returns all events produced by them.
    ///
    /// Chunk sizes are irrelevant to the cascade: partial samples are buffered internally and
    /// consumed in 32 ms quanta, so feeding 512 / 1280 / 4410 samples produces the same steps.
    pub fn process_samples(&mut self, samples: &[f32]) -> Vec<WakeWordEvent> {
        let mut events = Vec::new();
        if samples.is_empty() {
            return events;
        }
        self.pending.extend_from_slice(samples);
        while self.pending.len() >= PROCESS_CHUNK {
            let chunk: Vec<f32> = self.pending.drain(..PROCESS_CHUNK).collect();
            self.process_chunk(&chunk, &mut events);
        }
        events
    }

    fn process_chunk(&mut self, chunk: &[f32], events: &mut Vec<WakeWordEvent>) {
        self.chunk_index += 1;
        self.total_samples += chunk.len() as u64;

        self.audio_ring.extend_from_slice(chunk);
        if self.audio_ring.len() > RING_SAMPLES {
            let overflow = self.audio_ring.len() - RING_SAMPLES;
            self.audio_ring.drain(..overflow);
        }

        // 1. Cheap RMS energy pre-gate (the idle path: nothing expensive runs below).
        let sum_squares: f32 = chunk.iter().map(|sample| sample * sample).sum();
        let rms = (sum_squares / chunk.len() as f32).sqrt();
        self.update_energy_gate(rms);

        // 2. VAD stage: always runs so speech start/end events stay accurate.
        self.process_vad_chunk(chunk, events);

        // 3. openWakeWord steps that became due with this chunk.
        let due_steps = self
            .total_samples
            .saturating_sub(MEL_LOOKBACK_SAMPLES as u64)
            / MEL_STEP_SAMPLES as u64;
        while self.steps_done < due_steps {
            self.steps_done += 1;
            self.process_step(events);
        }
    }

    fn update_energy_gate(&mut self, rms: f32) {
        let loud = rms >= self.config.energy_gate_rms;
        if loud {
            self.gate_hold_frames = ENERGY_HOLD_FRAMES;
        } else if self.gate_hold_frames > 0 {
            self.gate_hold_frames -= 1;
        }

        let open = self.gate_hold_frames > 0;
        if open && !self.energy_gate_open {
            // Speech (re)started: replay the ring so the cascade sees the audio from before
            // the gate opened (the wake word itself starts before energy/VAD confirm speech).
            self.needs_prime = true;
        }
        self.energy_gate_open = open;
    }

    fn process_vad_chunk(&mut self, chunk: &[f32], events: &mut Vec<WakeWordEvent>) {
        let Some(vad) = self.vad.as_mut() else {
            return;
        };
        for vad_event in vad.process_samples(chunk) {
            self.process_vad_event(vad_event, events);
        }
    }

    fn process_vad_event(&mut self, vad_event: VadEvent, events: &mut Vec<WakeWordEvent>) {
        match vad_event {
            VadEvent::SpeechStarted => {
                self.vad_ever_spoke = true;
                self.last_speech_chunk = self.chunk_index;
                events.push(WakeWordEvent::SpeechStarted);
            }
            VadEvent::Speaking {
                is_speech,
                probability,
            } => {
                self.vad_ever_spoke = true;
                self.last_speech_chunk = self.chunk_index;
                if is_speech && probability >= self.config.vad_threshold {
                    events.push(WakeWordEvent::SpeechActivity);
                }
            }
            VadEvent::SpeechEnded => {
                events.push(WakeWordEvent::SpeechEnded);
            }
            VadEvent::Silence => {}
        }
    }

    fn vad_recent_active(&self) -> bool {
        if !self.config.vad_enabled {
            return true;
        }
        self.vad_ever_spoke
            && self.chunk_index.saturating_sub(self.last_speech_chunk) <= VAD_ACTIVE_FRAMES as u64
    }

    fn process_step(&mut self, events: &mut Vec<WakeWordEvent>) {
        // The gate is the whole point of the cascade: when it is closed, nothing below runs.
        if !self.energy_gate_open {
            return;
        }
        let vad_recent = self.vad_recent_active();

        // Test-only injected score path: pure state machine without any ONNX inference.
        if let Some(score) = self.injected_scores.pop_front() {
            if vad_recent {
                self.feed_score(0, score, events);
            }
            return;
        }

        if self.needs_prime && self.cascade.is_some() && vad_recent {
            if self.audio_ring.len() < MIN_PRIME_SAMPLES {
                // Cold-started stream: there is not enough buffered audio to seed a 76-frame
                // embedding window yet. Keep the flag pending instead of wasting a prime.
                return;
            }
            self.needs_prime = false;
            let ring = std::mem::take(&mut self.audio_ring);
            let scores = match self.cascade.as_mut() {
                Some(cascade) => cascade.prime(&ring),
                None => None,
            };
            self.audio_ring = ring;
            if let Some(scores) = scores {
                self.last_scores = scores.clone();
                self.peak_score = scores.iter().copied().fold(self.peak_score, f32::max);
                self.feed_scores(&scores, events);
            }
            // The replay already consumed all audio up to the end of the ring; normal streaming
            // steps resume with the next 1280 samples instead of duplicating the same window.
            return;
        }

        let window = self.last_window();
        let scores = match (self.cascade.as_mut(), window) {
            (Some(cascade), Some(window)) => cascade.step(&window),
            _ => None,
        };
        if let Some(scores) = scores {
            self.last_scores = scores.clone();
            self.peak_score = scores.iter().copied().fold(self.peak_score, f32::max);
            if vad_recent {
                self.feed_scores(&scores, events);
            }
        }
    }

    fn last_window(&self) -> Option<Vec<f32>> {
        if self.audio_ring.len() < MEL_WINDOW_SAMPLES {
            return None;
        }
        let start = self.audio_ring.len() - MEL_WINDOW_SAMPLES;
        Some(self.audio_ring[start..].to_vec())
    }

    fn feed_scores(&mut self, scores: &[f32], events: &mut Vec<WakeWordEvent>) {
        for (index, score) in scores.iter().enumerate() {
            self.feed_score(index, *score, events);
        }
    }

    fn feed_score(&mut self, index: usize, score: f32, events: &mut Vec<WakeWordEvent>) {
        let Some(state) = self.states.get_mut(index) else {
            return;
        };
        if self.total_samples < state.cooldown_until_sample {
            state.consecutive = 0;
            return;
        }
        if score >= self.config.threshold {
            state.consecutive += 1;
            if state.consecutive >= self.config.patience.max(1) {
                state.consecutive = 0;
                state.cooldown_until_sample = self.total_samples + self.cooldown_samples;
                let keyword = self
                    .keyword_names
                    .get(index)
                    .cloned()
                    .unwrap_or_else(|| "unknown".to_string());
                events.push(WakeWordEvent::WordDetected { keyword, score });
            }
        } else {
            state.consecutive = 0;
        }
    }
}

impl std::fmt::Debug for WakeWordDetector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WakeWordDetector")
            .field("status", &self.status)
            .field("keywords", &self.keyword_names)
            .field("energy_gate_open", &self.energy_gate_open)
            .field("steps_done", &self.steps_done)
            .field("samples", &self.total_samples)
            .finish()
    }
}

/// Continuous microphone wake-word listener.
///
/// The cpal audio callback only downmixes/resamples and pushes samples through a channel; all
/// inference happens on a dedicated worker thread that feeds a WakeWordDetector and forwards
/// WakeWordEvents to the Receiver returned by WakeWordListener::start.
pub struct WakeWordListener {
    is_running: Arc<AtomicBool>,
    stream: Option<Stream>,
    worker: Option<JoinHandle<()>>,
    sample_tx: Option<SyncSender<Vec<f32>>>,
}

// cpal::Stream is not Send on every platform (see cpal::platform), exactly like AudioRecorder:
// the stream is only ever touched from the thread that created the listener, and the listener is
// never shared across threads.
unsafe impl Send for WakeWordListener {}

impl WakeWordListener {
    /// Opens the default input device and starts the wake-word cascade.
    ///
    /// Returns the listener and the event receiver. Dropping the receiver only stops event
    /// delivery to the caller — call WakeWordListener::stop to release the microphone.
    pub fn start(config: WakeWordConfig) -> Result<(Self, Receiver<WakeWordEvent>)> {
        let host = cpal::default_host();
        let device = host
            .default_input_device()
            .ok_or_else(|| anyhow!("No audio input device found for the wake word listener"))?;
        let device_name = device.name().unwrap_or_else(|_| "unknown".to_string());
        let supported = device
            .default_input_config()
            .map_err(|e| anyhow!("Cannot query the default microphone configuration: {e}"))?;
        let sample_format = supported.sample_format();
        let channels = supported.channels();
        let source_rate = supported.sample_rate().0;
        let stream_config: cpal::StreamConfig = supported.into();

        // Load the models before touching the microphone so configuration errors surface here.
        let detector = WakeWordDetector::new(config)?;
        let status = detector.status();
        if let WakeWordStatus::ModelsMissing { missing } = &status {
            tracing::warn!(
                "Wake-word listener starting without models ({missing:?}); only VAD events will be emitted"
            );
        }

        let running = Arc::new(AtomicBool::new(true));
        let (event_tx, event_rx) = mpsc::channel::<WakeWordEvent>();
        let (sample_tx, sample_rx) = mpsc::sync_channel::<Vec<f32>>(SAMPLE_QUEUE_DEPTH);

        let worker_running = Arc::clone(&running);
        let worker = std::thread::Builder::new()
            .name("molvi-wakeword".to_string())
            .spawn(move || Self::worker_loop(detector, sample_rx, event_tx, worker_running))
            .map_err(|e| anyhow!("Cannot spawn the wake word worker thread: {e}"))?;

        let raise_err = |err| tracing::error!("Wake word input stream error: {err}");
        let callback_running = Arc::clone(&running);
        let tx_f32 = sample_tx.clone();
        let tx_i16 = sample_tx.clone();
        let tx_u16 = sample_tx.clone();

        let built = match sample_format {
            SampleFormat::F32 => device.build_input_stream(
                &stream_config,
                move |data: &[f32], _: &cpal::InputCallbackInfo| {
                    Self::push_f32(data, channels, source_rate, &callback_running, &tx_f32);
                },
                raise_err,
                None,
            ),
            SampleFormat::I16 => device.build_input_stream(
                &stream_config,
                move |data: &[i16], _: &cpal::InputCallbackInfo| {
                    let floats: Vec<f32> = data
                        .iter()
                        .map(|&sample| sample.to_float_sample())
                        .collect();
                    Self::push_f32(&floats, channels, source_rate, &callback_running, &tx_i16);
                },
                raise_err,
                None,
            ),
            SampleFormat::U16 => device.build_input_stream(
                &stream_config,
                move |data: &[u16], _: &cpal::InputCallbackInfo| {
                    let floats: Vec<f32> = data
                        .iter()
                        .map(|&sample| sample.to_float_sample())
                        .collect();
                    Self::push_f32(&floats, channels, source_rate, &callback_running, &tx_u16);
                },
                raise_err,
                None,
            ),
            other => {
                running.store(false, Ordering::SeqCst);
                drop(sample_tx);
                let _ = worker.join();
                return Err(anyhow!("Unsupported microphone sample format: {other:?}"));
            }
        };

        let stream = match built {
            Ok(stream) => stream,
            Err(err) => {
                running.store(false, Ordering::SeqCst);
                drop(sample_tx);
                let _ = worker.join();
                return Err(anyhow!("Cannot open the default microphone stream: {err}"));
            }
        };

        if let Err(err) = stream.play() {
            running.store(false, Ordering::SeqCst);
            drop(stream);
            drop(sample_tx);
            let _ = worker.join();
            return Err(anyhow!("Cannot start the microphone stream: {err}"));
        }

        tracing::info!(
            "Wake-word listener started on '{device_name}' ({source_rate} Hz, {channels} ch, {sample_format:?})"
        );

        Ok((
            Self {
                is_running: running,
                stream: Some(stream),
                worker: Some(worker),
                sample_tx: Some(sample_tx),
            },
            event_rx,
        ))
    }

    /// Stops the microphone stream and joins the inference worker.
    pub fn stop(&mut self) {
        self.is_running.store(false, Ordering::SeqCst);
        // Dropping the stream stops the audio callback.
        self.stream.take();
        // Dropping the sender disconnects the worker's channel so it can exit promptly.
        self.sample_tx.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }

    /// True while the microphone stream and the inference worker are running.
    pub fn is_running(&self) -> bool {
        self.is_running.load(Ordering::Relaxed)
    }

    fn worker_loop(
        mut detector: WakeWordDetector,
        sample_rx: Receiver<Vec<f32>>,
        event_tx: Sender<WakeWordEvent>,
        running: Arc<AtomicBool>,
    ) {
        while running.load(Ordering::Relaxed) {
            match sample_rx.recv_timeout(Duration::from_millis(100)) {
                Ok(samples) => {
                    for event in detector.process_samples(&samples) {
                        if event_tx.send(event).is_err() {
                            // Desktop dropped the receiver; stop burning CPU on inference.
                            running.store(false, Ordering::SeqCst);
                            return;
                        }
                    }
                }
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
    }

    fn push_f32(
        data: &[f32],
        channels: u16,
        source_rate: u32,
        running: &AtomicBool,
        tx: &SyncSender<Vec<f32>>,
    ) {
        if data.is_empty() || !running.load(Ordering::Relaxed) {
            return;
        }
        // Downmix to mono.
        let channel_count = channels.max(1) as usize;
        let mono: Vec<f32> = if channel_count == 1 {
            data.to_vec()
        } else {
            let mut mono = Vec::with_capacity(data.len() / channel_count);
            for frame in data.chunks_exact(channel_count) {
                mono.push(frame.iter().sum::<f32>() / channel_count as f32);
            }
            mono
        };
        if mono.is_empty() {
            return;
        }
        // Resample to 16 kHz with the same linear resampler the rest of molvi-core uses.
        let samples = if source_rate == WAKE_WORD_SAMPLE_RATE {
            mono
        } else {
            AudioRecorder::resample_linear(&mono, source_rate, TARGET_SAMPLE_RATE)
        };
        if samples.is_empty() {
            return;
        }
        match tx.try_send(samples) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                // The worker fell behind: drop this chunk instead of growing the queue.
                tracing::debug!("Wake-word sample queue full; dropping a microphone chunk");
            }
            Err(TrySendError::Disconnected(_)) => {}
        }
    }
}

impl Drop for WakeWordListener {
    fn drop(&mut self) {
        self.stop();
    }
}

impl std::fmt::Debug for WakeWordListener {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WakeWordListener")
            .field("is_running", &self.is_running())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::AtomicU64;

    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    /// Unique temporary directory without the tempfile crate.
    fn unique_temp_dir(tag: &str) -> PathBuf {
        let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "molviflow-wakeword-{tag}-{}-{nanos}-{counter}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temporary directory");
        dir
    }

    fn empty_model_dir(tag: &str) -> PathBuf {
        unique_temp_dir(tag)
    }

    /// Deterministic non-silent signal with the requested amplitude.
    fn tone(amplitude: f32, samples: usize) -> Vec<f32> {
        (0..samples)
            .map(|index| amplitude * (index as f32 * 0.2).sin())
            .collect()
    }

    fn detector_without_models(tag: &str) -> WakeWordDetector {
        let config = WakeWordConfig {
            models_dir: Some(empty_model_dir(tag)),
            ..Default::default()
        };
        WakeWordDetector::new(config).expect("detector creation must not fail without models")
    }

    #[test]
    fn continuous_command_emits_activity_but_silence_hangover_does_not() {
        let mut detector = WakeWordDetector::base(WakeWordConfig::default());
        let mut events = Vec::new();
        detector.process_vad_event(VadEvent::SpeechStarted, &mut events);
        events.clear(); // Keyword detection occurs during this same utterance.
        detector.process_vad_event(
            VadEvent::Speaking {
                probability: 0.9,
                is_speech: true,
            },
            &mut events,
        );
        assert_eq!(events, vec![WakeWordEvent::SpeechActivity]);
        events.clear();
        detector.process_vad_event(
            VadEvent::Speaking {
                probability: 0.1,
                is_speech: true,
            },
            &mut events,
        );
        assert!(events.is_empty(), "VAD hangover is not continuing speech");
        detector.process_vad_event(VadEvent::SpeechEnded, &mut events);
        assert_eq!(events, vec![WakeWordEvent::SpeechEnded]);
    }

    fn scorer_config() -> WakeWordConfig {
        WakeWordConfig {
            models_dir: None,
            keywords: Vec::new(),
            threshold: 0.5,
            patience: 2,
            cooldown: Duration::from_secs(2),
            vad_enabled: false,
            vad_threshold: 0.5,
            // A zero threshold keeps the energy gate open for the pure state-machine tests.
            energy_gate_rms: 0.0,
        }
    }

    #[test]
    fn energy_gate_opens_and_closes() {
        let mut detector = detector_without_models("gate");
        assert!(!detector.energy_gate_open, "gate must start closed");

        // Loud signal opens the gate.
        detector.process_samples(&tone(0.5, PROCESS_CHUNK * 4));
        assert!(
            detector.energy_gate_open,
            "loud audio must open the energy gate"
        );

        // Silence closes it after the hold window (~512 ms).
        detector.process_samples(&vec![0.0f32; PROCESS_CHUNK * (ENERGY_HOLD_FRAMES + 2)]);
        assert!(
            !detector.energy_gate_open,
            "the gate must close after the hold window of silence"
        );
    }

    #[test]
    fn patience_requires_consecutive_scores() {
        // Scores per cascade step: one detection only after two consecutive values >= threshold.
        let mut detector =
            WakeWordDetector::from_scorer(scorer_config(), vec![0.9, 0.4, 0.9, 0.9, 0.9, 0.9]);
        let mut events = Vec::new();
        for _ in 0..8 {
            events.extend(detector.process_samples(&tone(0.2, MEL_STEP_SAMPLES)));
        }
        let detected: Vec<f32> = events
            .iter()
            .filter_map(|event| match event {
                WakeWordEvent::WordDetected { score, .. } => Some(*score),
                _ => None,
            })
            .collect();
        assert_eq!(
            detected,
            vec![0.9],
            "a single high score must not trigger; two consecutive scores must"
        );
    }

    #[test]
    fn cooldown_suppresses_repeated_detections() {
        let mut config = scorer_config();
        config.patience = 1;
        config.cooldown = Duration::from_secs(2);
        let mut detector = WakeWordDetector::from_scorer(config, vec![0.9; 64]);
        let mut events = Vec::new();
        // 51200 samples = 3.2 s -> initial detection + one repeat after the 2 s cooldown.
        for _ in 0..40 {
            events.extend(detector.process_samples(&tone(0.2, MEL_STEP_SAMPLES)));
        }
        let detected = events
            .iter()
            .filter(|event| matches!(event, WakeWordEvent::WordDetected { .. }))
            .count();
        assert_eq!(
            detected, 2,
            "expected one detection plus one after the cooldown, got {detected}"
        );
    }

    #[test]
    fn keyword_display_name_normalization() {
        assert_eq!(keyword_display_name("hey_jarvis_v0.1"), "hey_jarvis");
        assert_eq!(keyword_display_name("hey_jarvis_v0.1.onnx"), "hey_jarvis");
        assert_eq!(keyword_display_name("hey_jarvis"), "hey_jarvis");
        assert_eq!(keyword_display_name("ok_nabaztag_v2"), "ok_nabaztag");
        assert_eq!(keyword_display_name("custom_ru_v1.0.0"), "custom_ru");
        // Not a version suffix: keep the stem untouched.
        assert_eq!(keyword_display_name("weird_v_thing"), "weird_v_thing");
        assert_eq!(keyword_display_name("alexa"), "alexa");
    }

    #[test]
    fn discover_models_lists_dummy_files() {
        let dir = unique_temp_dir("discovery");
        for name in [
            "melspectrogram.onnx",
            "embedding_model.onnx",
            "hey_jarvis_v0.1.onnx",
            "silero_vad.onnx",
            "notes.txt",
        ] {
            fs::write(dir.join(name), []).expect("write dummy file");
        }
        fs::create_dir_all(dir.join("nested.onnx")).expect("create nested dir");

        let (features, keywords) = WakeWordDetector::discover_models(Some(&dir));

        assert_eq!(features.len(), 2);
        assert_eq!(
            features[0].file_name().and_then(|name| name.to_str()),
            Some("melspectrogram.onnx")
        );
        assert_eq!(
            features[1].file_name().and_then(|name| name.to_str()),
            Some("embedding_model.onnx")
        );
        assert_eq!(
            keywords.len(),
            1,
            "silero/txt/directory entries must be skipped"
        );
        assert_eq!(keywords[0].0, "hey_jarvis");
        assert_eq!(
            keywords[0].1.file_name().and_then(|name| name.to_str()),
            Some("hey_jarvis_v0.1.onnx")
        );

        fs::remove_dir_all(&dir).expect("clean up temporary directory");
    }

    #[test]
    fn frame_buffer_keeps_only_latest_frames() {
        let mut buffer = FrameBuffer::new(MEL_BINS, MEL_BUFFER_MAX_FRAMES);
        assert_eq!(buffer.len(), 0);

        for frame_index in 0..MEL_BUFFER_MAX_FRAMES + 100 {
            let frame = vec![frame_index as f32; MEL_BINS];
            buffer.push_frame(&frame);
        }

        assert_eq!(buffer.len(), MEL_BUFFER_MAX_FRAMES);
        assert_eq!(
            buffer.first_frame().expect("first frame")[0],
            100.0,
            "oldest frames must be trimmed away"
        );
        let last = buffer
            .last_frames_flat(EMBEDDING_WINDOW_FRAMES)
            .expect("last 76 frames");
        assert_eq!(last.len(), EMBEDDING_WINDOW_FRAMES * MEL_BINS);
        assert_eq!(
            last[last.len() - 1],
            (MEL_BUFFER_MAX_FRAMES + 99) as f32,
            "the newest frame must stay at the end"
        );
        assert!(buffer.frames_range(MEL_BUFFER_MAX_FRAMES - 1, 2).is_none());
    }

    #[test]
    fn mel_windowing_math_matches_upstream() {
        // 1280 new samples + 480 look-back = the 1760 sample window fed to the mel model.
        assert_eq!(MEL_WINDOW_SAMPLES, 1760);
        assert_eq!(MEL_STEP_SAMPLES, 1280);
        assert_eq!(MEL_LOOKBACK_SAMPLES, 480);
        assert_eq!(MEL_HOP_SAMPLES, 160);
        assert_eq!(MEL_FRAMES_PER_STEP, 8);
        assert_eq!(MEL_FRAMES_PER_STEP, MEL_STEP_SAMPLES / MEL_HOP_SAMPLES);

        // Upstream mel output: F = (n_samples - 512) / 160 + 1.
        let frames_for = |samples: usize| (samples - 512) / MEL_HOP_SAMPLES + 1;
        assert_eq!(
            frames_for(MEL_WINDOW_SAMPLES),
            8,
            "1760 samples -> 8 frames"
        );
        assert_eq!(frames_for(MEL_STEP_SAMPLES), 5, "1280 samples -> 5 frames");
        assert_eq!(
            frames_for(RING_SAMPLES),
            197,
            "the 2 s ring produces 197 mel frames"
        );

        // One 2 s ring must fill the classifier window (16 embeddings = 1.28 s).
        const {
            assert!(EMBEDDING_WINDOW_FRAMES * MEL_HOP_SAMPLES < RING_SAMPLES);
            assert!(CLASSIFIER_WINDOW_FRAMES * MEL_STEP_SAMPLES <= RING_SAMPLES);
        }
    }

    #[test]
    fn chunk_sizes_do_not_change_frame_count() {
        let total_samples = 16_000usize;

        let run = |chunk: usize| -> u64 {
            let mut detector = detector_without_models("chunks");
            let signal = tone(0.5, total_samples);
            let mut remaining = total_samples;
            let mut offset = 0;
            while remaining > 0 {
                let take = chunk.min(remaining);
                detector.process_samples(&signal[offset..offset + take]);
                offset += take;
                remaining -= take;
            }
            detector.steps_done
        };

        let expected =
            ((total_samples - total_samples % PROCESS_CHUNK) as u64).saturating_sub(480) / 1280;
        for chunk in [11usize, 512, 1000, 1280, 4410, 16_000] {
            let steps = run(chunk);
            assert_eq!(
                steps, expected,
                "chunk size {chunk} produced {steps} steps, expected {expected}"
            );
        }
    }

    #[test]
    fn missing_models_degrade_gracefully() {
        let dir = empty_model_dir("missing");
        let config = WakeWordConfig {
            models_dir: Some(dir.clone()),
            keywords: vec!["hey_jarvis".to_string()],
            ..Default::default()
        };
        let mut detector =
            WakeWordDetector::new(config).expect("new() must succeed without models");

        assert!(!detector.is_ready());
        assert!(detector.available_keywords().is_empty());
        match detector.status() {
            WakeWordStatus::ModelsMissing { missing } => {
                assert!(missing.contains(&MODEL_MELSPECTROGRAM.to_string()));
                assert!(missing.contains(&MODEL_EMBEDDING.to_string()));
                assert!(missing.contains(&"hey_jarvis".to_string()));
            }
            other => panic!("expected ModelsMissing, got {other:?}"),
        }

        // Degraded mode still accepts audio and reports VAD events.
        let events = detector.process_samples(&tone(0.5, PROCESS_CHUNK * 4));
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, WakeWordEvent::WordDetected { .. })),
            "a degraded detector must never emit detections"
        );

        fs::remove_dir_all(&dir).expect("clean up temporary directory");
    }

    #[test]
    fn reset_clears_state_and_buffers() {
        let mut detector = detector_without_models("reset");
        detector.process_samples(&tone(0.5, PROCESS_CHUNK * 8));
        assert!(detector.energy_gate_open);
        assert!(detector.steps_done > 0);
        assert!(!detector.audio_ring.is_empty());

        detector.reset();

        assert!(!detector.energy_gate_open);
        assert_eq!(detector.steps_done, 0);
        assert_eq!(detector.total_samples, 0);
        assert_eq!(detector.chunk_index, 0);
        assert!(detector.audio_ring.is_empty());
        assert!(detector.pending.is_empty());
        assert!(detector.needs_prime);
        assert!(detector.states.iter().all(|state| state.consecutive == 0));
        assert_eq!(
            detector.status(),
            WakeWordStatus::ModelsMissing {
                missing: vec![
                    MODEL_MELSPECTROGRAM.to_string(),
                    MODEL_EMBEDDING.to_string(),
                    "keyword model (*.onnx)".to_string(),
                ],
            }
        );
    }

    #[test]
    fn model_dir_points_to_models_folder() {
        let dir = model_dir();
        assert_eq!(
            dir.file_name().and_then(|name| name.to_str()),
            Some("models")
        );
        assert!(!dir.as_os_str().is_empty());
    }

    #[test]
    fn public_types_are_send() {
        fn assert_send<T: Send>() {}
        assert_send::<WakeWordDetector>();
        assert_send::<WakeWordListener>();
        assert_send::<WakeWordEvent>();
        assert_send::<WakeWordConfig>();
        assert_send::<WakeWordStatus>();
        assert_send::<std::sync::mpsc::Receiver<WakeWordEvent>>();
    }

    #[test]
    fn gate_open_schedules_priming_and_keeps_flag_pending() {
        // A 2 s ring is required to seed one 76-frame embedding window plus the mel context.
        const {
            assert!(RING_SAMPLES > MIN_PRIME_SAMPLES);
            assert!(MIN_PRIME_SAMPLES >= EMBEDDING_WINDOW_FRAMES * MEL_HOP_SAMPLES);
        }

        let config = WakeWordConfig {
            models_dir: Some(empty_model_dir("priming")),
            energy_gate_rms: 0.004,
            ..Default::default()
        };
        let mut detector = WakeWordDetector::new(config).expect("detector");
        assert!(detector.needs_prime, "a fresh detector starts unprimed");

        // Digital silence keeps the gate closed; nothing changes.
        detector.process_samples(&vec![0.0f32; PROCESS_CHUNK * 4]);
        assert!(!detector.energy_gate_open);
        assert!(detector.needs_prime);

        // Any closed -> open transition schedules the ring replay (the wake word itself starts
        // before the energy gate opens).
        detector.process_samples(&tone(0.5, PROCESS_CHUNK * 2));
        assert!(detector.energy_gate_open, "loud audio must open the gate");
        assert!(
            detector.needs_prime,
            "gate opening must schedule priming of the ring"
        );

        // The ring is still far shorter than MIN_PRIME_SAMPLES: the pending flag must survive
        // steps instead of being consumed by a useless prime.
        assert!(detector.audio_ring.len() < MIN_PRIME_SAMPLES);
        assert!(detector.steps_done > 0, "steps must have run");
        detector.process_samples(&tone(0.5, PROCESS_CHUNK * 2));
        assert!(
            detector.needs_prime,
            "priming must stay pending while the ring is too short"
        );

        detector.reset();
        assert!(detector.needs_prime);
        assert!(!detector.energy_gate_open);
    }

    /// Manual integration test against the real openWakeWord models. Not required for CI:
    ///
    ///   cargo test -p molvi-core -- --ignored integration_real_models
    #[test]
    #[ignore = "requires openWakeWord models in the Molviflow model directory"]
    fn integration_real_models_print_scores_for_silence() {
        let dir = model_dir();
        println!("looking for openWakeWord models in {}", dir.display());

        let mut detector = WakeWordDetector::new(WakeWordConfig::default())
            .expect("detector creation must not fail");
        match detector.status() {
            WakeWordStatus::Ready { keywords } => println!("READY, keywords = {keywords:?}"),
            WakeWordStatus::ModelsMissing { missing } => {
                println!("MODELS MISSING: {missing:?}");
                return;
            }
        }

        // 3 s of digital silence: the energy gate must stay closed and no inference may run.
        let silence = vec![0.0f32; WAKE_WORD_SAMPLE_RATE as usize * 3];
        let events = detector.process_samples(&silence);
        println!(
            "silence: gate_open={} steps={} last_scores={:?} events={events:?}",
            detector.energy_gate_open, detector.steps_done, detector.last_scores
        );
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, WakeWordEvent::WordDetected { .. })),
            "digital silence must never trigger a wake word"
        );
        assert!(
            !detector.energy_gate_open,
            "the energy gate must stay closed on digital silence"
        );

        // Synthetic 440 Hz tone: opens the energy gate, prints classifier scores for a
        // non-keyword signal (expected to stay far below the detection threshold).
        let tone: Vec<f32> = (0..WAKE_WORD_SAMPLE_RATE as usize * 2)
            .map(|index| {
                0.05 * (2.0 * std::f32::consts::PI * 440.0 * index as f32
                    / WAKE_WORD_SAMPLE_RATE as f32)
                    .sin()
            })
            .collect();
        let events = detector.process_samples(&tone);
        println!(
            "440 Hz tone: gate_open={} steps={} last_scores={:?} events={events:?}",
            detector.energy_gate_open, detector.steps_done, detector.last_scores
        );
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, WakeWordEvent::WordDetected { .. })),
            "a 440 Hz tone must not trigger a wake word"
        );
    }
}
