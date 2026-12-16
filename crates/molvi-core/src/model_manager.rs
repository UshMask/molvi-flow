//! Model lifecycle management: manifests, streaming downloads to `.part` files,
//! SHA-256 verification, atomic installation and a verification marker.
//!
//! The module is deliberately synchronous and network-free: the caller (for example
//! `LocalEngine::ensure_installed`) owns the HTTP client and feeds response chunks
//! into [`DownloadSink::write`]. That keeps the tricky parts - incremental hashing,
//! partial files, cleanup after a cancelled download, the `verified.json` cache -
//! testable without a network and without the real 224 MB model.
//!
//! Layout under the models directory:
//!
//! `text
//! <models_dir>/<name>.part     - an in-flight download; never treated as installed
//! <models_dir>/<name>          - a complete, size- and SHA-256-verified file
//! <models_dir>/verified.json   - sizes/mtimes of the files that passed verification
//! `
//!
//! A file only reaches its final name through [`DownloadSink::finish`], which checks
//! the size and hashes the bytes received on the way in. An interrupted, failed or
//! cancelled download therefore never looks like an installed model: its `.part` file
//! is removed by [`DownloadSink::abort`] or, if the sink is simply dropped (a
//! cancelled async task), by `Drop`.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// GigaAM v3 manifest
// ---------------------------------------------------------------------------

/// File name of the ONNX model consumed by [`crate::local_engine::LocalEngine`].
pub const GIGAAM_MODEL_FILE: &str = "v3_e2e_ctc.int8.onnx";
/// File name of the GigaAM vocabulary consumed by [`crate::local_engine::LocalEngine`].
pub const GIGAAM_VOCAB_FILE: &str = "v3_e2e_ctc_vocab.txt";
/// Identifier recorded in the `verified.json` marker.
pub const GIGAAM_MANIFEST_ID: &str = "gigaam-v3-e2e-ctc-int8";
/// Manifest version; bump when the pinned files change.
pub const GIGAAM_MANIFEST_VERSION: &str = "1";

/// Dedicated model release tag in Inhum/voica-win (never "latest"), as in the old
/// Voica `ModelManager.ReleaseTag`.
pub const GIGAAM_RELEASE_BASE_URL: &str =
    "https://github.com/Inhum/voica-win/releases/download/model-gigaam-v3-e2e-ctc-int8-1";

/// One downloadable model file: where it comes from and what it must look like.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelFile {
    /// File name inside the models directory (and the last URL path segment).
    pub name: String,
    /// Absolute HTTPS URL the file is downloaded from.
    pub url: String,
    /// Lowercase hex SHA-256 of the complete file.
    pub sha256: String,
    /// Exact size in bytes.
    pub size: u64,
}

/// A set of files that together make up one model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelManifest {
    /// Stable model identifier, recorded in the verification marker.
    pub id: String,
    /// Manifest revision, recorded in the verification marker.
    pub version: String,
    /// Files in download order (small files first).
    pub files: Vec<ModelFile>,
}

impl ModelManifest {
    /// Total size of the model in bytes (for progress reporting).
    pub fn total_size(&self) -> u64 {
        self.files.iter().map(|file| file.size).sum()
    }
}

/// The GigaAM v3 e2e CTC int8 model: the exact release, SHA-256 and byte sizes the
/// old C# app pinned in `Voica/Core/ModelManager.cs:30-35`.
///
/// Only the two files the Rust engine consumes are listed. The old app also pinned
/// `v3_e2e_ctc.yaml` (SHA-256 e67eca3a..., 899 bytes) from the same release, but the
/// vocabulary + ONNX pair is what `LocalEngine` actually loads, so downloading the
/// YAML would only add a third file to verify for no gain.
pub fn gigaam_v3_manifest() -> ModelManifest {
    ModelManifest {
        id: GIGAAM_MANIFEST_ID.to_string(),
        version: GIGAAM_MANIFEST_VERSION.to_string(),
        // Small file first: a failed or cancelled install leaves only a few KB of
        // work lost, and a fast first progress step shows the download is alive.
        files: vec![
            ModelFile {
                name: GIGAAM_VOCAB_FILE.to_string(),
                url: format!("{GIGAAM_RELEASE_BASE_URL}/{GIGAAM_VOCAB_FILE}"),
                sha256: "142de7570b3de5b3035ce111a89c228e80e6085273731d944093ddf24fa539cd"
                    .to_string(),
                size: 2_007,
            },
            ModelFile {
                name: GIGAAM_MODEL_FILE.to_string(),
                url: format!("{GIGAAM_RELEASE_BASE_URL}/{GIGAAM_MODEL_FILE}"),
                // 224_893_347 bytes = 214.5 MiB.
                sha256: "2e3fcb7a7b66030336fd10c2fcfb033bd1dc7e1bf238fe5cfd83b1d0cfc9d28e"
                    .to_string(),
                size: 224_893_347,
            },
        ],
    }
}

const V4_VOCAB: &str = "tokens.txt";
const V4_MODEL: &str = "model.int8.onnx";
pub(crate) const V4_PREPROCESSOR: &str = "preprocessor.onnx";
const MULTILINGUAL_VOCAB: &str = "multilingual_v2_rnnt_e2e_vocab.txt";
const MULTILINGUAL_MODEL: &str = "multilingual_v2_rnnt_encoder.int8.onnx";
pub(crate) const MULTILINGUAL_DECODER: &str = "multilingual_v2_rnnt_advance.onnx";

impl crate::settings::LocalAsrModel {
    pub(crate) fn paths(self, v3_paths: &(PathBuf, PathBuf)) -> (PathBuf, PathBuf) {
        let (model, vocab) = match self {
            Self::GigaAmV3 => return v3_paths.clone(),
            Self::GigaAmV4 => (V4_MODEL, V4_VOCAB),
            Self::V4Fp32 => ("model.onnx", V4_VOCAB),
            Self::V4Rnnt => ("v4_rnnt_encoder.int8.onnx", "v4_rnnt_e2e_tokenizer.model"),
            Self::MultilingualV2 => (MULTILINGUAL_MODEL, MULTILINGUAL_VOCAB),
        };
        let directory = std::env::var_os("APPDATA")
            .map(|path| PathBuf::from(path).join("Molviflow").join("models"))
            .unwrap_or_else(|| PathBuf::from("models"))
            .join(self.id());
        (directory.join(model), directory.join(vocab))
    }

