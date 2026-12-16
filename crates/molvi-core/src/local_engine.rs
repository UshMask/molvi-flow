//! Local offline GigaAM speech recognition via ONNX Runtime.

use anyhow::{anyhow, Context, Result};
use ort::session::builder::GraphOptimizationLevel;
use ort::session::{Session, SessionOutputs};
use ort::value::Tensor;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::ctc::{ctc_greedy_decode_with_blank, parse_vocab, stitch_overlap, BLANK_ID};
use crate::mel::{MelFrontend, N_MELS, SAMPLE_RATE};
use crate::model_manager::{ModelManager, VerifyReport, MULTILINGUAL_DECODER, V4_PREPROCESSOR};
use crate::settings::{local_asr_language_index, LocalAsrModel, LocalDevice};

pub const CHUNK_SECONDS: usize = 25;
pub const OVERLAP_SECONDS: usize = 2;
/// First draft only. Subsequent corrections keep the regular cadence.
pub const FIRST_DRAFT_MS: u64 = 370;
pub const EMPTY_DRAFT_RETRY_MS: u64 = 120;

#[derive(Clone)]
pub struct LocalEngine {
    inner: Arc<Mutex<Option<LoadedModel>>>,
    v3_paths: Arc<(PathBuf, PathBuf)>,
    model: LocalAsrModel,
    model_path: PathBuf,
    vocab_path: PathBuf,
    /// Install/verify/remove lifecycle for this model's files.
    models: ModelManager,
    hybrid_benchmark: bool,
}

struct LoadedModel {
    lm: Option<crate::speech_quality::LanguageModel>,
    speech: crate::vad::VoiceActivityDetector,
    model: LocalAsrModel,
    requested_device: LocalDevice,
    provider: String,
    session: Session,
    preprocessor: Option<Session>,
    decoder: Option<Session>,
    vocab: HashMap<usize, String>,
}

impl LocalEngine {
    /// Discovers existing GigaAM models or prepares for download
    pub fn new() -> Result<Self> {
        let (model_path, vocab_path) = Self::discover_model_files()?;
        let v3_paths = Arc::new((model_path.clone(), vocab_path.clone()));
        let models_dir = model_path
            .parent()
            .map(|parent| parent.to_path_buf())
            .unwrap_or_else(|| PathBuf::from("models"));
        Ok(Self {
            inner: Arc::new(Mutex::new(None)),
            v3_paths,
            model: LocalAsrModel::GigaAmV3,
            model_path,
            vocab_path,
            models: ModelManager::new(models_dir),
            hybrid_benchmark: false,
        })
    }

    /// Select a model while sharing the inference cache across all selections.
    pub fn for_model(&self, model: LocalAsrModel) -> Self {
        if self.model == model {
            return self.clone();
        }
        let (model_path, vocab_path) = model.paths(&self.v3_paths);
        let models = ModelManager::new(model_path.parent().expect("model directory").into());
        Self {
            inner: Arc::clone(&self.inner),
            v3_paths: Arc::clone(&self.v3_paths),
            model,
            model_path,
            vocab_path,
            models,
            hybrid_benchmark: self.hybrid_benchmark,
        }
    }

    /// Dedicated cache for an explicit experiment. Production engines and
    /// strict DirectML requests never silently reuse a CPU-partitioned graph.
    #[doc(hidden)]
    pub fn for_hybrid_benchmark(&self) -> Self {
        Self {
            hybrid_benchmark: true,
            inner: Arc::new(Mutex::new(None)),
            ..self.clone()
        }
    }

