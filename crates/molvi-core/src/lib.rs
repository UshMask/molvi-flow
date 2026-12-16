//! Molviflow Core Library
//! Cross-platform speech-to-text, translation, and text-processing pipeline.

pub mod accuracy;
pub mod audio;
#[cfg(feature = "local-ai")]
mod beam;
#[cfg(feature = "local-ai")]
pub mod speech_quality;
#[derive(Clone, Copy, Default)]
pub struct FinalOptions<'a> {
    pub terms: Option<&'a str>,
    pub kenlm: Option<&'a str>,
    pub denoise: bool,
}
pub mod capture;
pub mod clipboard;
pub mod code_protection;
pub mod context;
#[cfg(feature = "local-ai")]
pub mod ctc;
pub mod dictionary;
pub mod fillers;
pub mod llm;
#[cfg(feature = "local-ai")]
pub mod local_engine;
#[cfg(not(feature = "local-ai"))]
#[path = "local_engine_stub.rs"]
pub mod local_engine;
pub mod local_llm;
#[cfg(feature = "local-ai")]
pub mod mel;
pub mod model_manager;
pub mod modules;
pub mod net;
#[cfg(feature = "local-ai")]
pub mod ort_runtime;
pub mod output;
pub mod pipeline;
pub mod provider;
pub mod quotes;
pub mod scenario;
pub mod session;
pub mod settings;
pub mod speculative;
pub mod storage;
pub mod stt;
pub mod target;
pub mod term_fix;
pub mod text_rules;
pub mod translator;
#[cfg(feature = "local-ai")]
pub mod vad;
#[cfg(feature = "local-ai")]
pub mod wakeword;
#[cfg(not(feature = "local-ai"))]
#[path = "wakeword_stub.rs"]
pub mod wakeword;

pub use audio::{
    AudioLevelState, AudioRecorder, AudioRewindBuffer, AudioSource, TARGET_SAMPLE_RATE,
};
pub use clipboard::{ClipboardInjector, ClipboardKeeper};
#[cfg(feature = "local-ai")]
pub use ctc::{ctc_greedy_decode, parse_vocab, stitch_overlap, BLANK_ID};
pub use fillers::clean_fillers;
pub use llm::LlmClient;
pub use local_engine::LocalEngine;
#[cfg(feature = "local-ai")]
pub use mel::MelFrontend;
pub use model_manager::{
    gigaam_v3_manifest, sha256_hex, DownloadSink, ModelFile, ModelManager, ModelManifest, Sha256,
    VerifyReport,
};
pub use net::{NetClient, NetConfig, NetError, NetErrorKind, ProxyMode};
#[cfg(feature = "local-ai")]
pub use ort_runtime::shared_environment;
pub use pipeline::{
    AtomicPasteSink, IInputProvider, IOutputSink, ITransformer, ITrigger, InputData,
    LoopbackRewindInputProvider, OutputPayload, RewriteActionKind, RewriteTransformer,
    SelectionInputProvider, TextActionPipeline, TransformedData, TranslateTransformer,
    TriggerEvent,
};
pub use quotes::balance_quotes;
pub use settings::{
    local_asr_language_index, EngineChoice, EngineResolution, LocalAsrModel, LocalDevice,
    OutputMode, Settings, TranslationBackend, LOCAL_ASR_LANGUAGES,
};
pub use speculative::{
    HudAction, Refiner, SpeculativeConfig, SpeculativeEngine, SpeculativeRun, SpeculativeUpdate,
};
pub use storage::{HistoryEntry, HistoryStore};
pub use stt::{encode_wav, GroqWhisperClient, SttEngine};
pub use term_fix::{
    consonant_skeleton, fix_terms, fix_terms_with_vocabulary, levenshtein_ratio, parse_vocabulary,
};
pub use text_rules::{TextRuleOptions, TextRules};
pub use translator::{LanguageDirection, Translator};
#[cfg(feature = "local-ai")]
pub use vad::{VadConfig, VadEvent, VoiceActivityDetector};
pub use wakeword::{
    keyword_display_name, model_dir, WakeWordConfig, WakeWordDetector, WakeWordEvent,
    WakeWordListener, WakeWordStatus, WAKE_WORD_SAMPLE_RATE,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionMode {
    Dictation,
    Translate,
    AskAi,
    EditSelection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Idle,
    Listening,
    Processing,
    Done,
    Error,
}

mod shared_audio;

pub mod app_profile;

pub mod dictionary_format;

pub mod clipboard_snapshot;

pub mod caption_buffer;

pub mod key_chord;