    pub fn manifest(self) -> ModelManifest {
        // Reproducible community ONNX exports of ai-sage's MIT checkpoints.
        // The repository revision, byte lengths and SHA-256 are fixed together.
        let (base, files): (&str, &[(&str, u64, &str)]) = match self {
            Self::GigaAmV3 => return gigaam_v3_manifest(),
            Self::V4Rnnt => (
"https://huggingface.co/ai-babai/gigaam-v4-onnx/resolve/b383b237364db47ff2e0682cde51be5396c97b7b/rnnt",
&[
("v4_rnnt_e2e_tokenizer.model",14686,"f547bcb38e071694ef1ddb25d9d40c86b4ab88cd0b16ab9fd52f27dd52c48e39"),
(V4_PREPROCESSOR,456066,"16766f24ee0b35f680854a1798e65dfc011fe818094b3e29c9fc3a86871d3a7b"),
("v4_rnnt_advance.onnx",12753376,"d992302d83f03367202d4200cbdf2f74e65cb36d1e553f5ce330e73f26949b45"),
("v4_rnnt_encoder.int8.onnx",242532777,"4cc7dd3e2a5f1503239df920976d419287f67df87f1849fff0c34ce4b3d58e20")]),
Self::V4Fp32 => (
"https://huggingface.co/ai-babai/gigaam-v4-onnx/resolve/b383b237364db47ff2e0682cde51be5396c97b7b/ctc-e2e",
&[(V4_VOCAB,843,"c6a37fab667d53c37e66835c90083808daa116c3993c5e93ce518b5a3896de6e"),
(V4_PREPROCESSOR,456066,"16766f24ee0b35f680854a1798e65dfc011fe818094b3e29c9fc3a86871d3a7b"),
("model.onnx",951667986,"54813114c35d0ad889629b972b2dfd1837b41ddaf845fb69b5e75eba9f0d90e8")]),
Self::GigaAmV4 => (
                "https://huggingface.co/ai-babai/gigaam-v4-onnx/resolve/b383b237364db47ff2e0682cde51be5396c97b7b/ctc-e2e",
                &[
                    (V4_VOCAB, 843, "c6a37fab667d53c37e66835c90083808daa116c3993c5e93ce518b5a3896de6e"),
                    (V4_PREPROCESSOR, 456_066, "16766f24ee0b35f680854a1798e65dfc011fe818094b3e29c9fc3a86871d3a7b"),
                    (V4_MODEL, 242_080_937, "0f61ec8ca69517cb68e24531c5000053b80ab84cf7071cc294571edfae493462"),
                ],
            ),
            Self::MultilingualV2 => (
                "https://huggingface.co/TypeWhisper/gigaam-multilingual-v2-onnx/resolve/6d6976b2e2cd53290f822501b3d68ebcdf5c9bb6",
                &[
                    (MULTILINGUAL_VOCAB, 40_401, "0d6873073f5ba056dcd2ecd57654f27ff84c2474c7b399b6d39a9dfecdf533f1"),
                    (MULTILINGUAL_DECODER, 23_010_854, "32eac2abd4c5fbcc3cded3a4f62280ff719b11f2e4353bef69fe4a7151e90d30"),
                    (MULTILINGUAL_MODEL, 780_700_803, "0929f08fb05cf7c18ea11a30318770377fe1de3879d07722c16c662b85a15082"),
                ],
            ),
        };
        ModelManifest {
            id: self.id().into(),
            version: "1".into(),
            files: files
                .iter()
                .map(|&(name, size, sha256)| ModelFile {
                    name: name.into(),
                    url: if self == Self::V4Rnnt && name == V4_PREPROCESSOR {
                        format!("{}/{name}", base.replace("/rnnt", "/ctc-e2e"))
                    } else {
                        format!("{base}/{name}")
                    },
                    sha256: sha256.into(),
                    size,
                })
                .collect(),
        }
    }
}

// ---------------------------------------------------------------------------
// SHA-256 (FIPS 180-4), pure Rust
// ---------------------------------------------------------------------------

/// Streaming SHA-256, so a 224 MB download can be hashed as it arrives instead of
/// being held in memory. Implemented here so the model manager needs no new crate.
#[derive(Debug, Clone)]
pub struct Sha256 {
    state: [u32; 8],
    block: [u8; 64],
    block_len: usize,
    total_len: u64,
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    /// A fresh hasher.
    pub fn new() -> Self {
        Self {
            state: INITIAL_STATE,
            block: [0u8; 64],
            block_len: 0,
            total_len: 0,
        }
    }

    /// Feeds bytes. May be called any number of times with any chunk sizes.
    pub fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);

        if self.block_len > 0 {
            let needed = 64 - self.block_len;
            let taken = needed.min(data.len());
            self.block[self.block_len..self.block_len + taken].copy_from_slice(&data[..taken]);
            self.block_len += taken;
            data = &data[taken..];
            if self.block_len == 64 {
                let block = self.block;
                compress_block(&mut self.state, &block);
                self.block_len = 0;
            }
        }

        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            compress_block(&mut self.state, &block);
            data = &data[64..];
        }

        if !data.is_empty() {
            self.block[..data.len()].copy_from_slice(data);
            self.block_len = data.len();
        }
    }

    /// Finishes the hash and returns the 32-byte digest.
    pub fn finalize(mut self) -> [u8; 32] {
        // Length in bits of the message proper, before any padding.
        let bit_len = self.total_len.wrapping_mul(8);

        self.update(&[0x80]);
        while self.block_len != 56 {
            self.update(&[0u8]);
        }
        self.update(&bit_len.to_be_bytes());
        debug_assert_eq!(self.block_len, 0, "padding must end on a block boundary");

        let mut digest = [0u8; 32];
        for (index, word) in self.state.iter().enumerate() {
            digest[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        digest
    }

    /// Finishes the hash and returns lowercase hex.
    pub fn finalize_hex(self) -> String {
        let digest = self.finalize();
        let mut hex = String::with_capacity(64);
        for byte in digest {
            hex.push(char::from(HEX[(byte >> 4) as usize]));
            hex.push(char::from(HEX[(byte & 0x0f) as usize]));
        }
        hex
    }
}

/// Lowercase hex SHA-256 of a byte slice.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher.finalize_hex()
}