    /// Discovers GigaAM model paths in standard locations
    pub fn discover_model_files() -> Result<(PathBuf, PathBuf)> {
        let search_dirs = [
            // 1. Molviflow data folder
            std::env::var("APPDATA")
                .map(|p| PathBuf::from(p).join("Molviflow").join("models"))
                .ok(),
            // 2. Existing VoiceTranslate data folder
            std::env::var("APPDATA")
                .map(|p| PathBuf::from(p).join("VoiceTranslate").join("models"))
                .ok(),
            // 3. User documents folder
            std::env::var("USERPROFILE")
                .map(|p| {
                    PathBuf::from(p)
                        .join("Documents")
                        .join("VoiceTranslate")
                        .join("models")
                })
                .ok(),
        ];

        for dir in search_dirs.into_iter().flatten() {
            let onnx = dir.join("v3_e2e_ctc.int8.onnx");
            let vocab = dir.join("v3_e2e_ctc_vocab.txt");
            if onnx.exists() && vocab.exists() {
                tracing::info!("Found GigaAM model at: {:?}", dir);
                return Ok((onnx, vocab));
            }
        }

        // Default path in Molviflow models dir if not yet downloaded
        let default_dir = std::env::var("APPDATA")
            .map(|p| PathBuf::from(p).join("Molviflow").join("models"))
            .unwrap_or_else(|_| PathBuf::from("models"));
        let onnx = default_dir.join("v3_e2e_ctc.int8.onnx");
        let vocab = default_dir.join("v3_e2e_ctc_vocab.txt");
        Ok((onnx, vocab))
    }

    /// True when every required file exists with the published size.
    ///
    /// This checks metadata only, so it is safe before every dictation.
    /// [`Self::verify_installation`] also checks the hashes.
    pub fn is_installed(&self) -> bool {
        self.models.is_installed_fast(&self.model.manifest())
    }

    /// Gets model and vocab paths
    pub fn paths(&self) -> (&PathBuf, &PathBuf) {
        (&self.model_path, &self.vocab_path)
    }

    /// Downloads the GigaAM model from its pinned release when it is missing
    /// or broken.
    ///
    /// Every file is streamed
    /// into a `.part` file (see [`crate::model_manager::DownloadSink`]), hashed while
    /// it arrives, and only a size + SHA-256 match is renamed into place. A failed or
    /// cancelled download therefore cannot leave a half-installed model - cancelling
    /// the future drops the sink, which deletes the partial file.
    pub async fn ensure_installed<F>(&self, mut progress_cb: F) -> Result<()>
    where
        F: FnMut(f32, &str),
    {
        let manifest = self.model.manifest();
        let total_bytes = manifest.total_size();

        // Cheap fast path: exact sizes on disk and a marker that says these exact
        // files already passed the hash. Nothing to download, nothing to hash.
        if self.models.is_installed_fast(&manifest) && self.models.marker_covers(&manifest) {
            progress_cb(1.0, "Модель GigaAM уже установлена и проверена");
            return Ok(());
        }

        // Keep valid files from a previous install or a manual copy.
        progress_cb(0.0, "Проверка файлов модели GigaAM...");
        let report = self.models.verify(&manifest)?;
        if report.ok {
            progress_cb(1.0, "Модель GigaAM уже установлена и проверена");
            return Ok(());
        }

        // Streaming model download: this is the one network path that cannot go
        // through NetClient (which buffers JSON bodies). Keep an explicit connect
        // budget and a hard total cap so a stalled server cannot hang the install.
        let client = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(20))
            .timeout(std::time::Duration::from_secs(15 * 60))
            .build()
            .context("не удалось создать HTTP-клиент для загрузки модели")?;
        let mut done_bytes: u64 = 0;

