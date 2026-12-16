//! Cloud-only stub of [`crate::local_engine`].
//!
//! Compiled when the `local-ai` cargo feature is disabled: the application keeps
//! the same public API so the desktop UI still builds and works in cloud mode,
//! but no ONNX Runtime / GigaAM code is linked into the binary. Model discovery
//! and the install-status checks stay functional (they only stat files), while
//! anything that would actually run the local model returns a clear error.

use anyhow::{anyhow, Result};
use std::path::PathBuf;

use crate::model_manager::{ModelManager, VerifyReport};
use crate::LocalAsrModel;

pub const CHUNK_SECONDS: usize = 25;
pub const OVERLAP_SECONDS: usize = 2;
pub const FIRST_DRAFT_MS: u64 = 370;
pub const EMPTY_DRAFT_RETRY_MS: u64 = 120;

const DISABLED: &str = "Локальный движок распознавания не включён в эту сборку. \
                       Установите полную версию приложения или используйте облачный движок.";

#[derive(Clone)]
pub struct LocalEngine {
    v3_paths: (PathBuf, PathBuf),
    model: LocalAsrModel,
    model_path: PathBuf,
    vocab_path: PathBuf,
    models: ModelManager,
}

impl LocalEngine {
    #[doc(hidden)]
    pub fn for_hybrid_benchmark(&self) -> Self {
        self.clone()
    }
    /// Explicit user action; removes only files listed in the GigaAM manifest.
    pub fn remove_installation(&self) -> Result<()> {
        self.unload();
        self.models.remove_installed(&self.model.manifest())
    }
    pub fn unload(&self) {}
    pub fn execution_provider(&self) -> Option<String> {
        None
    }
    pub fn ensure_loaded_on(&self, _: crate::LocalDevice) -> Result<()> {
        Err(anyhow!(DISABLED))
    }
    pub fn transcribe_samples_on(&self, _: &[f32], _: crate::LocalDevice) -> Result<String> {
        Err(anyhow!(DISABLED))
    }
    pub fn transcribe_samples_with_language(
        &self,
        samples: &[f32],
        device: crate::LocalDevice,
        language: &str,
    ) -> Result<String> {
        self.transcribe_final(samples, device, language, None)
    }
    pub fn transcribe_options(
        &self,
        _: &[f32],
        _: crate::LocalDevice,
        _: &str,
        _: crate::FinalOptions<'_>,
    ) -> Result<String> {
        Err(anyhow!(DISABLED))
    }
    pub fn transcribe_final(
        &self,
        _: &[f32],
        _: crate::LocalDevice,
        _: &str,
        _: Option<&str>,
    ) -> Result<String> {
        Err(anyhow!(DISABLED))
    }

    /// Discovers existing GigaAM models or prepares for download.
    pub fn new() -> Result<Self> {
        let (model_path, vocab_path) = Self::discover_model_files()?;
        let models_dir = model_path
            .parent()
            .map(|parent| parent.to_path_buf())
            .unwrap_or_else(|| PathBuf::from("models"));
        Ok(Self {
            v3_paths: (model_path.clone(), vocab_path.clone()),
            model: LocalAsrModel::GigaAmV3,
            model_path,
            vocab_path,
            models: ModelManager::new(models_dir),
        })
    }

    pub fn for_model(&self, model: LocalAsrModel) -> Self {
        let (model_path, vocab_path) = model.paths(&self.v3_paths);
        let models = ModelManager::new(model_path.parent().expect("model directory").into());
        Self {
            v3_paths: self.v3_paths.clone(),
            model,
            model_path,
            vocab_path,
            models,
        }
    }

    /// Discovers GigaAM model paths in standard locations.
    pub fn discover_model_files() -> Result<(PathBuf, PathBuf)> {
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
        ];

        for dir in search_dirs.into_iter().flatten() {
            let onnx = dir.join("v3_e2e_ctc.int8.onnx");
            let vocab = dir.join("v3_e2e_ctc_vocab.txt");
            if onnx.exists() && vocab.exists() {
                return Ok((onnx, vocab));
            }
        }

        let default_dir = std::env::var("APPDATA")
            .map(|p| PathBuf::from(p).join("Molviflow").join("models"))
            .unwrap_or_else(|_| PathBuf::from("models"));
        Ok((
            default_dir.join("v3_e2e_ctc.int8.onnx"),
            default_dir.join("v3_e2e_ctc_vocab.txt"),
        ))
    }

    /// True when every required file exists with the published size.
    pub fn is_installed(&self) -> bool {
        self.models.is_installed_fast(&self.model.manifest())
    }

    /// Gets model and vocab paths.
    pub fn paths(&self) -> (&PathBuf, &PathBuf) {
        (&self.model_path, &self.vocab_path)
    }

    /// Downloading the model is pointless without the local engine.
    pub async fn ensure_installed<F>(&self, mut _progress_cb: F) -> Result<()>
    where
        F: FnMut(f32, &str),
    {
        Err(anyhow!(DISABLED))
    }

    /// Hashing still works; it only reads files.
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

    /// The local ONNX session is not compiled into this build.
    pub fn ensure_loaded(&self) -> Result<()> {
        Err(anyhow!(DISABLED))
    }

    /// Local transcription is not compiled into this build.
    pub fn transcribe_samples(&self, _samples: &[f32]) -> Result<String> {
        Err(anyhow!(DISABLED))
    }
}