/// Lowercase hex SHA-256 of a file, streamed in 64 KiB chunks.
fn sha256_file(path: &Path) -> Result<String> {
    let mut file = std::fs::File::open(path)
        .with_context(|| format!("failed to open {} for hashing", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .with_context(|| format!("failed to read {}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher.finalize_hex())
}

const INITIAL_STATE: [u32; 8] = [
    0x6a09_e667,
    0xbb67_ae85,
    0x3c6e_f372,
    0xa54f_f53a,
    0x510e_527f,
    0x9b05_688c,
    0x1f83_d9ab,
    0x5be0_cd19,
];

const HEX: &[u8; 16] = b"0123456789abcdef";

const ROUND_CONSTANTS: [u32; 64] = [
    0x428a_2f98,
    0x7137_4491,
    0xb5c0_fbcf,
    0xe9b5_dba5,
    0x3956_c25b,
    0x59f1_11f1,
    0x923f_82a4,
    0xab1c_5ed5,
    0xd807_aa98,
    0x1283_5b01,
    0x2431_85be,
    0x550c_7dc3,
    0x72be_5d74,
    0x80de_b1fe,
    0x9bdc_06a7,
    0xc19b_f174,
    0xe49b_69c1,
    0xefbe_4786,
    0x0fc1_9dc6,
    0x240c_a1cc,
    0x2de9_2c6f,
    0x4a74_84aa,
    0x5cb0_a9dc,
    0x76f9_88da,
    0x983e_5152,
    0xa831_c66d,
    0xb003_27c8,
    0xbf59_7fc7,
    0xc6e0_0bf3,
    0xd5a7_9147,
    0x06ca_6351,
    0x1429_2967,
    0x27b7_0a85,
    0x2e1b_2138,
    0x4d2c_6dfc,
    0x5338_0d13,
    0x650a_7354,
    0x766a_0abb,
    0x81c2_c92e,
    0x9272_2c85,
    0xa2bf_e8a1,
    0xa81a_664b,
    0xc24b_8b70,
    0xc76c_51a3,
    0xd192_e819,
    0xd699_0624,
    0xf40e_3585,
    0x106a_a070,
    0x19a4_c116,
    0x1e37_6c08,
    0x2748_774c,
    0x34b0_bcb5,
    0x391c_0cb3,
    0x4ed8_aa4a,
    0x5b9c_ca4f,
    0x682e_6ff3,
    0x748f_82ee,
    0x78a5_636f,
    0x84c8_7814,
    0x8cc7_0208,
    0x90be_fffa,
    0xa450_6ceb,
    0xbef9_a3f7,
    0xc671_78f2,
];

fn compress_block(state: &mut [u32; 8], block: &[u8; 64]) {
    let mut schedule = [0u32; 64];
    for (index, word) in schedule.iter_mut().take(16).enumerate() {
        let offset = index * 4;
        *word = u32::from_be_bytes([
            block[offset],
            block[offset + 1],
            block[offset + 2],
            block[offset + 3],
        ]);
    }
    for index in 16..64 {
        let s0 = schedule[index - 15].rotate_right(7)
            ^ schedule[index - 15].rotate_right(18)
            ^ (schedule[index - 15] >> 3);
        let s1 = schedule[index - 2].rotate_right(17)
            ^ schedule[index - 2].rotate_right(19)
            ^ (schedule[index - 2] >> 10);
        schedule[index] = schedule[index - 16]
            .wrapping_add(s0)
            .wrapping_add(schedule[index - 7])
            .wrapping_add(s1);
    }

    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;

    for index in 0..64 {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let choice = (e & f) ^ ((!e) & g);
        let temp1 = h
            .wrapping_add(s1)
            .wrapping_add(choice)
            .wrapping_add(ROUND_CONSTANTS[index])
            .wrapping_add(schedule[index]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let majority = (a & b) ^ (a & c) ^ (b & c);
        let temp2 = s0.wrapping_add(majority);

        h = g;
        g = f;
        f = e;
        e = d.wrapping_add(temp1);
        d = c;
        c = b;
        b = a;
        a = temp1.wrapping_add(temp2);
    }

    state[0] = state[0].wrapping_add(a);
    state[1] = state[1].wrapping_add(b);
    state[2] = state[2].wrapping_add(c);
    state[3] = state[3].wrapping_add(d);
    state[4] = state[4].wrapping_add(e);
    state[5] = state[5].wrapping_add(f);
    state[6] = state[6].wrapping_add(g);
    state[7] = state[7].wrapping_add(h);
}

// ---------------------------------------------------------------------------
// Verification report and marker
// ---------------------------------------------------------------------------

/// Result of checking a manifest against the files on disk.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VerifyReport {
    /// True only when every manifest file is present, the right size and the right hash.
    pub ok: bool,
    /// Files that are absent.
    pub missing: Vec<String>,
    /// Files that exist but have the wrong size or hash.
    pub corrupt: Vec<String>,
    /// Files that passed the SHA-256 check.
    pub verified: Vec<String>,
}

/// The contents of `verified.json`: which files passed verification, with the
/// size and modification time they had at that moment. Touching a file sends it
/// back through the hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedMarker {
    pub manifest_id: String,
    pub version: String,
    pub files: Vec<VerifiedMarkerFile>,
}

/// One entry of [`VerifiedMarker`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedMarkerFile {
    pub name: String,
    pub size: u64,
    pub sha256: String,
    /// Modification time in nanoseconds since the UNIX epoch. Nanoseconds (not
    /// seconds) so re-writing a file within the same second still invalidates the
    /// marker; JSON numbers hold that magnitude exactly in Rust.
    pub mtime_unix: u64,
}

// ---------------------------------------------------------------------------
// ModelManager
// ---------------------------------------------------------------------------

/// Owns one models directory and implements the install/verify/remove lifecycle.
/// Cheap to construct and clone; performs no I/O until a method is called.
#[derive(Debug, Clone)]
pub struct ModelManager {
    models_dir: PathBuf,
}

impl ModelManager {
    /// Creates a manager for `models_dir`. The directory does not have to exist yet.
    pub fn new(models_dir: PathBuf) -> Self {
        Self { models_dir }
    }

    /// The directory managed by this instance.
    pub fn models_dir(&self) -> &Path {
        &self.models_dir
    }

    /// Path of the verification marker (`verified.json`).
    pub fn marker_path(&self) -> PathBuf {
        self.models_dir.join("verified.json")
    }

    /// True when every manifest file exists with exactly the expected size.
    ///
    /// This is the check that is safe to run at application startup: it stats a
    /// handful of files and never reads the 224 MB model. It deliberately does not
    /// hash anything, so a file with correct size but wrong contents still looks
    /// installed until [`Self::verify`] runs.
    pub fn is_installed_fast(&self, manifest: &ModelManifest) -> bool {
        if manifest.files.is_empty() {
            return false;
        }
        manifest.files.iter().all(|file| {
            std::fs::metadata(self.models_dir.join(&file.name))
                .map(|metadata| metadata.is_file() && metadata.len() == file.size)
                .unwrap_or(false)
        })
    }

    /// Hashes every manifest file against its published SHA-256 and updates the
    /// marker on success.
    ///
    /// Missing files are reported as missing, files whose size does not match are
    /// reported as corrupt without being hashed, and only a fully passing manifest
    /// gets a marker. A stale marker of this manifest is removed when verification
    /// fails, so the cache can never outlive the facts it describes.
    pub fn verify(&self, manifest: &ModelManifest) -> Result<VerifyReport> {
        let mut report = VerifyReport::default();

        for file in &manifest.files {
            let path = self.models_dir.join(&file.name);
            let metadata = match std::fs::metadata(&path) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    report.missing.push(file.name.clone());
                    continue;
                }
                Err(error) => {
                    return Err(anyhow!(
                        "failed to inspect model file {}: {error}",
                        path.display()
                    ));
                }
            };

            if !metadata.is_file() || metadata.len() != file.size {
                report.corrupt.push(file.name.clone());
                continue;
            }

            let actual = sha256_file(&path)?;
            if actual.eq_ignore_ascii_case(&file.sha256) {
                report.verified.push(file.name.clone());
            } else {
                tracing::warn!(
                    file = %file.name,
                    actual = %actual,
                    expected = %file.sha256,
                    "model file failed its SHA-256 check"
                );
                report.corrupt.push(file.name.clone());
            }
        }

        report.ok = report.missing.is_empty() && report.corrupt.is_empty();
        if report.ok {
            // The marker is a cache, not the source of truth: verification has already
            // succeeded, so a read-only/ACL-restricted models directory must not turn a
            // valid model into a failure. Without the marker the next verify re-hashes.
            if let Err(error) = self.write_marker(manifest) {
                tracing::warn!(
                    "model verification succeeded, but verified.json could not be written \
                     (will re-hash next time): {error:#}"
                );
            }
        } else {
            self.clear_marker_if_ours(manifest);
        }
        Ok(report)
    }

    /// True when the marker on disk describes exactly the current files, so a
    /// re-hash can be skipped. Corrupt, absent or foreign markers simply return
    /// false (and cause a re-hash), never an error.
    pub fn marker_covers(&self, manifest: &ModelManifest) -> bool {
        let Some(marker) = self.read_marker() else {
            return false;
        };
        if marker.manifest_id != manifest.id || marker.version != manifest.version {
            return false;
        }
        if marker.files.len() != manifest.files.len() {
            return false;
        }

        manifest.files.iter().all(|file| {
            let Some(entry) = marker.files.iter().find(|entry| entry.name == file.name) else {
                return false;
            };
            if entry.size != file.size || !entry.sha256.eq_ignore_ascii_case(&file.sha256) {
                return false;
            }
            let path = self.models_dir.join(&file.name);
            let Ok(metadata) = std::fs::metadata(&path) else {
                return false;
            };
            if !metadata.is_file() || metadata.len() != file.size {
                return false;
            }
            match file_mtime_nanos(&path) {
                Some(mtime) => mtime == entry.mtime_unix,
                None => false,
            }
        })
    }

    /// Writes the marker for files that the caller has already verified (for
    /// example because [`DownloadSink::finish`] hashed them while streaming). Never
    /// hashes anything by itself; only call it after the bytes were checked.
    pub fn mark_verified(&self, manifest: &ModelManifest) -> Result<()> {
        self.write_marker(manifest)
    }

    /// Import only pinned filenames. Check the entire set before replacing any
    /// installed file. A cancellation or a bad source drops all staged files.
    pub fn import_directory(
        &self,
        manifest: &ModelManifest,
        source: &Path,
        mut progress: impl FnMut(f32) -> bool,
    ) -> Result<()> {
        let total = manifest.total_size();
        anyhow::ensure!(total > 0, "Пустой список файлов модели");
        let mut staged = Vec::new();
        let mut copied = 0;
        let mut buffer = vec![0u8; 256 * 1024];
        for file in &manifest.files {
            validate_file_name(&file.name)?;
            let input = source.join(&file.name);
            let meta = std::fs::symlink_metadata(&input)
                .with_context(|| format!("В папке нет доступного файла {}", file.name))?;
            anyhow::ensure!(
                meta.is_file() && meta.len() == file.size,
                "Проверьте версию и размер файла {}",
                file.name
            );
            let mut reader = std::fs::File::open(&input)
                .with_context(|| format!("Не удалось открыть {}", file.name))?;
            let mut sink = self.begin_download(file)?;
            loop {
                let n = reader.read(&mut buffer)?;
                if n == 0 {
                    break;
                }
                sink.write(&buffer[..n])?;
                copied += n as u64;
                anyhow::ensure!(progress(copied as f32 / total as f32), "Импорт отменён");
            }
            anyhow::ensure!(
                sink.bytes_written() == file.size
                    && sink
                        .hasher
                        .clone()
                        .finalize_hex()
                        .eq_ignore_ascii_case(&file.sha256),
                "Файл {} не прошёл проверку SHA-256. Проверьте версию модели.",
                file.name
            );
            staged.push((sink, file));
        }
        for (sink, file) in staged {
            sink.finish(file)?;
        }
        if let Err(error) = self.mark_verified(manifest) {
            tracing::warn!("Imported model verified, marker unavailable: {error}");
        }
        Ok(())
    }

    /// Opens `<models_dir>/<name>.part` for writing.
    ///
    /// The final file name is never touched here: the data only becomes a model
    /// file in [`DownloadSink::finish`], after the size and SHA-256 checks.
    pub fn begin_download(&self, file: &ModelFile) -> Result<DownloadSink> {
        validate_file_name(&file.name)?;
        std::fs::create_dir_all(&self.models_dir).with_context(|| {
            format!(
                "failed to create the models directory {}",
                self.models_dir.display()
            )
        })?;

        let part_path = self.models_dir.join(format!("{}.part", file.name));
        let final_path = self.models_dir.join(&file.name);
        let handle = std::fs::File::create(&part_path)
            .with_context(|| format!("failed to create {}", part_path.display()))?;

        Ok(DownloadSink {
            part_path,
            final_path,
            file: Some(handle),
            hasher: Sha256::new(),
            bytes_written: 0,
            expected_size: file.size,
            expected_name: file.name.clone(),
            settled: false,
        })
    }

    /// Removes a partial download. Idempotent: a missing `.part` is not an error,
    /// and an already installed final file is never touched.
    pub fn cancel_download(&self, file: &ModelFile) {
        let part_path = self.models_dir.join(format!("{}.part", file.name));
        if let Err(error) = std::fs::remove_file(&part_path) {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(
                    path = %part_path.display(),
                    error = %error,
                    "could not remove a partial model download"
                );
            }
        }
    }

    /// Deletes the manifest's installed files, their `.part` leftovers and this
    /// manifest's verification marker. Files of other manifests and unrelated files
    /// in the same directory are left alone.
    pub fn remove_installed(&self, manifest: &ModelManifest) -> Result<()> {
        let mut first_error: Option<anyhow::Error> = None;

        for file in &manifest.files {
            let path = self.models_dir.join(&file.name);
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    let wrapped = anyhow!("failed to delete {}: {error}", path.display());
                    first_error.get_or_insert(wrapped);
                }
            }
            self.cancel_download(file);
        }

        self.clear_marker_if_ours(manifest);
        self.remove_marker_temp_file();

        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    // -- internals ----------------------------------------------------------

    fn read_marker(&self) -> Option<VerifiedMarker> {
        let bytes = std::fs::read(self.marker_path()).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    fn write_marker(&self, manifest: &ModelManifest) -> Result<()> {
        std::fs::create_dir_all(&self.models_dir).with_context(|| {
            format!(
                "failed to create the models directory {}",
                self.models_dir.display()
            )
        })?;

        let marker = VerifiedMarker {
            manifest_id: manifest.id.clone(),
            version: manifest.version.clone(),
            files: manifest
                .files
                .iter()
                .filter_map(|file| {
                    let path = self.models_dir.join(&file.name);
                    let metadata = std::fs::metadata(&path).ok()?;
                    let mtime = file_mtime_nanos(&path)?;
                    Some(VerifiedMarkerFile {
                        name: file.name.clone(),
                        size: metadata.len(),
                        sha256: file.sha256.clone(),
                        mtime_unix: mtime,
                    })
                })
                .collect(),
        };

        let json =
            serde_json::to_vec_pretty(&marker).context("failed to serialize verified.json")?;
        let marker_path = self.marker_path();
        let temp_path = self.marker_temp_path();
        std::fs::write(&temp_path, json)
            .with_context(|| format!("failed to write {}", temp_path.display()))?;
        if let Err(error) = std::fs::rename(&temp_path, &marker_path) {
            let _ = std::fs::remove_file(&temp_path);
            return Err(anyhow!(
                "failed to replace {}: {error}",
                marker_path.display()
            ));
        }
        Ok(())
    }

    fn marker_temp_path(&self) -> PathBuf {
        self.models_dir.join("verified.json.tmp")
    }

    fn remove_marker_temp_file(&self) {
        let _ = std::fs::remove_file(self.marker_temp_path());
    }

    /// Removes the marker only if it belongs to `manifest` (or cannot be parsed).
    /// A marker written for another manifest is somebody else's cache.
    fn clear_marker_if_ours(&self, manifest: &ModelManifest) {
        match self.read_marker() {
            Some(marker) if marker.manifest_id != manifest.id => {}
            _ => {
                let _ = std::fs::remove_file(self.marker_path());
            }
        }
    }
}