        for file in &manifest.files {
            if report.verified.iter().any(|name| name == &file.name) {
                done_bytes += file.size;
                progress_cb(
                    download_progress(done_bytes, total_bytes),
                    "Часть файлов модели уже проверена",
                );
                continue;
            }

            progress_cb(
                download_progress(done_bytes, total_bytes),
                &format!("Скачивание модели ({} МБ)…", megabytes(total_bytes)),
            );

            let mut response = client
                .get(file.url.as_str())
                .send()
                .await
                .with_context(|| format!("не удалось начать загрузку {}", file.url))?
                .error_for_status()
                .with_context(|| format!("сервер отклонил загрузку {}", file.url))?;

            // The sink owns the `.part` file; if anything below fails we abort it
            // explicitly, and dropping it would clean up anyway.
            let mut sink = self.models.begin_download(file)?;
            loop {
                let chunk = match response.chunk().await {
                    Ok(Some(chunk)) => chunk,
                    Ok(None) => break,
                    Err(error) => {
                        sink.abort();
                        return Err(anyhow!("загрузка {} прервалась: {error}", file.name));
                    }
                };
                if let Err(error) = sink.write(&chunk) {
                    sink.abort();
                    return Err(error);
                }
                let received = done_bytes + sink.bytes_written();
                progress_cb(
                    download_progress(received, total_bytes),
                    &format!(
                        "Скачивание модели: {}% ({} из {} МБ)",
                        download_percent(received, total_bytes),
                        megabytes(received),
                        megabytes(total_bytes),
                    ),
                );
            }

            // Size + SHA-256 are checked here; only then does the .part get renamed.
            sink.finish(file)
                .with_context(|| format!("файл {} не прошёл проверку после загрузки", file.name))?;
            done_bytes += file.size;
            progress_cb(
                download_progress(done_bytes, total_bytes),
                "Файл модели проверен",
            );
        }

        // Verify the complete installation and refresh its marker.
        progress_cb(0.99, "Проверка контрольных сумм модели GigaAM...");
        let final_report = self.models.verify(&manifest)?;
        if !final_report.ok {
            return Err(anyhow!(
                "модель GigaAM не прошла проверку после загрузки: отсутствуют {:?}, повреждены {:?}",
                final_report.missing,
                final_report.corrupt
            ));
        }
        progress_cb(1.0, "Модель GigaAM успешно загружена и проверена");
        Ok(())
    }

    /// Hashes the installed GigaAM files against their published SHA-256 and
    /// refreshes the `verified.json` marker. Cheap enough for a "Check model"
    /// button in settings, too slow for startup.
    pub fn verify_installation(&self) -> Result<VerifyReport> {
        self.models.verify(&self.model.manifest())
    }

    /// Offline install using the same pinned manifest as network downloads.
    pub fn import_model(
        &self,
        source: &std::path::Path,
        progress: impl FnMut(f32) -> bool,
    ) -> Result<()> {
        self.models
            .import_directory(&self.model.manifest(), source, progress)
    }

    /// Loads the ONNX Runtime session and vocabulary into memory
    pub fn ensure_loaded(&self) -> Result<()> {
        self.ensure_loaded_on(LocalDevice::Auto)
    }

    /// Explicit user action; removes only files listed in the GigaAM manifest.
    pub fn remove_installation(&self) -> Result<()> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard
            .as_ref()
            .is_some_and(|loaded| loaded.model == self.model)
        {
            guard.take();
        }
        self.models.remove_installed(&self.model.manifest())
    }
    pub fn unload(&self) {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).take();
    }
    pub fn execution_provider(&self) -> Option<String> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|m| m.provider.clone())
    }
    pub fn ensure_loaded_on(&self, device: LocalDevice) -> Result<()> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        self.load_if_needed(&mut guard, device)
    }

    fn load_if_needed(&self, guard: &mut Option<LoadedModel>, device: LocalDevice) -> Result<()> {
        if guard
            .as_ref()
            .is_some_and(|m| m.model == self.model && m.requested_device == device)
        {
            return Ok(());
        }

        if !self.is_installed() {
            return Err(anyhow!(
                "Модель {} не установлена. Скачайте её в настройках.",
                self.model.label()
            ));
        }

        tracing::info!("Loading GigaAM ONNX model: {:?}", self.model_path);

        // Parse vocabulary
        let vocab = if self.model == LocalAsrModel::V4Rnnt {
            crate::ctc::sentence_pieces(&std::fs::read(&self.vocab_path)?)?
        } else {
            parse_vocab(&std::fs::read_to_string(&self.vocab_path)?)
        };

        // Initialize (or reuse) the single process-wide ORT environment.
        let env = crate::ort_runtime::shared_environment()
            .map_err(|e| anyhow!("Failed to init ORT environment: {e}"))?;

        // Release the previous model before a device change to avoid double allocation.
        guard.take();
        let hybrid = self.hybrid_benchmark && device == LocalDevice::Auto;
        let build_session = |path: &std::path::Path, directml: bool| -> Result<Session> {
            let mut builder = Session::builder(&env)
                .map_err(|e| anyhow!("{e}"))?
                .with_optimization_level(GraphOptimizationLevel::Level3)
                .map_err(|e| anyhow!("{e}"))?
                .with_intra_threads(4)
                .map_err(|e| anyhow!("{e}"))?
                .with_config_entry("session.intra_op.allow_spinning", "0")
                .map_err(|e| anyhow!("{e}"))?;
            if directml {
                builder = builder
                    .with_memory_pattern(false)
                    .map_err(|e| anyhow!("{e}"))?
                    .with_parallel_execution(false)
                    .map_err(|e| anyhow!("{e}"))?
                    .with_config_entry(
                        "session.disable_cpu_ep_fallback",
                        if hybrid { "0" } else { "1" },
                    )
                    .map_err(|e| anyhow!("{e}"))?
                    .with_execution_providers([ort::ep::DirectML::default()
                        .build()
                        .error_on_failure()])
                    .map_err(|e| anyhow!("{e}"))?;
            }
            builder.commit_from_file(path).map_err(|e| anyhow!("{e}"))
        };
        let build = |directml| -> Result<_> {
            let session = build_session(&self.model_path, directml)?;
            let preprocessor = if matches!(
                self.model,
                LocalAsrModel::GigaAmV4 | LocalAsrModel::V4Fp32 | LocalAsrModel::V4Rnnt
            ) {
                Some(build_session(
                    &self.model_path.with_file_name(V4_PREPROCESSOR),
                    directml && !hybrid,
                )?)
            } else {
                None
            };
            let decoder = if self.model == LocalAsrModel::V4Rnnt {
                Some(build_session(
                    &self.model_path.with_file_name("v4_rnnt_advance.onnx"),
                    directml && !hybrid,
                )?)
            } else if self.model == LocalAsrModel::MultilingualV2 {
                Some(build_session(
                    &self.model_path.with_file_name(MULTILINGUAL_DECODER),
                    directml && !hybrid,
                )?)
            } else {
                None
            };
            Ok((session, preprocessor, decoder))
        };
        let ((session, preprocessor, decoder), provider) = match device {
            LocalDevice::Cpu => (build(false)?, "CPU".to_string()),
            LocalDevice::DirectMl => (
                build(true).map_err(|e| {
                    anyhow!("DirectML недоступен для этой модели: {e}. Выберите CPU или Auto.")
                })?,
                "DirectML (CPU fallback disabled)".into(),
            ),
            LocalDevice::Auto if hybrid => (
                build(true)?,
                "DirectML requested, CPU partitioning allowed (experiment)".into(),
            ),
            // The pinned v4 INT8 graph has CPU-only nodes in this ORT build.
            // Do not pay for a failed strict session on every cold start.
            // Explicit DirectML above is still strict and reports the failure.
            LocalDevice::Auto
                if matches!(
                    self.model,
                    LocalAsrModel::GigaAmV4 | LocalAsrModel::V4Fp32 | LocalAsrModel::V4Rnnt
                ) =>
            {
                (build(false)?, format!("CPU (Auto, {})", self.model.label()))
            }
            LocalDevice::Auto => match build(true) {
                Ok(session) => (session, "DirectML (CPU fallback disabled)".into()),
                Err(error) => {
                    tracing::warn!("DirectML unavailable, Auto selected CPU: {error}");
                    (
                        build(false)?,
                        format!("CPU (Auto: DirectML unavailable: {error})"),
                    )
                }
            },
        };
        tracing::info!("GigaAM execution provider: {provider}");
        *guard = Some(LoadedModel {
            lm: None,
            speech: crate::vad::VoiceActivityDetector::auto(),
            model: self.model,
            session,
            preprocessor,
            decoder,
            vocab,
            requested_device: device,
            provider,
        });
        tracing::info!("GigaAM ONNX model loaded successfully");
        Ok(())
    }

    /// Transcribes 16 kHz mono float audio samples
    pub fn transcribe_samples(&self, samples: &[f32]) -> Result<String> {
        self.transcribe_samples_on(samples, LocalDevice::Auto)
    }

    pub fn transcribe_samples_on(&self, samples: &[f32], device: LocalDevice) -> Result<String> {
        self.transcribe_samples_with_language(samples, device, "auto")
    }

    pub fn transcribe_samples_with_language(
        &self,
        samples: &[f32],
        device: crate::LocalDevice,
        language: &str,
    ) -> Result<String> {
        self.transcribe_final(samples, device, language, None)
    }
    pub fn transcribe_final(
        &self,
        samples: &[f32],
        device: LocalDevice,
        language: &str,
        terms: Option<&str>,
    ) -> Result<String> {
        self.transcribe_options(
            samples,
            device,
            language,
            crate::FinalOptions {
                terms,
                ..Default::default()
            },
        )
    }
    pub fn transcribe_options(
        &self,
        samples: &[f32],
        device: LocalDevice,
        language: &str,
        options: crate::FinalOptions<'_>,
    ) -> Result<String> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        self.load_if_needed(&mut guard, device)?;
        let loaded = guard.as_mut().ok_or_else(|| anyhow!("Model not loaded"))?;

        let ctc = matches!(self.model, LocalAsrModel::GigaAmV4 | LocalAsrModel::V4Fp32);
        let lm_path = options.kenlm.filter(|_| ctc);
        if let Some(path) = lm_path {
            crate::speech_quality::LanguageModel::prepare(&mut loaded.lm, path)?;
        }
        let terms = options.terms.or(lm_path.map(|_| ""));
        recognize_windows(samples, |chunk| {
            let clean = options
                .denoise
                .then(|| crate::speech_quality::denoise(chunk));
            let chunk = clean.as_deref().unwrap_or(chunk);
            // The same speech gate protects live drafts and final dictation.
            let chunk = loaded.speech.speech_slice(chunk);
            if chunk.is_empty() {
                return Ok(String::new());
            }
            loaded.recognize_chunk(
                chunk,
                local_asr_language_index(language),
                terms,
                lm_path.is_some(),
            )
        })
    }
}