fn validate_file_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains(':')
    {
        bail!("invalid model file name: {name:?}");
    }
    Ok(())
}

fn file_mtime_nanos(path: &Path) -> Option<u64> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let since_epoch = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
    let nanos = since_epoch.as_nanos().min(u64::MAX as u128) as u64;
    (nanos > 0).then_some(nanos)
}

// ---------------------------------------------------------------------------
// DownloadSink
// ---------------------------------------------------------------------------

/// A streaming write into `<models_dir>/<name>.part`.
///
/// The sink hashes and counts every byte as it is written and refuses to grow past
/// the expected size. [`DownloadSink::finish`] checks the final size and hash before
/// renaming the `.part` into place; dropping the sink without finishing it (a
/// cancelled download) removes the partial file.
pub struct DownloadSink {
    part_path: PathBuf,
    final_path: PathBuf,
    file: Option<std::fs::File>,
    hasher: Sha256,
    bytes_written: u64,
    expected_size: u64,
    expected_name: String,
    settled: bool,
}

impl DownloadSink {
    /// Appends one network chunk. Fails (without writing) if the chunk would make
    /// the file larger than the expected size.
    pub fn write(&mut self, chunk: &[u8]) -> Result<()> {
        let new_total = self.bytes_written.saturating_add(chunk.len() as u64);
        if new_total > self.expected_size {
            bail!(
                "download of {} is larger than the expected {} bytes (received so far: {})",
                self.expected_name,
                self.expected_size,
                self.bytes_written
            );
        }

        let handle = self
            .file
            .as_mut()
            .ok_or_else(|| anyhow!("download sink for {} is already closed", self.expected_name))?;
        handle
            .write_all(chunk)
            .with_context(|| format!("failed to write to {}", self.part_path.display()))?;
        self.hasher.update(chunk);
        self.bytes_written = new_total;
        Ok(())
    }