impl LoadedModel {
    /// Recognizes a single audio chunk (up to 25 seconds)
    fn recognize_chunk(
        &mut self,
        samples: &[f32],
        language: usize,
        terms: Option<&str>,
        use_lm: bool,
    ) -> Result<String> {
        if let Some(preprocessor) = &mut self.preprocessor {
            let signal =
                Tensor::from_array(([1, samples.len()], samples.to_vec().into_boxed_slice()))?;
            let sample_lengths =
                Tensor::from_array(([1], Box::new([samples.len() as i64]) as Box<[i64]>))?;
            let features = preprocessor.run(ort::inputs![signal, sample_lengths])?;
            let outputs = self.session.run(ort::inputs![
                &features["features"],
                &features["feature_lengths"],
            ])?;
            if let Some(decoder) = &mut self.decoder {
                return decode_rnnt(decoder, &outputs, &self.vocab);
            }
            return decode_ctc(
                &outputs,
                &self.vocab,
                self.model,
                terms,
                if use_lm { self.lm.as_ref() } else { None },
            );
        }
        let mut padded;
        let samples = if self.decoder.is_some() && samples.len() < SAMPLE_RATE {
            padded = Vec::with_capacity(SAMPLE_RATE);
            padded.extend_from_slice(samples);
            padded.resize(SAMPLE_RATE, 0.0);
            &padded
        } else {
            samples
        };
        let (mel, frames) = MelFrontend::compute(samples);
        if frames == 0 {
            return Ok(String::new());
        }

        // Features tensor shape: [1, N_MELS, frames]
        let features = Tensor::from_array(([1usize, N_MELS, frames], mel.into_boxed_slice()))
            .map_err(|e| anyhow!("Failed to create features tensor: {e}"))?;

        // Lengths tensor shape: [1]
        let lengths = Tensor::from_array(([1usize], vec![frames as i64].into_boxed_slice()))
            .map_err(|e| anyhow!("Failed to create lengths tensor: {e}"))?;

        if let Some(decoder) = &mut self.decoder {
            let mut language_vector = [0.0_f32; 32];
            language_vector[language] = 1.0;
            let language_vector =
                Tensor::from_array(([1, 32], Box::new(language_vector) as Box<[f32]>))?;
            let outputs = self
                .session
                .run(ort::inputs![features, lengths, language_vector])?;
            return decode_rnnt(decoder, &outputs, &self.vocab);
        }

        let outputs = self.session.run(ort::inputs![features, lengths])?;
        decode_ctc(&outputs, &self.vocab, self.model, None, None)
    }
}