    /// Bytes written so far (also usable for progress reporting).
    pub fn bytes_written(&self) -> u64 {
        self.bytes_written
    }

    /// Path of the in-flight `.part` file.
    pub fn part_path(&self) -> &Path {
        &self.part_path
    }

    /// Path the file will have once installed.
    pub fn final_path(&self) -> &Path {
        &self.final_path
    }

    /// Verifies the total size and SHA-256 against `expected`, then renames the
    /// `.part` into place and returns the final path.
    ///
    /// On any failure the `.part` file is removed and the final path is not created
    /// or modified: a corrupt download never becomes an installed model.
    pub fn finish(mut self, expected: &ModelFile) -> Result<PathBuf> {
        if expected.size != self.expected_size {
            bail!(
                "download sink for {} was opened for {} bytes but expects {}",
                self.expected_name,
                self.expected_size,
                expected.size
            );
        }
        if self.bytes_written != expected.size {
            bail!(
                "size mismatch for {}: received {} bytes, expected {}; the file was not installed",
                expected.name,
                self.bytes_written,
                expected.size
            );
        }

        let hasher = std::mem::take(&mut self.hasher);
        let actual = hasher.finalize_hex();
        if !actual.eq_ignore_ascii_case(&expected.sha256) {
            bail!(
                "SHA-256 mismatch for {}: got {actual}, expected {}; the file was not installed",
                expected.name,
                expected.sha256
            );
        }

        if let Some(mut handle) = self.file.take() {
            handle
                .flush()
                .with_context(|| format!("failed to flush {}", self.part_path.display()))?;
            handle
                .sync_all()
                .with_context(|| format!("failed to sync {}", self.part_path.display()))?;
        }

        std::fs::rename(&self.part_path, &self.final_path).with_context(|| {
            format!(
                "failed to install {} as {}",
                self.part_path.display(),
                self.final_path.display()
            )
        })?;
        self.settled = true;
        Ok(self.final_path.clone())
    }

    /// Abandons the download and removes the `.part` file (idempotent).
    pub fn abort(mut self) {
        self.discard();
    }