fn decode_rnnt(
    decoder: &mut Session,
    outputs: &SessionOutputs<'_>,
    vocab: &HashMap<usize, String>,
) -> Result<String> {
    let decoded = decoder.run(ort::inputs![
        "projected" => &outputs["head_outputs"],
        "lengths" => &outputs["encoded_len"],
    ])?;
    let (shape, tokens) = decoded["tokens"].try_extract_tensor::<i64>()?;
    anyhow::ensure!(
        shape.len() == 3 && shape[1] == 2 && shape[2] == 1,
        "Неожиданный выход декодера RNN-T: {shape:?}"
    );
    // The first of two heads produces punctuated, cased text.
    let text: String = tokens
        .iter()
        .step_by(2)
        .filter_map(|&id| {
            usize::try_from(id)
                .ok()
                .and_then(|id| vocab.get(&id))
                .filter(|token| token.as_str() != "<blk>")
                .map(String::as_str)
        })
        .collect();
    Ok(text.replace('▁', " ").trim().to_string())
}

fn decode_ctc(
    outputs: &SessionOutputs<'_>,
    vocab: &HashMap<usize, String>,
    model: LocalAsrModel,
    terms: Option<&str>,
    lm: Option<&crate::speech_quality::LanguageModel>,
) -> Result<String> {
    let v4 = matches!(model, LocalAsrModel::GigaAmV4 | LocalAsrModel::V4Fp32);
    let tensor = if v4 {
        &outputs["log_probs"]
    } else {
        &outputs[0]
    };
    let (shape, logits) = tensor.try_extract_tensor::<f32>()?;
    anyhow::ensure!(
        shape.len() == 3 && shape[0] == 1,
        "Неожиданный выход CTC: {shape:?}"
    );
    let frames = shape[1] as usize;
    let classes = shape[2] as usize;
    let (frames, blank) = if v4 {
        let (_, lengths) = outputs["encoded_lengths"].try_extract_tensor::<i64>()?;
        (frames.min(usize::try_from(lengths[0])?), 145)
    } else {
        (frames, BLANK_ID)
    };
    anyhow::ensure!(blank < classes, "Invalid CTC blank");
    if let Some(terms) = terms {
        return crate::beam::decode_with_lm(
            &logits[..frames * classes],
            classes,
            vocab,
            blank,
            terms,
            lm,
        );
    }
    Ok(ctc_greedy_decode_with_blank(
        logits, frames, classes, vocab, blank,
    ))
}

// Last low-energy gap of at least 320 ms, with a preceding speech-like
// signal. Continuous audio still uses the original overlapping windows.
fn pause_cut(tail: &[f32]) -> Option<usize> {
    const FRAME: usize = SAMPLE_RATE / 50;
    let energy: Vec<_> = tail
        .chunks_exact(FRAME)
        .map(|s| s.iter().map(|x| x * x).sum::<f32>() / FRAME as f32)
        .collect();
    let peak = energy.iter().copied().fold(0., f32::max);
    if peak < 1e-5 {
        return None;
    }
    let threshold = (peak * 0.001).min(4e-6);
    let mut run = 0;
    let mut last = None;
    let mut voiced = false;
    for (i, &e) in energy.iter().enumerate() {
        if e > threshold {
            voiced |= e > threshold * 10.;
            run = 0;
        } else if voiced {
            run += 1;
            if run >= 16 {
                last = Some((i + 1 - run / 2) * FRAME)
            }
        }
    }
    last
}

/// Recognition only: never apply text rules or an LLM here. The caller owns
/// processing policy and needs an unmodified transcript for raw history/retry.
fn recognize_windows(
    samples: &[f32],
    mut recognize: impl FnMut(&[f32]) -> Result<String>,
) -> Result<String> {
    let window = CHUNK_SECONDS * SAMPLE_RATE;
    let step = (CHUNK_SECONDS - OVERLAP_SECONDS) * SAMPLE_RATE;
    if samples.len() <= window {
        return if MelFrontend::frame_count(samples.len()) == 0 {
            Ok(String::new())
        } else {
            recognize(samples)
        };
    }
    let mut text = String::new();
    let mut offset = 0;
    let mut overlap = false;
    while offset < samples.len() {
        let limit = (offset + window).min(samples.len());
        let cut = if limit < samples.len() {
            pause_cut(&samples[limit - 5 * SAMPLE_RATE..limit])
                .map(|pos| limit - 5 * SAMPLE_RATE + pos)
        } else {
            None
        };
        let end = cut.unwrap_or(limit);
        if MelFrontend::frame_count(end - offset) > 0 {
            let piece = recognize(&samples[offset..end])?;
            if overlap {
                text = stitch_overlap(&text, &piece);
            } else if !piece.is_empty() {
                if !text.is_empty() {
                    text.push(' ')
                }
                text.push_str(&piece);
            }
        }
        if end == samples.len() {
            break;
        }
        overlap = cut.is_none();
        offset = cut.unwrap_or(offset + step);
    }
    Ok(text)
}

/// Overall download progress as 0..=1.
fn download_progress(done_bytes: u64, total_bytes: u64) -> f32 {
    if total_bytes == 0 {
        return 1.0;
    }
    (done_bytes as f64 / total_bytes as f64).clamp(0.0, 1.0) as f32
}

/// Overall download progress as a whole percentage (0..=100).
fn download_percent(done_bytes: u64, total_bytes: u64) -> u64 {
    if total_bytes == 0 {
        return 100;
    }
    done_bytes.saturating_mul(100) / total_bytes
}