    fn discard(&mut self) {
        // Close the handle before deleting so Windows never sees an open file.
        drop(self.file.take());
        self.settled = true;
        if let Err(error) = std::fs::remove_file(&self.part_path) {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(
                    path = %self.part_path.display(),
                    error = %error,
                    "could not remove a partial model download"
                );
            }
        }
    }
}

impl Drop for DownloadSink {
    fn drop(&mut self) {
        if !self.settled {
            self.discard();
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    /// Test directories live under the workspace `target/` directory: the sandbox
    /// used by this repository forbids child processes from creating directories
    /// under `%TEMP%`. Dropping the guard removes the directory.
    struct TestDir {
        path: PathBuf,
    }

    impl TestDir {
        fn new(tag: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
            let root = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("..")
                .join("..")
                .join("target");
            let path = root.join(format!(
                "test-tmp-model-manager-{}-{}-{}",
                std::process::id(),
                sequence,
                tag
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("test directory must be creatable");
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn test_file(name: &str, contents: &[u8]) -> ModelFile {
        ModelFile {
            name: name.to_string(),
            url: format!("https://example.invalid/{name}"),
            sha256: sha256_hex(contents),
            size: contents.len() as u64,
        }
    }

    fn test_manifest(id: &str, files: Vec<ModelFile>) -> ModelManifest {
        ModelManifest {
            id: id.to_string(),
            version: "1".to_string(),
            files,
        }
    }

    fn install(dir: &Path, file: &ModelFile, contents: &[u8]) {
        std::fs::create_dir_all(dir).expect("models dir");
        std::fs::write(dir.join(&file.name), contents).expect("model file");
    }

    fn part_path(dir: &Path, file: &ModelFile) -> PathBuf {
        dir.join(format!("{}.part", file.name))
    }

    fn final_path(dir: &Path, file: &ModelFile) -> PathBuf {
        dir.join(&file.name)
    }

    // -- SHA-256 ------------------------------------------------------------

    #[test]
    fn offline_import_rejects_bad_sets_and_cancellation_before_publishing() {
        let src = TestDir::new("source");
        let dst = TestDir::new("target");
        let manager = ModelManager::new(dst.path().to_owned());
        let a = test_file("tokens.txt", b"vocab");
        let b = test_file("model.onnx", b"model");
        let manifest = test_manifest("offline", vec![a.clone(), b.clone()]);
        install(dst.path(), &a, b"prior");
        install(src.path(), &a, b"vocab");
        assert!(manager
            .import_directory(&manifest, src.path(), |_| true)
            .is_err());
        install(src.path(), &b, b"wrong");
        assert!(manager
            .import_directory(&manifest, src.path(), |_| true)
            .is_err());
        install(src.path(), &b, b"model");
        assert!(manager
            .import_directory(&manifest, src.path(), |p| p < 0.9)
            .is_err());
        assert_eq!(std::fs::read(final_path(dst.path(), &a)).unwrap(), b"prior");
        assert!(!final_path(dst.path(), &b).exists());
        for f in [&a, &b] {
            assert!(!part_path(dst.path(), f).exists());
        }
        manager
            .import_directory(&manifest, src.path(), |_| true)
            .unwrap();
        assert!(manager.marker_covers(&manifest));
        assert!(manager.verify(&manifest).unwrap().ok);
    }

    #[test]
    fn sha256_matches_known_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn sha256_handles_56_byte_block_boundary() {
        // Standard FIPS 180-4 vector: the 448-bit message forces the extra padding
        // block (56 bytes leaves no room for the 0x80 byte plus the 8-byte length).
        let input = b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq";
        assert_eq!(input.len(), 56);
        assert_eq!(
            sha256_hex(input),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn sha256_handles_one_megabyte_of_a() {
        // One million bytes (the NIST vector), not 1 MiB.
        let million = vec![b'a'; 1_000_000];
        assert_eq!(
            sha256_hex(&million),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
    }

    #[test]
    fn sha256_incremental_matches_one_shot() {
        let data: Vec<u8> = (0..1000u32).map(|value| (value % 251) as u8).collect();
        let expected = sha256_hex(&data);

        for chunk_len in [1usize, 3, 7, 55, 56, 63, 64, 65, 127, 500, 1000] {
            let mut hasher = Sha256::new();
            for chunk in data.chunks(chunk_len) {
                hasher.update(chunk);
            }
            assert_eq!(
                hasher.finalize_hex(),
                expected,
                "chunked hashing with {chunk_len}-byte chunks diverged"
            );
        }

        // Empty updates are no-ops.
        let mut hasher = Sha256::new();
        hasher.update(&[]);
        hasher.update(&data);
        hasher.update(&[]);
        assert_eq!(hasher.finalize_hex(), expected);
    }

    // -- manifest -----------------------------------------------------------

    #[test]
    fn gigaam_manifest_pins_the_published_files() {
        let manifest = gigaam_v3_manifest();
        assert_eq!(manifest.id, "gigaam-v3-e2e-ctc-int8");
        assert_eq!(manifest.version, "1");
        assert_eq!(manifest.files.len(), 2);
        assert_eq!(manifest.total_size(), 224_893_347 + 2_007);

        for file in &manifest.files {
            assert_eq!(
                file.sha256.len(),
                64,
                "sha256 of {} is not hex-64",
                file.name
            );
            assert!(
                file.sha256.chars().all(|c| c.is_ascii_hexdigit()),
                "sha256 of {} is not hex: {}",
                file.name,
                file.sha256
            );
            assert_eq!(file.sha256, file.sha256.to_ascii_lowercase());
            assert!(file.size > 0);
            assert!(file.url.starts_with(
                "https://github.com/Inhum/voica-win/releases/download/model-gigaam-v3-e2e-ctc-int8-1/"
            ));
        }

        // The small vocabulary must be downloaded first.
        assert_eq!(manifest.files[0].name, "v3_e2e_ctc_vocab.txt");
        assert_eq!(manifest.files[0].size, 2_007);
        assert_eq!(
            manifest.files[0].sha256,
            "142de7570b3de5b3035ce111a89c228e80e6085273731d944093ddf24fa539cd"
        );
        assert_eq!(
            manifest.files[0].url,
            "https://github.com/Inhum/voica-win/releases/download/model-gigaam-v3-e2e-ctc-int8-1/v3_e2e_ctc_vocab.txt"
        );

        assert_eq!(manifest.files[1].name, "v3_e2e_ctc.int8.onnx");
        assert_eq!(manifest.files[1].size, 224_893_347);
        assert_eq!(
            manifest.files[1].sha256,
            "2e3fcb7a7b66030336fd10c2fcfb033bd1dc7e1bf238fe5cfd83b1d0cfc9d28e"
        );
        assert_eq!(
            manifest.files[1].url,
            "https://github.com/Inhum/voica-win/releases/download/model-gigaam-v3-e2e-ctc-int8-1/v3_e2e_ctc.int8.onnx"
        );
    }

    // -- is_installed_fast --------------------------------------------------

    #[test]
    fn is_installed_fast_is_false_on_an_empty_dir() {
        let dir = TestDir::new("empty");
        let manager = ModelManager::new(dir.path().to_path_buf());
        let manifest = gigaam_v3_manifest();

        assert!(!manager.is_installed_fast(&manifest));
        assert!(!manager.marker_covers(&manifest));
        assert!(!manager.marker_path().exists());
    }

    #[test]
    fn is_installed_fast_checks_the_size_not_only_existence() {
        let dir = TestDir::new("fast-size");
        let manager = ModelManager::new(dir.path().to_path_buf());
        let model = test_file("model.bin", b"0123456789");
        let vocab = test_file("vocab.txt", b"abc");
        let manifest = test_manifest("test-model", vec![model.clone(), vocab.clone()]);

        install(dir.path(), &vocab, b"abc");
        // Right name, wrong size: the old "exists" check called this installed.
        install(dir.path(), &model, b"012345678");
        assert!(!manager.is_installed_fast(&manifest));

        install(dir.path(), &model, b"0123456789");
        assert!(manager.is_installed_fast(&manifest));

        std::fs::remove_file(dir.path().join(&vocab.name)).expect("remove vocab");
        assert!(!manager.is_installed_fast(&manifest));
    }

    // -- download sink ------------------------------------------------------

    #[test]
    fn begin_download_writes_only_the_part_file() {
        let dir = TestDir::new("begin");
        let manager = ModelManager::new(dir.path().to_path_buf());
        let model = test_file("model.bin", b"payload");

        let mut sink = manager.begin_download(&model).expect("begin download");
        assert_eq!(sink.bytes_written(), 0);
        assert_eq!(sink.part_path(), part_path(dir.path(), &model).as_path());
        assert!(part_path(dir.path(), &model).exists());
        assert!(!final_path(dir.path(), &model).exists());

        sink.write(b"pay").expect("write");
        assert_eq!(sink.bytes_written(), 3);
        assert_eq!(
            std::fs::read(part_path(dir.path(), &model)).expect("read part"),
            b"pay"
        );
        assert!(!final_path(dir.path(), &model).exists());

        // Dropping an unfinished sink must clean up the partial file.
        drop(sink);
        assert!(!part_path(dir.path(), &model).exists());
        assert!(!final_path(dir.path(), &model).exists());
    }

    #[test]
    fn finish_with_correct_bytes_renames_atomically() {
        let dir = TestDir::new("finish-ok");
        let manager = ModelManager::new(dir.path().to_path_buf());
        let model = test_file("model.bin", b"hello model");

        let mut sink = manager.begin_download(&model).expect("begin download");
        sink.write(b"hello ").expect("write first chunk");
        sink.write(b"model").expect("write second chunk");
        assert_eq!(sink.bytes_written(), 11);

        let installed = sink.finish(&model).expect("finish");
        assert_eq!(installed, final_path(dir.path(), &model));
        assert_eq!(
            std::fs::read(&installed).expect("read installed"),
            b"hello model"
        );
        assert!(!part_path(dir.path(), &model).exists());
    }

    #[test]
    fn finish_with_wrong_bytes_fails_and_leaves_no_final_file() {
        let dir = TestDir::new("finish-sha");
        let manager = ModelManager::new(dir.path().to_path_buf());
        let expected = test_file("model.bin", b"AAAAA");

        let mut sink = manager.begin_download(&expected).expect("begin download");
        sink.write(b"BBBBB").expect("write same-size wrong bytes");

        let error = sink.finish(&expected).expect_err("wrong hash must fail");
        assert!(
            error.to_string().contains("SHA-256 mismatch"),
            "unexpected error: {error}"
        );
        assert!(!final_path(dir.path(), &expected).exists());
        assert!(!part_path(dir.path(), &expected).exists());
    }

    #[test]
    fn finish_with_wrong_size_fails_and_leaves_no_final_file() {
        let dir = TestDir::new("finish-size");
        let manager = ModelManager::new(dir.path().to_path_buf());
        let expected = test_file("model.bin", b"AAAAA");

        let mut sink = manager.begin_download(&expected).expect("begin download");
        sink.write(b"AAA").expect("write too few bytes");

        let error = sink.finish(&expected).expect_err("short file must fail");
        assert!(
            error.to_string().contains("size mismatch"),
            "unexpected error: {error}"
        );
        assert!(!final_path(dir.path(), &expected).exists());
        assert!(!part_path(dir.path(), &expected).exists());
    }

    #[test]
    fn write_rejects_more_bytes_than_expected() {
        let dir = TestDir::new("write-over");
        let manager = ModelManager::new(dir.path().to_path_buf());
        let expected = test_file("model.bin", b"AAAAA");

        let mut sink = manager.begin_download(&expected).expect("begin download");
        let error = sink
            .write(b"AAAAAA")
            .expect_err("oversized chunk must fail");
        assert!(
            error.to_string().contains("larger than the expected"),
            "unexpected error: {error}"
        );
        drop(sink);
        assert!(!part_path(dir.path(), &expected).exists());
        assert!(!final_path(dir.path(), &expected).exists());
    }

    #[test]
    fn abort_removes_the_part_file() {
        let dir = TestDir::new("abort");
        let manager = ModelManager::new(dir.path().to_path_buf());
        let model = test_file("model.bin", b"AAAAA");

        let mut sink = manager.begin_download(&model).expect("begin download");
        sink.write(b"AA").expect("write");
        sink.abort();

        assert!(!part_path(dir.path(), &model).exists());
        assert!(!final_path(dir.path(), &model).exists());
    }

    #[test]
    fn cancel_download_is_idempotent_and_keeps_installed_files() {
        let dir = TestDir::new("cancel");
        let manager = ModelManager::new(dir.path().to_path_buf());
        let model = test_file("model.bin", b"AAAAA");
        install(dir.path(), &model, b"AAAAA");

        // No .part at all: a no-op.
        manager.cancel_download(&model);

        let sink = manager.begin_download(&model).expect("begin download");
        drop(sink);
        manager.cancel_download(&model);
        manager.cancel_download(&model);

        assert!(!part_path(dir.path(), &model).exists());
        assert!(
            final_path(dir.path(), &model).exists(),
            "cancelling a download must not delete an installed file"
        );
    }

    // -- verify and marker --------------------------------------------------

    #[test]
    fn verify_reports_missing_and_corrupt_files() {
        let dir = TestDir::new("verify-bad");
        let manager = ModelManager::new(dir.path().to_path_buf());
        let good = test_file("good.bin", b"good bytes");
        let bad = test_file("bad.bin", b"good bytes");
        let absent = test_file("absent.bin", b"abc");
        let manifest = test_manifest(
            "test-model",
            vec![good.clone(), bad.clone(), absent.clone()],
        );

        install(dir.path(), &good, b"good bytes");
        install(dir.path(), &bad, b"tampered!");

        let report = manager.verify(&manifest).expect("verify");
        assert!(!report.ok);
        assert_eq!(report.verified, vec!["good.bin".to_string()]);
        assert_eq!(report.corrupt, vec!["bad.bin".to_string()]);
        assert_eq!(report.missing, vec!["absent.bin".to_string()]);
        assert!(
            !manager.marker_path().exists(),
            "a failing verify must not write a marker"
        );
    }

    #[test]
    fn verify_writes_a_marker_and_marker_covers_skips_the_rehash() {
        let dir = TestDir::new("marker");
        let manager = ModelManager::new(dir.path().to_path_buf());
        let model = test_file("model.bin", b"model bytes");
        let vocab = test_file("vocab.txt", b"vocab");
        let manifest = test_manifest("test-model", vec![model.clone(), vocab.clone()]);

        install(dir.path(), &model, b"model bytes");
        install(dir.path(), &vocab, b"vocab");

        let report = manager.verify(&manifest).expect("verify");
        assert!(report.ok, "report must pass: {report:?}");
        assert_eq!(report.verified.len(), 2);
        assert!(manager.marker_path().exists());
        assert!(manager.marker_covers(&manifest));
        assert!(manager.is_installed_fast(&manifest));

        // The marker JSON follows the documented shape.
        let raw = std::fs::read(manager.marker_path()).expect("read marker");
        let json: serde_json::Value = serde_json::from_slice(&raw).expect("marker json");
        assert_eq!(json["manifest_id"], "test-model");
        assert_eq!(json["version"], "1");
        let files = json["files"].as_array().expect("files array");
        assert_eq!(files.len(), 2);
        for entry in files {
            assert!(entry["name"].is_string());
            assert!(entry["size"].is_number());
            assert_eq!(
                entry["sha256"].as_str().expect("sha256").len(),
                64,
                "sha256 must be full hex"
            );
            assert!(
                entry["mtime_unix"].is_number(),
                "mtime_unix must be a number"
            );
        }

        // Another manifest never matches this marker.
        let other = test_manifest("another-model", manifest.files.clone());
        assert!(!manager.marker_covers(&other));
        let other_version = ModelManifest {
            id: manifest.id.clone(),
            version: "2".to_string(),
            files: manifest.files.clone(),
        };
        assert!(!manager.marker_covers(&other_version));
    }

    #[test]
    fn corrupting_a_file_invalidates_the_marker() {
        let dir = TestDir::new("corrupt-marker");
        let manager = ModelManager::new(dir.path().to_path_buf());
        let model = test_file("model.bin", b"AAAAA");
        let manifest = test_manifest("test-model", vec![model.clone()]);

        install(dir.path(), &model, b"AAAAA");
        assert!(manager.verify(&manifest).expect("verify").ok);
        assert!(manager.marker_covers(&manifest));

        // Same size, different bytes. The pause lets the file system clock tick so
        // the modification time really changes (Windows updates it per timer tick).
        std::thread::sleep(std::time::Duration::from_millis(50));
        std::fs::write(final_path(dir.path(), &model), b"BBBBB").expect("corrupt the file");

        assert!(
            !manager.marker_covers(&manifest),
            "a touched file must send it back through the hash"
        );
        let report = manager.verify(&manifest).expect("verify corrupted");
        assert!(!report.ok);
        assert_eq!(report.corrupt, vec!["model.bin".to_string()]);
        assert!(
            !manager.marker_path().exists(),
            "a stale marker must be removed when verification fails"
        );
    }

    #[test]
    fn marker_tolerates_missing_and_corrupt_json() {
        let dir = TestDir::new("marker-garbage");
        let manager = ModelManager::new(dir.path().to_path_buf());
        let model = test_file("model.bin", b"model bytes");
        let manifest = test_manifest("test-model", vec![model.clone()]);

        assert!(!manager.marker_covers(&manifest), "no marker yet");

        std::fs::write(manager.marker_path(), b"{ not json").expect("write garbage marker");
        assert!(!manager.marker_covers(&manifest));

        std::fs::write(manager.marker_path(), b"[]").expect("write legacy marker");
        assert!(!manager.marker_covers(&manifest));

        install(dir.path(), &model, b"model bytes");
        let report = manager.verify(&manifest).expect("verify");
        assert!(report.ok);
        assert!(manager.marker_covers(&manifest));
    }

    // -- remove_installed ---------------------------------------------------

    #[test]
    fn remove_installed_deletes_only_manifest_files() {
        let dir = TestDir::new("remove");
        let manager = ModelManager::new(dir.path().to_path_buf());
        let model = test_file("model.bin", b"model bytes");
        let vocab = test_file("vocab.txt", b"vocab");
        let manifest = test_manifest("test-model", vec![model.clone(), vocab.clone()]);

        install(dir.path(), &model, b"model bytes");
        install(dir.path(), &vocab, b"vocab");
        std::fs::write(dir.path().join("unrelated.txt"), b"keep me").expect("unrelated file");
        assert!(manager.verify(&manifest).expect("verify").ok);
        assert!(manager.marker_path().exists());

        manager.remove_installed(&manifest).expect("remove");

        assert!(!final_path(dir.path(), &model).exists());
        assert!(!final_path(dir.path(), &vocab).exists());
        assert!(dir.path().join("unrelated.txt").exists());
        assert!(!manager.marker_path().exists());
        assert!(!manager.is_installed_fast(&manifest));

        // Idempotent: removing an already removed model is not an error.
        manager.remove_installed(&manifest).expect("remove twice");
    }

    #[test]
    fn remove_installed_removes_part_leftovers() {
        let dir = TestDir::new("remove-part");
        let manager = ModelManager::new(dir.path().to_path_buf());
        let model = test_file("model.bin", b"AAAAA");
        let manifest = test_manifest("test-model", vec![model.clone()]);

        let sink = manager.begin_download(&model).expect("begin download");
        drop(sink);
        std::fs::write(part_path(dir.path(), &model), b"stale part").expect("write stale part");
        assert!(part_path(dir.path(), &model).exists());

        manager.remove_installed(&manifest).expect("remove");
        assert!(!part_path(dir.path(), &model).exists());
    }
}