/// Bytes rendered as decimal megabytes with one fractional digit.
fn megabytes(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / 1_000_000.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pause_preserves_repeated_boundary_words() {
        let mut audio = vec![0.1; 26 * SAMPLE_RATE];
        audio[22 * SAMPLE_RATE..23 * SAMPLE_RATE].fill(0.);
        let mut lengths = Vec::new();
        let result = recognize_windows(&audio, |clip| {
            lengths.push(clip.len());
            Ok("да".into())
        })
        .unwrap();
        assert_eq!(result, "да да");
        assert_eq!(lengths, vec![360000, 56000]);
        assert_eq!(pause_cut(&vec![0.1; 5 * SAMPLE_RATE]), None);
    }
    #[test]
    fn recognition_preserves_fillers_quotes_and_raw_spelling() {
        let raw = "ну как бы \"тест\" эээ опен аи";
        let text = recognize_windows(&vec![0.0; SAMPLE_RATE], |_| Ok(raw.into())).unwrap();
        assert_eq!(text, raw);
        assert_ne!(crate::text_rules::TextRules::apply(raw), raw);
    }

    #[test]
    fn recognition_stitches_chunks_without_running_text_rules() {
        let mut pieces = ["ну как бы первая часть", "первая часть и эээ вторая"].into_iter();
        let text = recognize_windows(&vec![0.0; 26 * SAMPLE_RATE], |_| {
            Ok(pieces.next().unwrap().into())
        })
        .unwrap();
        assert_eq!(text, "ну как бы первая часть и эээ вторая");
        assert!(pieces.next().is_none());
    }

    #[test]
    fn short_audio_does_not_call_inference() {
        assert_eq!(
            recognize_windows(&[0.0; 100], |_| panic!("too short")).unwrap(),
            ""
        );
    }

    #[test]
    fn test_model_discovery() {
        let (model, vocab) = LocalEngine::discover_model_files().unwrap();
        println!("Discovered model: {:?}", model);
        println!("Discovered vocab: {:?}", vocab);
        let engine = LocalEngine::new().unwrap();
        assert_eq!(
            engine.paths().0.file_name().unwrap(),
            "v3_e2e_ctc.int8.onnx"
        );
    }

    #[test]
    #[ignore = "Requires installed GigaAM v4, Silero and synthetic 16 kHz PCM fixtures"]
    fn check_pauses_with_local_model() -> Result<()> {
        use crate::vad::{VadEvent, VoiceActivityDetector};
        let root = PathBuf::from(std::env::var("MOLVI_PAUSE_FIXTURES")?);
        let engine = LocalEngine::new()?.for_model(LocalAsrModel::GigaAmV4);
        let mut vad = VoiceActivityDetector::auto();
        assert!(vad.is_neural());
        let mut seed = 1234567u32;
        let noise: Vec<f32> = (0..12 * SAMPLE_RATE)
            .map(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                (seed as i32 as f32 / i32::MAX as f32) * 0.002
            })
            .collect();
        let mut run =
            |name: &str, samples: &[f32]| -> Result<String> {
                vad.reset();
                let mut active = Vec::new();
                for (i, frame) in samples.chunks(512).enumerate() {
                    if vad.process_samples(frame).iter().any(
                        |e| matches!(e, VadEvent::Speaking{probability,..} if *probability>=0.5),
                    ) {
                        active.push(i);
                    }
                }
                let text = engine.transcribe_samples_on(samples, LocalDevice::Auto)?;
                println!(
                    "{name} frames={} range={:?}..{:?} text={text:?}",
                    active.len(),
                    active.first(),
                    active.last()
                );
                Ok(text)
            };
        let mut failures = Vec::new();
        for ms in [370, 490, 610, 1000, 2200, 4000, 8000, 12000] {
            let name = format!("noise-{ms}");
            if !run(&name, &noise[..ms * 16])?.is_empty() {
                failures.push(name);
            }
        }
        let hum: Vec<_> = noise
            .iter()
            .enumerate()
            .take(4 * SAMPLE_RATE)
            .map(|(i, x)| x * 0.1 + 0.006 * (i as f32 * std::f32::consts::TAU * 50. / 16000.).sin())
            .collect();
        let mut pop = noise[..SAMPLE_RATE].to_vec();
        pop[2600] = 0.5;
        for (name, samples) in [("hum", hum), ("pop", pop), ("mute", vec![0.; SAMPLE_RATE])] {
            if !run(name, &samples)?.is_empty() {
                failures.push(name.into());
            }
        }
        for word in ["yes", "no", "a", "u", "phrase"] {
            let bytes = std::fs::read(root.join(format!("{word}.pcm")))?;
            let audio: Vec<_> = bytes
                .chunks_exact(2)
                .map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.)
                .collect();
            for gain in [1.0, 0.03] {
                let samples: Vec<_> = audio.iter().map(|x| x * gain).collect();
                let text = run(&format!("{word}-{gain}"), &samples)?;
                if text.is_empty() {
                    failures.push(format!("{word}-{gain}"));
                }
            }
            if word == "phrase" {
                for ms in [370, 490, 610, 1000, 1800] {
                    run(&format!("draft-{ms}"), &audio[..ms * 16])?;
                }
                let padded = [&noise[..32000], &audio[..], &noise[..64000]].concat();
                let padded_text = run("padded", &padded)?;
                assert_eq!(padded_text, run("clean", &audio)?);
            }
        }
        assert!(failures.is_empty(), "{failures:?}");
        Ok(())
    }

    #[test]
    fn test_inference_on_silence() {
        let engine = LocalEngine::new().unwrap();
        if engine.is_installed() {
            let silence = vec![0.0f32; 16000]; // 1 second of silence
            let res = engine.transcribe_samples(&silence).unwrap();
            println!("Transcribed silence result: {:?}", res);
            assert_eq!(res, "");
        }
    }
}
