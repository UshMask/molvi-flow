//! Typed application settings contract (P0-1).
//!
//! Settings are persisted as untyped key/value strings in the SQLite settings
//! table (see crate::storage::HistoryStore). The key for every field is its
//! snake_case name, exactly as used by the Slint UI:
//!
//! * booleans are stored as "1" / "0";
//! * enumerations are stored as the integer index of the Slint UI
//!   (output_mode: 0 = Paste, 1 = ClipboardOnly; translation_backend:
//!   0 = Cloud, 1 = Local; local_device: 0 = Auto, 1 = DirectMl, 2 = Cpu);
//! * numbers are stored as decimal strings in the UI range.
//!
//! Reading is deliberately tolerant: a missing key, an empty string or garbage
//! never panics and never aborts the app - the documented default is used and
//! every numeric value is clamped to its UI range. Writing is atomic: all keys
//! are upserted inside a single SQLite transaction via
//! HistoryStore::set_settings_batch, so a crash mid-save cannot leave a
//! half-written configuration behind.
//!
//! Unknown keys (legacy vocabulary, island_x, first_run_completed, comp_*, ...)
//! are never read, overwritten or deleted by this module. The single exception
//! is a one-way migration: when vocabulary_text is missing, load()
//! falls back to the legacy vocabulary key, while save() keeps writing only the
//! typed vocabulary_text key and leaves the legacy row untouched.

use crate::storage::HistoryStore;

/// Common translation presets. Additional language tags can be supplied by
/// the user, independently of the speech recognizer's supported languages.
pub const TRANSLATION_LANGUAGES: &[(&str, &str, &str)] = &[
    ("auto", "Автоматически", "auto"),
    ("ru", "Русский", "Russian"),
    ("en", "Английский", "English"),
    ("de", "Немецкий", "German"),
    ("fr", "Французский", "French"),
    ("es", "Испанский", "Spanish"),
    ("it", "Итальянский", "Italian"),
    ("pt", "Португальский", "Portuguese"),
    ("zh", "Китайский", "Chinese"),
    ("ja", "Японский", "Japanese"),
    ("ko", "Корейский", "Korean"),
    ("tr", "Турецкий", "Turkish"),
    ("uk", "Украинский", "Ukrainian"),
    ("kk", "Казахский", "Kazakh"),
    ("pl", "Польский", "Polish"),
    ("ar", "Арабский", "Arabic"),
];

fn translation_code(value: &str, source: bool) -> Option<String> {
    let value = value.trim();
    let lower = value.to_lowercase();
    if let Some((code, _, _)) = TRANSLATION_LANGUAGES.iter().find(|(code, name, english)| {
        *code == lower || name.to_lowercase() == lower || english.eq_ignore_ascii_case(value)
    }) {
        return (source || *code != "auto").then(|| (*code).into());
    }
    // Keep custom tags such as pt-BR, zh-Hant-TW and es-419. The provider
    // determines which languages it actually supports.
    let mut parts = value.split('-');
    let language = parts.next()?;
    if value.len() > 24
        || !(2..=3).contains(&language.len())
        || !language.bytes().all(|c| c.is_ascii_alphabetic())
        || !parts.all(|part| {
            (2..=8).contains(&part.len()) && part.bytes().all(|c| c.is_ascii_alphanumeric())
        })
    {
        return None;
    }
    Some(value.into())
}

/// Validate before probing or saving so both operations use the same direction.
pub fn translation_direction(source: &str, target: &str) -> anyhow::Result<(String, String)> {
    let source = translation_code(source, true).ok_or_else(|| {
        anyhow::anyhow!("Выберите исходный язык или введите его код, например ru")
    })?;
    let target = translation_code(target, false).ok_or_else(|| {
        anyhow::anyhow!("Выберите язык перевода или введите его код, например en")
    })?;
    Ok((source, target))
}

/// Optional dictation instructions in island display order.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct DictationStyle {
    pub name: String,
    pub badge: String,
    pub icon: String,
    pub prompt: String,
    pub gguf: String,
    pub pinned: bool,
}

pub const MAX_PINNED_STYLES: usize = 5;

/// How recognised text is delivered to the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputMode {
    /// Paste into the focused window (Ctrl+V).
    Paste,
    /// Only put the text on the clipboard.
    ClipboardOnly,
}

/// Which translation backend to use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranslationBackend {
    /// Cloud LLM provider (OpenRouter / RouterAI / ...).
    Cloud,
    /// Existing loopback server.
    Local,
    /// A GGUF file run by the bundled llama.cpp engine.
    Gguf,
}

/// Compute device preference for the local STT engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalDevice {
    /// Pick the best available device automatically (DirectML when usable).
    Auto,
    /// Force the DirectML execution provider.
    DirectMl,
    /// Force CPU inference.
    Cpu,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LocalAsrModel {
    #[default]
    GigaAmV3,
    GigaAmV4,
    MultilingualV2,
    V4Rnnt,
    V4Fp32,
}

impl LocalAsrModel {
    pub fn from_index(index: i64) -> Self {
        match index {
            1 => Self::GigaAmV4,
            2 => Self::MultilingualV2,
            3 => Self::V4Rnnt,
            4 => Self::V4Fp32,
            _ => Self::GigaAmV3,
        }
    }

    pub fn index(self) -> i64 {
        match self {
            Self::GigaAmV3 => 0,
            Self::GigaAmV4 => 1,
            Self::MultilingualV2 => 2,
            Self::V4Rnnt => 3,
            Self::V4Fp32 => 4,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::GigaAmV3 => "gigaam-v3-e2e-ctc-int8",
            Self::V4Rnnt => "gigaam-v4-e2e-rnnt-int8",
            Self::V4Fp32 => "gigaam-v4-e2e-ctc-fp32",
            Self::GigaAmV4 => "gigaam-v4-e2e-ctc-int8",
            Self::MultilingualV2 => "gigaam-multilingual-v2-e2e-rnnt-int8",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::GigaAmV3 => "GigaAM v3 CTC",
            Self::GigaAmV4 => "GigaAM v4 CTC",
            Self::V4Rnnt => "GigaAM v4 RNN-T INT8",
            Self::V4Fp32 => "GigaAM v4 CTC FP32",
            Self::MultilingualV2 => "GigaAM Multilingual v2",
        }
    }
}

/// Order matches the multilingual ONNX encoder's language vector.
pub const LOCAL_ASR_LANGUAGES: &[(&str, &str)] = &[
    ("auto", "Авто"),
    ("ru", "Русский"),
    ("en", "Английский"),
    ("kk", "Казахский"),
    ("ky", "Кыргызский"),
    ("uz", "Узбекский"),
    ("be", "Белорусский"),
    ("fr", "Французский"),
    ("es", "Испанский"),
    ("ba", "Башкирский"),
    ("ka", "Грузинский"),
    ("hy", "Армянский"),
    ("ro", "Румынский"),
    ("tk", "Туркменский"),
    ("az", "Азербайджанский"),
    ("tg", "Таджикский"),
    ("de", "Немецкий"),
    ("it", "Итальянский"),
    ("nl", "Нидерландский"),
    ("pl", "Польский"),
    ("pt", "Португальский"),
    ("tt", "Татарский"),
];

pub fn local_asr_language_index(language: &str) -> usize {
    LOCAL_ASR_LANGUAGES
        .iter()
        .position(|(code, _)| *code == language)
        .unwrap_or(0)
}

/// Engine that will actually run speech recognition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineChoice {
    Local,
    Cloud,
}

/// Outcome of applying the privacy policy to the STT engine selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineResolution {
    /// A usable engine was found.
    Ready(EngineChoice),
    /// The user explicitly selected the local engine but its model is missing.
    /// The caller must report this instead of silently falling back to cloud.
    LocalModelMissing,
    /// Cloud mode was requested, but neither a cloud API key nor an installed
    /// local model is available. The caller must show a clear error instead of
    /// emitting a fake transcript.
    CloudKeyMissing,
}

/// The typed settings contract. Every field maps to one row of the SQLite
/// settings table (see the module documentation for the encoding).
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub active_scenario: String,
    pub is_ptt_mode: bool,
    pub hotkey_hold_or_toggle: bool,
    pub selected_hotkey: String,
    pub double_tap_toggle: bool,
    pub output_mode: OutputMode,
    pub keep_clipboard: bool,
    pub rewind_enabled: bool,
    pub rewind_seconds: u16,
    pub wake_word_enabled: bool,
    pub wake_word_keyword: String,
    pub use_local_engine: bool,
    pub local_device: LocalDevice,
    pub local_asr_model: LocalAsrModel,
    pub local_asr_language: String,
    pub stt_url: String,
    pub llm_url: String,
    pub llm_model: String,
    pub stt_model: String,
    pub stt_lang: String,
    pub translate_enabled: bool,
    pub translation_backend: TranslationBackend,
    pub translation_gguf_path: String,
    pub translation_provider: String,
    pub translation_url: String,
    pub translation_source: String,
    pub translation_target: String,
    pub translate_model: String,
    pub ai_polish_enabled: bool,
    pub pipeline_order: u8,
    pub remove_fillers: bool,
    pub fix_quotes: bool,
    pub dictation_styles: Vec<DictationStyle>,
    pub ai_prompt: String,
    pub selected_text_hotkey: String,
    pub vocabulary_text: String,
    pub fix_terms_by_rules: bool,
    pub pass_vocab_to_llm: bool,
    pub capture_edges: bool,
    pub ctc_beam: bool,
    pub kenlm_enabled: bool,
    pub rnnoise_enabled: bool,
    pub smart_formatting: bool,
    pub windows_commands_enabled: bool,
    pub local_llm_enabled: bool,
    pub auto_update_enabled: bool,
    pub local_llm_path: String,
    pub kenlm_path: String,
    pub update_channel: String,
    pub update_public_key: String,
    pub voice_commands_enabled: bool,
    pub show_island: bool,
    pub pin_island: bool,
    pub collapse_island: bool,
    pub compact_island: bool,
    /// Application theme. Legacy key: 0 inherits Windows, 1 dark, 2 light.
    pub island_theme: u8,
    pub island_scale: u16,
    pub island_opacity: u8,
    pub live_preview: bool,
    pub preview_timeout: i32,
    pub context_ocr: bool,
    pub context_ocr_cloud: bool,
    pub context_app_cloud: bool,
    pub context_app: bool,
    pub app_rules: String,
    pub context_title: bool,
    pub context_text: bool,
    pub context_selection: bool,
    pub context_title_cloud: bool,
    pub context_text_cloud: bool,
    pub context_selection_cloud: bool,
    pub context_excluded: String,
    pub hud_anchor: u8,
    pub hud_opacity: u8,
    pub captions_translate: bool,
    pub tts_piper_exe: String,
    pub tts_piper_model: String,
    pub autostart: bool,
    pub microphone_enabled: bool,
    pub hud_enabled: bool,
    pub protect_code: bool,
    pub history_enabled: bool,
    pub history_hover: bool,
    pub retention_days: u32,
    pub use_system_proxy: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            active_scenario: String::new(),
            is_ptt_mode: true,
            hotkey_hold_or_toggle: false,
            selected_hotkey: "Right Alt".to_string(),
            double_tap_toggle: true,
            output_mode: OutputMode::Paste,
            keep_clipboard: true,
            rewind_enabled: false,
            rewind_seconds: 30,
            wake_word_enabled: false,
            wake_word_keyword: "hey_jarvis".to_string(),
            use_local_engine: false,
            local_device: LocalDevice::Auto,
            local_asr_model: LocalAsrModel::default(),
            local_asr_language: "auto".into(),
            stt_url: "".to_string(),
            llm_url: "".to_string(),
            llm_model: "local-model".to_string(),
            stt_model: "whisper-large-v3-turbo".to_string(),
            stt_lang: "auto".to_string(),
            translate_enabled: false,
            translation_backend: TranslationBackend::Cloud,
            translation_gguf_path: String::new(),
            translation_provider: "OpenRouter".to_string(),
            translation_url: "https://openrouter.ai/api/v1".to_string(),
            translation_source: "auto".into(),
            translation_target: "en".into(),
            translate_model: "openai/gpt-4o-mini".to_string(),
            ai_polish_enabled: true,
            pipeline_order: 0,
            remove_fillers: true,
            fix_quotes: true,
            dictation_styles: Vec::new(),
            ai_prompt: "Исправь пунктуацию и ошибки, сохрани исходный смысл и тон речи."
                .to_string(),
            selected_text_hotkey: "Alt + U".to_string(),
            vocabulary_text: String::new(),
            fix_terms_by_rules: true,
            pass_vocab_to_llm: false,
            capture_edges: false,
            ctc_beam: false,
            kenlm_enabled: false,
            rnnoise_enabled: false,
            smart_formatting: false,
            windows_commands_enabled: false,
            local_llm_enabled: false,
            auto_update_enabled: false,
            local_llm_path: String::new(),
            kenlm_path: String::new(),
            update_channel: String::new(),
            update_public_key: String::new(),
            voice_commands_enabled: false,
            show_island: true,
            pin_island: false,
            collapse_island: true,
            compact_island: true,
            island_theme: 0,
            island_scale: 100,
            island_opacity: 0,
            live_preview: true,
            preview_timeout: 5,
            context_ocr: false,
            context_ocr_cloud: false,
            context_app_cloud: false,
            context_app: false,
            app_rules: String::new(),
            context_title: false,
            context_text: false,
            context_selection: false,
            context_title_cloud: false,
            context_text_cloud: false,
            context_selection_cloud: false,
            context_excluded: String::new(),
            hud_anchor: 0,
            hud_opacity: 100,
            captions_translate: false,
            tts_piper_exe: String::new(),
            tts_piper_model: String::new(),
            autostart: false,
            microphone_enabled: true,
            hud_enabled: true,
            protect_code: false,
            history_enabled: true,
            history_hover: false,
            retention_days: 30,
            use_system_proxy: true,
        }
    }
}

impl Settings {
    pub fn editing_is_local(&self) -> bool {
        self.local_llm_enabled
            || crate::provider::Endpoint::parse(&self.llm_url).is_ok_and(|e| e.local)
    }

    /// Loads settings from the store. Infallible by design: missing keys,
    /// empty values and malformed values fall back to Settings::default,
    /// out-of-range numbers are clamped to their UI range and enums are
    /// normalised to a valid variant.
    pub fn load(store: &HistoryStore) -> Self {
        let defaults = Self::default();
        let mut settings = Self {
            active_scenario: read_string(store, "active_scenario", &defaults.active_scenario),
            is_ptt_mode: read_bool(store, "is_ptt_mode", defaults.is_ptt_mode),
            hotkey_hold_or_toggle: read_bool(
                store,
                "hotkey_hold_or_toggle",
                defaults.hotkey_hold_or_toggle,
            ),
            selected_hotkey: read_string(store, "selected_hotkey", &defaults.selected_hotkey),
            double_tap_toggle: read_bool(store, "double_tap_toggle", defaults.double_tap_toggle),
            output_mode: OutputMode::from_index(read_int(
                store,
                "output_mode",
                defaults.output_mode.index(),
            )),
            keep_clipboard: read_bool(store, "keep_clipboard", defaults.keep_clipboard),
            rewind_enabled: read_bool(store, "rewind_enabled", defaults.rewind_enabled),
            rewind_seconds: read_clamped(store, "rewind_seconds", 30, 5, 120) as u16,
            wake_word_enabled: read_bool(store, "wake_word_enabled", defaults.wake_word_enabled),
            wake_word_keyword: Self::validate_wake_keyword(&read_string(
                store,
                "wake_word_keyword",
                &defaults.wake_word_keyword,
            )),
            use_local_engine: read_bool(store, "use_local_engine", defaults.use_local_engine),
            local_device: LocalDevice::from_index(read_clamped(
                store,
                "local_device",
                defaults.local_device.index(),
                0,
                2,
            )),
            stt_url: read_string(store, "stt_url", &defaults.stt_url),
            llm_url: read_string(store, "llm_url", &defaults.llm_url),
            llm_model: read_string(store, "llm_model", &defaults.llm_model),
            stt_model: read_string(store, "stt_model", &defaults.stt_model),
            stt_lang: read_string(store, "stt_lang", &defaults.stt_lang),
            local_asr_model: LocalAsrModel::from_index(read_int(store, "local_asr_model", 0)),
            local_asr_language: read_string(
                store,
                "local_asr_language",
                &defaults.local_asr_language,
            ),
            translate_enabled: read_bool(store, "translate_enabled", defaults.translate_enabled),
            translation_backend: TranslationBackend::from_index(read_int(
                store,
                "translation_backend",
                defaults.translation_backend.index(),
            )),
            translation_gguf_path: read_string(store, "translation_gguf_path", ""),
            translation_provider: read_string(
                store,
                "translation_provider",
                &defaults.translation_provider,
            ),
            translation_url: read_string(store, "translation_url", &defaults.translation_url),
            translation_source: read_string(
                store,
                "translation_source",
                &defaults.translation_source,
            ),
            translation_target: read_string(
                store,
                "translation_target",
                &defaults.translation_target,
            ),
            translate_model: read_string(store, "translate_model", &defaults.translate_model),
            ai_polish_enabled: read_bool(store, "ai_polish_enabled", defaults.ai_polish_enabled),
            pipeline_order: read_clamped(
                store,
                "pipeline_order",
                defaults.pipeline_order as i64,
                0,
                1,
            ) as u8,
            remove_fillers: read_bool(store, "remove_fillers", defaults.remove_fillers),
            fix_quotes: read_bool(store, "fix_quotes", defaults.fix_quotes),
            dictation_styles: serde_json::from_str(&read_string(store, "dictation_styles", "[]"))
                .unwrap_or_default(),
            ai_prompt: read_string(store, "ai_prompt", &defaults.ai_prompt),
            selected_text_hotkey: read_string(
                store,
                "selected_text_hotkey",
                &defaults.selected_text_hotkey,
            ),
            vocabulary_text: read_string_with_legacy(
                store,
                "vocabulary_text",
                "vocabulary",
                &defaults.vocabulary_text,
            ),
            fix_terms_by_rules: read_bool(store, "fix_terms_by_rules", defaults.fix_terms_by_rules),
            // Older versions silently persisted true without exposing a control.
            // Only honour consent granted through the new, visible checkbox.
            pass_vocab_to_llm: read_bool(store, "pass_vocab_to_llm", false)
                && read_bool(store, "vocabulary_consent_v1", false),
            capture_edges: read_bool(store, "capture_edges", defaults.capture_edges),
            ctc_beam: read_bool(store, "ctc_beam", defaults.ctc_beam),
            kenlm_enabled: read_bool(store, "kenlm_enabled", defaults.kenlm_enabled),
            rnnoise_enabled: read_bool(store, "rnnoise_enabled", defaults.rnnoise_enabled),
            smart_formatting: read_bool(store, "smart_formatting", defaults.smart_formatting),
            windows_commands_enabled: read_bool(
                store,
                "windows_commands_enabled",
                defaults.windows_commands_enabled,
            ),
            local_llm_enabled: read_bool(store, "local_llm_enabled", defaults.local_llm_enabled),
            auto_update_enabled: read_bool(
                store,
                "auto_update_enabled",
                defaults.auto_update_enabled,
            ),
            local_llm_path: read_string(store, "local_llm_path", &defaults.local_llm_path),
            kenlm_path: read_string(store, "kenlm_path", &defaults.kenlm_path),
            update_channel: read_string(store, "update_channel", &defaults.update_channel),
            update_public_key: read_string(store, "update_public_key", &defaults.update_public_key),
            voice_commands_enabled: read_bool(
                store,
                "voice_commands_enabled",
                defaults.voice_commands_enabled,
            ),
            show_island: read_bool(store, "show_island", defaults.show_island),
            compact_island: read_bool(store, "compact_island", defaults.compact_island),
            collapse_island: read_bool(store, "collapse_island", defaults.collapse_island),
            pin_island: match store.get_setting("pin_island") {
                Ok(None) => read_bool(store, "island_pinned", defaults.pin_island),
                Ok(Some(raw)) => parse_bool(&raw).unwrap_or(defaults.pin_island),
                Err(_) => defaults.pin_island,
            },
            island_theme: read_clamped(store, "island_theme", defaults.island_theme as i64, 0, 2)
                as u8,
            island_scale: read_clamped(store, "island_scale", defaults.island_scale as i64, 75, 200)
                as u16,
            island_opacity: read_clamped(
                store,
                "island_opacity",
                defaults.island_opacity as i64,
                0,
                70,
            ) as u8,
            live_preview: read_bool(store, "live_preview", defaults.live_preview),
            preview_timeout: read_clamped(
                store,
                "preview_timeout",
                defaults.preview_timeout as i64,
                -1,
                60,
            ) as i32,
            context_ocr: read_bool(store, "context_ocr", defaults.context_ocr),
            context_ocr_cloud: read_bool(store, "context_ocr_cloud", defaults.context_ocr_cloud),
            context_app_cloud: read_bool(store, "context_app_cloud", defaults.context_app_cloud),
            context_app: read_bool(store, "context_app", defaults.context_app),
            app_rules: read_string(store, "app_rules", &defaults.app_rules),
            context_title: read_bool(store, "context_title", defaults.context_title),
            context_text: read_bool(store, "context_text", defaults.context_text),
            context_selection: read_bool(store, "context_selection", defaults.context_selection),
            context_title_cloud: read_bool(
                store,
                "context_title_cloud",
                defaults.context_title_cloud,
            ),
            context_text_cloud: read_bool(store, "context_text_cloud", defaults.context_text_cloud),
            context_selection_cloud: read_bool(
                store,
                "context_selection_cloud",
                defaults.context_selection_cloud,
            ),
            context_excluded: read_string(store, "context_excluded", &defaults.context_excluded),
            hud_anchor: read_clamped(store, "hud_anchor", defaults.hud_anchor as i64, 0, 2) as u8,
            hud_opacity: read_clamped(store, "hud_opacity", defaults.hud_opacity as i64, 50, 100)
                as u8,
            captions_translate: read_bool(store, "captions_translate", defaults.captions_translate),
            tts_piper_exe: read_string(store, "tts_piper_exe", &defaults.tts_piper_exe),
            tts_piper_model: read_string(store, "tts_piper_model", &defaults.tts_piper_model),
            autostart: read_bool(store, "autostart", defaults.autostart),
            microphone_enabled: read_bool(store, "microphone_enabled", defaults.microphone_enabled),
            hud_enabled: read_bool(store, "hud_enabled", defaults.hud_enabled),
            protect_code: read_bool(store, "protect_code", defaults.protect_code),
            history_hover: read_bool(store, "history_hover", defaults.history_hover),
            history_enabled: read_bool(store, "history_enabled", defaults.history_enabled),
            // Startup enforces this policy before the user sees any window.
            // A corrupted value or read error must not trigger deletion.
            retention_days: match store.get_setting("retention_days") {
                Ok(None) => defaults.retention_days,
                Ok(Some(value)) => value.trim().parse::<u32>().unwrap_or(0).min(3_650),
                Err(_) => 0,
            },
            use_system_proxy: read_bool(store, "use_system_proxy", defaults.use_system_proxy),
        };
        settings.validate();
        settings
    }

    /// Normalises the settings in place: clamps all numeric ranges, sanitises
    /// the wake-word keyword and trims string fields (restoring their default
    /// when a non-empty field was blanked out). Safe to call at any time.
    pub fn validate(&mut self) {
        self.translation_source =
            translation_code(&self.translation_source, true).unwrap_or_else(|| "auto".into());
        self.translation_target =
            translation_code(&self.translation_target, false).unwrap_or_else(|| "en".into());
        // Numeric ranges mirror the Slint UI sliders/counters.
        self.hud_anchor = self.hud_anchor.clamp(0, 2);
        self.hud_opacity = self.hud_opacity.clamp(50, 100);
        self.pipeline_order = self.pipeline_order.min(1); // 0..=1
        self.island_theme = self.island_theme.min(2); // 0..=2
        self.island_scale = self.island_scale.clamp(75, 200); // 75..=200 %
        self.island_opacity = self.island_opacity.min(70); // 0..=70 %
        self.preview_timeout = self.preview_timeout.clamp(-1, 60); // -1 = never
        self.retention_days = self.retention_days.min(3_650); // 0 = keep forever

        // The enums are strongly typed; invalid persisted indexes are already
        // normalised by load/from_index, so there is nothing to repair.

        let defaults = Self::default();
        self.rewind_seconds = self.rewind_seconds.clamp(5, 120);
        self.wake_word_keyword = Self::validate_wake_keyword(&self.wake_word_keyword);
        normalize_string(&mut self.selected_hotkey, &defaults.selected_hotkey);
        normalize_string(&mut self.stt_model, &defaults.stt_model);
        normalize_string(&mut self.stt_lang, &defaults.stt_lang);
        self.local_asr_language = LOCAL_ASR_LANGUAGES
            [local_asr_language_index(&self.local_asr_language.trim().to_ascii_lowercase())]
        .0
        .into();
        normalize_string(
            &mut self.translation_provider,
            &defaults.translation_provider,
        );
        normalize_string(&mut self.translation_url, &defaults.translation_url);
        normalize_string(&mut self.translate_model, &defaults.translate_model);
        normalize_string(&mut self.ai_prompt, &defaults.ai_prompt);
        let mut pinned = 0;
        self.dictation_styles.retain_mut(|style| {
            style.name = style.name.trim().to_owned();
            style.prompt = style.prompt.trim().to_owned();
            style.gguf = style.gguf.trim().to_owned();
            style.badge = style.badge.trim().chars().take(2).collect();
            if style.name.is_empty() || style.prompt.is_empty() {
                return false;
            }
            if style.badge.is_empty() {
                style.badge = style.name.chars().take(1).collect();
            }
            if style.pinned {
                pinned += 1;
                style.pinned = pinned <= MAX_PINNED_STYLES;
            }
            true
        });
        normalize_string(
            &mut self.selected_text_hotkey,
            &defaults.selected_text_hotkey,
        );
        normalize_string(&mut self.vocabulary_text, &defaults.vocabulary_text);
    }

    /// Persists all settings in one atomic SQLite transaction.
    ///
    /// The values are validated before writing, so a clamped/invalid in-memory
    /// value can never leak into the database. Keys that are not part of the
    /// contract (legacy vocabulary, island_x, comp_*, ...) are untouched.
    pub fn save(&self, store: &HistoryStore) -> anyhow::Result<()> {
        // Loading malformed legacy data is tolerant. Never silently substitute
        // defaults for a direction explicitly submitted by a caller.
        translation_direction(&self.translation_source, &self.translation_target)?;
        let mut normalized = self.clone();
        normalized.validate();

        crate::key_chord::validate_bindings(
            &normalized.selected_hotkey,
            &normalized.selected_text_hotkey,
        )?;
        let entries: Vec<(&str, String)> = vec![
            ("active_scenario", normalized.active_scenario.clone()),
            ("is_ptt_mode", bool_to_setting(normalized.is_ptt_mode)),
            (
                "hotkey_hold_or_toggle",
                bool_to_setting(normalized.hotkey_hold_or_toggle),
            ),
            ("selected_hotkey", normalized.selected_hotkey.clone()),
            (
                "double_tap_toggle",
                bool_to_setting(normalized.double_tap_toggle),
            ),
            ("output_mode", normalized.output_mode.index().to_string()),
            ("keep_clipboard", bool_to_setting(normalized.keep_clipboard)),
            (
                "wake_word_enabled",
                bool_to_setting(normalized.wake_word_enabled),
            ),
            ("rewind_enabled", bool_to_setting(normalized.rewind_enabled)),
            ("rewind_seconds", normalized.rewind_seconds.to_string()),
            ("wake_word_keyword", normalized.wake_word_keyword.clone()),
            (
                "use_local_engine",
                bool_to_setting(normalized.use_local_engine),
            ),
            ("local_device", normalized.local_device.index().to_string()),
            (
                "local_asr_model",
                normalized.local_asr_model.index().to_string(),
            ),
            ("local_asr_language", normalized.local_asr_language.clone()),
            ("stt_url", normalized.stt_url.clone()),
            ("llm_url", normalized.llm_url.clone()),
            ("llm_model", normalized.llm_model.clone()),
            ("stt_model", normalized.stt_model.clone()),
            ("stt_lang", normalized.stt_lang.clone()),
            (
                "translate_enabled",
                bool_to_setting(normalized.translate_enabled),
            ),
            (
                "translation_backend",
                normalized.translation_backend.index().to_string(),
            ),
            (
                "translation_provider",
                normalized.translation_provider.clone(),
            ),
            (
                "translation_gguf_path",
                normalized.translation_gguf_path.clone(),
            ),
            ("translation_url", normalized.translation_url.clone()),
            ("translate_model", normalized.translate_model.clone()),
            (
                "ai_polish_enabled",
                bool_to_setting(normalized.ai_polish_enabled),
            ),
            ("pipeline_order", normalized.pipeline_order.to_string()),
            ("remove_fillers", bool_to_setting(normalized.remove_fillers)),
            ("fix_quotes", bool_to_setting(normalized.fix_quotes)),
            (
                "dictation_styles",
                serde_json::to_string(&normalized.dictation_styles).expect("serializable styles"),
            ),
            ("ai_prompt", normalized.ai_prompt.clone()),
            (
                "selected_text_hotkey",
                normalized.selected_text_hotkey.clone(),
            ),
            ("vocabulary_text", normalized.vocabulary_text.clone()),
            (
                "fix_terms_by_rules",
                bool_to_setting(normalized.fix_terms_by_rules),
            ),
            (
                "pass_vocab_to_llm",
                bool_to_setting(normalized.pass_vocab_to_llm),
            ),
            (
                "vocabulary_consent_v1",
                bool_to_setting(normalized.pass_vocab_to_llm),
            ),
            (
                "voice_commands_enabled",
                bool_to_setting(normalized.voice_commands_enabled),
            ),
            ("capture_edges", bool_to_setting(normalized.capture_edges)),
            ("ctc_beam", bool_to_setting(normalized.ctc_beam)),
            ("kenlm_enabled", bool_to_setting(normalized.kenlm_enabled)),
            (
                "rnnoise_enabled",
                bool_to_setting(normalized.rnnoise_enabled),
            ),
            (
                "smart_formatting",
                bool_to_setting(normalized.smart_formatting),
            ),
            (
                "windows_commands_enabled",
                bool_to_setting(normalized.windows_commands_enabled),
            ),
            (
                "local_llm_enabled",
                bool_to_setting(normalized.local_llm_enabled),
            ),
            (
                "auto_update_enabled",
                bool_to_setting(normalized.auto_update_enabled),
            ),
            ("local_llm_path", normalized.local_llm_path.clone()),
            ("kenlm_path", normalized.kenlm_path.clone()),
            ("update_channel", normalized.update_channel.clone()),
            ("update_public_key", normalized.update_public_key.clone()),
            ("show_island", bool_to_setting(normalized.show_island)),
            (
                "collapse_island",
                bool_to_setting(normalized.collapse_island),
            ),
            ("pin_island", bool_to_setting(normalized.pin_island)),
            ("island_theme", normalized.island_theme.to_string()),
            ("island_scale", normalized.island_scale.to_string()),
            ("island_opacity", normalized.island_opacity.to_string()),
            ("live_preview", bool_to_setting(normalized.live_preview)),
            ("preview_timeout", normalized.preview_timeout.to_string()),
            ("compact_island", bool_to_setting(normalized.compact_island)),
            ("history_hover", bool_to_setting(normalized.history_hover)),
            (
                "history_enabled",
                bool_to_setting(normalized.history_enabled),
            ),
            ("retention_days", normalized.retention_days.to_string()),
            (
                "use_system_proxy",
                bool_to_setting(normalized.use_system_proxy),
            ),
            ("context_title", bool_to_setting(normalized.context_title)),
            ("context_text", bool_to_setting(normalized.context_text)),
            (
                "context_selection",
                bool_to_setting(normalized.context_selection),
            ),
            (
                "context_title_cloud",
                bool_to_setting(normalized.context_title_cloud),
            ),
            (
                "context_text_cloud",
                bool_to_setting(normalized.context_text_cloud),
            ),
            (
                "context_selection_cloud",
                bool_to_setting(normalized.context_selection_cloud),
            ),
            ("context_excluded", normalized.context_excluded.clone()),
            ("context_ocr", bool_to_setting(normalized.context_ocr)),
            (
                "context_ocr_cloud",
                bool_to_setting(normalized.context_ocr_cloud),
            ),
            ("context_app", bool_to_setting(normalized.context_app)),
            ("app_rules", normalized.app_rules.clone()),
            (
                "context_app_cloud",
                bool_to_setting(normalized.context_app_cloud),
            ),
            ("translation_source", normalized.translation_source.clone()),
            ("translation_target", normalized.translation_target.clone()),
            ("hud_anchor", normalized.hud_anchor.to_string()),
            ("hud_opacity", normalized.hud_opacity.to_string()),
            (
                "captions_translate",
                bool_to_setting(normalized.captions_translate),
            ),
            ("tts_piper_exe", normalized.tts_piper_exe.clone()),
            ("tts_piper_model", normalized.tts_piper_model.clone()),
            ("autostart", bool_to_setting(normalized.autostart)),
            (
                "microphone_enabled",
                bool_to_setting(normalized.microphone_enabled),
            ),
            ("hud_enabled", bool_to_setting(normalized.hud_enabled)),
            ("protect_code", bool_to_setting(normalized.protect_code)),
        ];

        store.set_settings_batch(&entries)
    }

    /// Restores every field to its documented default. Call Settings::save
    /// afterwards to persist the reset.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Applies the privacy policy to the STT engine selection.
    ///
    /// * A user who explicitly selected the local engine must NEVER silently
    ///   go to the cloud: if the local model is not installed the result is
    ///   EngineResolution::LocalModelMissing.
    /// * Otherwise a present cloud key is used; without it, an installed local
    ///   model keeps dictation working offline.
    /// * With neither, EngineResolution::CloudKeyMissing tells the caller to
    ///   show a clear error instead of producing a fake transcript.
    pub fn resolve_stt_engine(
        &self,
        local_installed: bool,
        cloud_key_present: bool,
    ) -> EngineResolution {
        if self.use_local_engine {
            return if local_installed {
                EngineResolution::Ready(EngineChoice::Local)
            } else {
                EngineResolution::LocalModelMissing
            };
        }

        if cloud_key_present {
            EngineResolution::Ready(EngineChoice::Cloud)
        } else if local_installed {
            EngineResolution::Ready(EngineChoice::Local)
        } else {
            EngineResolution::CloudKeyMissing
        }
    }

    /// Normalises a wake-word keyword to an openWakeWord model name
    /// ([a-z0-9_], 1..=64 chars). Invalid or empty input yields the default
    /// "hey_jarvis" so an unvalidated keyword can never be persisted or used
    /// to look up a model file.
    pub fn validate_wake_keyword(raw: &str) -> String {
        const DEFAULT_KEYWORD: &str = "hey_jarvis";

        let normalized = raw.trim().to_ascii_lowercase();
        if normalized.is_empty() || normalized.chars().count() > 64 {
            return DEFAULT_KEYWORD.to_string();
        }
        if normalized
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        {
            normalized
        } else {
            DEFAULT_KEYWORD.to_string()
        }
    }
}

impl OutputMode {
    fn from_index(index: i64) -> Self {
        match index {
            1 => Self::ClipboardOnly,
            _ => Self::Paste,
        }
    }

    fn index(self) -> i64 {
        match self {
            Self::Paste => 0,
            Self::ClipboardOnly => 1,
        }
    }
}

impl TranslationBackend {
    pub fn is_local(self) -> bool {
        matches!(self, Self::Local | Self::Gguf)
    }

    pub fn from_index(index: i64) -> Self {
        match index {
            1 => Self::Local,
            2 => Self::Gguf,
            _ => Self::Cloud,
        }
    }

    pub fn index(self) -> i64 {
        match self {
            Self::Cloud => 0,
            Self::Local => 1,
            Self::Gguf => 2,
        }
    }
}

impl LocalDevice {
    fn from_index(index: i64) -> Self {
        match index {
            1 => Self::DirectMl,
            2 => Self::Cpu,
            _ => Self::Auto,
        }
    }

    fn index(self) -> i64 {
        match self {
            Self::Auto => 0,
            Self::DirectMl => 1,
            Self::Cpu => 2,
        }
    }
}

fn bool_to_setting(value: bool) -> String {
    if value {
        "1".to_string()
    } else {
        "0".to_string()
    }
}

fn normalize_string(field: &mut String, default: &str) {
    let trimmed = field.trim();
    if trimmed.is_empty() && !default.is_empty() {
        *field = default.to_string();
    } else {
        *field = trimmed.to_string();
    }
}

fn read_bool(store: &HistoryStore, key: &str, default: bool) -> bool {
    match store.get_setting(key) {
        Ok(Some(raw)) => parse_bool(&raw).unwrap_or(default),
        _ => default,
    }
}

fn parse_bool(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" => Some(true),
        "0" | "false" => Some(false),
        _ => None,
    }
}

fn read_int(store: &HistoryStore, key: &str, default: i64) -> i64 {
    match store.get_setting(key) {
        Ok(Some(raw)) => raw.trim().parse::<i64>().unwrap_or(default),
        _ => default,
    }
}

fn read_clamped(store: &HistoryStore, key: &str, default: i64, low: i64, high: i64) -> i64 {
    read_int(store, key, default).clamp(low, high)
}

fn read_string(store: &HistoryStore, key: &str, default: &str) -> String {
    match store.get_setting(key) {
        Ok(Some(raw)) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() && !default.is_empty() {
                default.to_string()
            } else {
                trimmed.to_string()
            }
        }
        _ => default.to_string(),
    }
}

/// Reads a string setting with a fallback to a legacy key.
///
/// Used only for the vocabulary migration: the previous app stored the term
/// list under the legacy key "vocabulary", while the typed contract uses
/// "vocabulary_text". The legacy row is never written or deleted here.
fn read_string_with_legacy(
    store: &HistoryStore,
    key: &str,
    legacy_key: &str,
    default: &str,
) -> String {
    // An explicitly empty typed value means the user cleared the vocabulary.
    // Never resurrect old words (possibly private) after a clear or reset.
    match store.get_setting(key) {
        Ok(Some(raw)) => raw.trim().to_owned(),
        Ok(None) => read_string(store, legacy_key, default),
        Err(_) => default.into(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn translation_languages_survive_save_reload_and_reject_invalid_edits() {
        let store = HistoryStore::open_in_memory().unwrap();
        let mut settings = Settings::default();
        for (src, dst, expected) in [
            ("Автоматически", "русский", ("auto", "ru")),
            ("английский", " Немецкий ", ("en", "de")),
            ("EN", "Russian", ("en", "ru")),
            ("fr", "tr", ("fr", "tr")),
            ("pt-BR", "zh-Hant-TW", ("pt-BR", "zh-Hant-TW")),
        ] {
            settings.translation_source = src.into();
            settings.translation_target = dst.into();
            settings.save(&store).unwrap();
            let loaded = Settings::load(&store);
            assert_eq!(
                (
                    loaded.translation_source.as_str(),
                    loaded.translation_target.as_str()
                ),
                expected
            );
        }
        for invalid in [
            "auto",
            "Автоматически",
            "xxxyyy",
            "-",
            "ru-",
            "непонятный",
            "",
        ] {
            settings.translation_target = invalid.into();
            assert!(settings.save(&store).is_err());
            assert_eq!(Settings::load(&store).translation_target, "zh-Hant-TW");
        }
        assert!(super::translation_direction("xxxyyy", "ru").is_err());
    }

    #[test]
    fn new_module_context_and_system_preferences_roundtrip() {
        let store = HistoryStore::open_in_memory().unwrap();
        let mut s = Settings::load(&store);
        assert!(!s.context_title && !s.autostart && s.microphone_enabled);
        s.translation_source = "de".into();
        s.translation_target = "ru".into();
        s.context_app_cloud = true;
        s.context_app = true;
        s.app_rules = "[]".into();
        s.context_ocr = true;
        s.context_ocr_cloud = true;
        s.context_title = true;
        s.context_text = true;
        s.context_selection = true;
        s.context_title_cloud = true;
        s.context_text_cloud = true;
        s.context_selection_cloud = true;
        s.context_excluded = "secret.exe".into();
        s.captions_translate = true;
        s.tts_piper_exe = "C:/piper.exe".into();
        s.tts_piper_model = "C:/voice.onnx".into();
        s.hud_anchor = 2;
        s.hud_opacity = 75;
        s.autostart = true;
        s.microphone_enabled = false;
        s.hud_enabled = false;
        s.protect_code = true;
        s.save(&store).unwrap();
        assert_eq!(Settings::load(&store), s);
    }
    #[test]
    fn custom_providers_round_trip_without_secret_fields() {
        let store = crate::HistoryStore::open_in_memory().unwrap();
        let mut settings = super::Settings::load(&store);
        assert!(settings.stt_url.is_empty() && settings.llm_url.is_empty());
        settings.stt_url = "https://speech.example/v1".into();
        settings.llm_url = "http://localhost:8080/v1".into();
        settings.llm_model = "chosen-model".into();
        settings.save(&store).unwrap();
        assert_eq!(super::Settings::load(&store), settings);
        assert!(store.get_setting("custom_llm_key").unwrap().is_none());
    }
    #[test]
    fn compact_island_keeps_existing_style_choices_and_roundtrips() {
        let store = crate::HistoryStore::open_in_memory().unwrap();
        store.set_setting("collapse_island", "0").unwrap();
        let mut settings = super::Settings::load(&store);
        assert!(settings.compact_island && !settings.collapse_island);
        settings.compact_island = false;
        settings.save(&store).unwrap();
        assert!(!super::Settings::load(&store).compact_island);
    }

    #[test]
    fn history_policy_migrates_and_round_trips() {
        let store = crate::HistoryStore::open_in_memory().unwrap();
        let mut settings = super::Settings::load(&store);
        assert!(settings.history_enabled && !settings.history_hover);
        settings.history_hover = true;
        settings.save(&store).unwrap();
        assert!(super::Settings::load(&store).history_hover);
        settings.history_hover = false;
        settings.history_enabled = false;
        settings.save(&store).unwrap();
        assert!(!super::Settings::load(&store).history_enabled);
        assert!(!super::Settings::load(&store).history_hover);
    }
    use super::*;

    fn store() -> HistoryStore {
        HistoryStore::open_in_memory().expect("in-memory history store")
    }

    #[test]
    fn rewind_requires_opt_in_and_roundtrips_with_limits() {
        let store = HistoryStore::open_in_memory().unwrap();
        store.set_setting("comp_rewind", "1").unwrap();
        let mut settings = Settings::load(&store);
        assert!(!settings.rewind_enabled);
        assert_eq!(settings.rewind_seconds, 30);
        settings.rewind_enabled = true;
        settings.rewind_seconds = 999;
        settings.save(&store).unwrap();
        let loaded = Settings::load(&store);
        assert!(loaded.rewind_enabled);
        assert_eq!(loaded.rewind_seconds, 120);
        store.set_setting("rewind_seconds", "0").unwrap();
        assert_eq!(Settings::load(&store).rewind_seconds, 5);
    }

    #[test]
    fn defaults_match_the_contract() {
        let settings = Settings::default();
        assert!(settings.is_ptt_mode);
        assert!(!settings.hotkey_hold_or_toggle);
        assert_eq!(settings.selected_hotkey, "Right Alt");
        assert!(settings.double_tap_toggle);
        assert_eq!(settings.output_mode, OutputMode::Paste);
        assert!(settings.keep_clipboard);
        assert!(!settings.wake_word_enabled);
        assert_eq!(settings.wake_word_keyword, "hey_jarvis");
        assert!(!settings.use_local_engine);
        assert_eq!(settings.local_device, LocalDevice::Auto);
        assert_eq!(settings.stt_model, "whisper-large-v3-turbo");
        assert_eq!(settings.stt_lang, "auto");
        assert!(!settings.translate_enabled);
        assert_eq!(settings.translation_backend, TranslationBackend::Cloud);
        assert_eq!(settings.translation_provider, "OpenRouter");
        assert_eq!(settings.translation_url, "https://openrouter.ai/api/v1");
        assert_eq!(settings.translate_model, "openai/gpt-4o-mini");
        assert!(settings.ai_polish_enabled);
        assert_eq!(settings.pipeline_order, 0);
        assert!(settings.remove_fillers);
        assert!(settings.fix_quotes);
        assert_eq!(
            settings.ai_prompt,
            "Исправь пунктуацию и ошибки, сохрани исходный смысл и тон речи."
        );
        assert_eq!(settings.selected_text_hotkey, "Alt + U");
        assert_eq!(settings.vocabulary_text, "");
        assert!(settings.fix_terms_by_rules);
        assert!(!settings.pass_vocab_to_llm);
        assert!(!settings.capture_edges);
        assert!(!settings.ctc_beam);
        assert!(!settings.kenlm_enabled);
        assert!(!settings.rnnoise_enabled);
        assert!(!settings.smart_formatting);
        assert!(!settings.windows_commands_enabled);
        assert!(!settings.local_llm_enabled);
        assert!(!settings.auto_update_enabled);
        assert!(settings.local_llm_path.is_empty());
        assert!(settings.kenlm_path.is_empty());
        assert!(settings.update_channel.is_empty());
        assert!(settings.update_public_key.is_empty());
        assert!(!settings.voice_commands_enabled);
        assert!(settings.show_island);
        assert!(settings.collapse_island);
        assert!(!settings.pin_island);
        assert_eq!(settings.island_theme, 0);
        assert_eq!(settings.island_scale, 100);
        assert_eq!(settings.island_opacity, 0);
        assert!(settings.live_preview);
        assert_eq!(settings.preview_timeout, 5);
        assert_eq!(settings.retention_days, 30);
        assert!(settings.use_system_proxy);
    }

    #[test]
    fn fresh_store_loads_defaults() {
        let store = store();
        assert_eq!(Settings::load(&store), Settings::default());
    }

    #[test]
    fn local_asr_selection_loads_legacy_defaults_and_round_trips() {
        let store = store();
        let mut settings = Settings::load(&store);
        assert_eq!(settings.local_asr_model, LocalAsrModel::GigaAmV3);
        assert_eq!(settings.local_asr_language, "auto");

        settings.local_asr_model = LocalAsrModel::MultilingualV2;
        settings.local_asr_language = " KK ".into();
        settings.save(&store).unwrap();
        let loaded = Settings::load(&store);
        assert_eq!(loaded.local_asr_model, LocalAsrModel::MultilingualV2);
        assert_eq!(loaded.local_asr_language, "kk");
        assert_eq!(local_asr_language_index(&loaded.local_asr_language), 3);

        for model in [LocalAsrModel::V4Rnnt, LocalAsrModel::V4Fp32] {
            settings.local_asr_model = model;
            settings.save(&store).unwrap();
            assert_eq!(Settings::load(&store).local_asr_model, model);
        }
        store.set_setting("local_asr_model", "99").unwrap();
        store.set_setting("local_asr_language", "xx").unwrap();
        let loaded = Settings::load(&store);
        assert_eq!(loaded.local_asr_model, LocalAsrModel::GigaAmV3);
        assert_eq!(loaded.local_asr_language, "auto");
    }

    #[test]
    fn missing_keys_fall_back_to_defaults() {
        let store = store();
        store.set_setting("island_scale", "150").unwrap();
        store.set_setting("wake_word_enabled", "1").unwrap();

        let settings = Settings::load(&store);
        let defaults = Settings::default();
        assert_eq!(settings.island_scale, 150);
        assert!(settings.wake_word_enabled);
        // Everything that was not written keeps its default.
        assert_eq!(settings.island_theme, defaults.island_theme);
        assert_eq!(settings.ai_prompt, defaults.ai_prompt);
        assert_eq!(settings.selected_hotkey, defaults.selected_hotkey);
        assert_eq!(settings.retention_days, defaults.retention_days);
    }

    #[test]
    fn garbage_values_fall_back_to_defaults_without_panicking() {
        let store = store();
        for (key, value) in [
            ("island_scale", "abc"),
            ("island_opacity", ""),
            ("island_theme", "themes"),
            ("pipeline_order", "???"),
            ("preview_timeout", "NaN"),
            ("local_device", "gpu"),
            ("output_mode", "paste"),
            ("translation_backend", "local"),
            ("is_ptt_mode", "maybe"),
            ("wake_word_enabled", "yes"),
            ("use_local_engine", "2"),
            ("wake_word_keyword", "молви"),
        ] {
            store.set_setting(key, value).unwrap();
        }

        assert_eq!(Settings::load(&store), Settings::default());
    }

    #[test]
    fn corrupted_retention_never_enables_automatic_deletion() {
        let store = store();
        for value in ["", "not-a-number", "-1", "3,5"] {
            store.set_setting("retention_days", value).unwrap();
            assert_eq!(Settings::load(&store).retention_days, 0);
        }
    }

    #[test]
    fn out_of_range_values_are_clamped_on_load() {
        let store = store();
        store.set_setting("island_scale", "999").unwrap();
        store.set_setting("island_opacity", "200").unwrap();
        store.set_setting("retention_days", "99999").unwrap();
        store.set_setting("preview_timeout", "-5").unwrap();
        store.set_setting("island_theme", "7").unwrap();
        store.set_setting("pipeline_order", "9").unwrap();
        store.set_setting("local_device", "9").unwrap();

        let settings = Settings::load(&store);
        assert_eq!(settings.island_scale, 200);
        assert_eq!(settings.island_opacity, 70);
        assert_eq!(settings.retention_days, 3_650);
        assert_eq!(settings.preview_timeout, -1);
        assert_eq!(settings.island_theme, 2);
        assert_eq!(settings.pipeline_order, 1);
        assert_eq!(settings.local_device, LocalDevice::Cpu);
    }

    #[test]
    fn below_range_values_are_clamped_on_load() {
        let store = store();
        store.set_setting("island_scale", "1").unwrap();
        store.set_setting("island_opacity", "-3").unwrap();
        store.set_setting("retention_days", "-1").unwrap();
        store.set_setting("preview_timeout", "-99").unwrap();
        store.set_setting("island_theme", "-1").unwrap();
        store.set_setting("pipeline_order", "-1").unwrap();
        store.set_setting("local_device", "-2").unwrap();

        let settings = Settings::load(&store);
        assert_eq!(settings.island_scale, 75);
        assert_eq!(settings.island_opacity, 0);
        assert_eq!(settings.retention_days, 0);
        assert_eq!(settings.preview_timeout, -1);
        assert_eq!(settings.island_theme, 0);
        assert_eq!(settings.pipeline_order, 0);
        assert_eq!(settings.local_device, LocalDevice::Auto);
    }

    #[test]
    fn wake_keyword_validation_normalises_and_rejects() {
        assert_eq!(
            Settings::validate_wake_keyword("  Hey_Jarvis "),
            "hey_jarvis"
        );
        assert_eq!(Settings::validate_wake_keyword("HEY_JARVIS"), "hey_jarvis");
        assert_eq!(Settings::validate_wake_keyword("molvi_v2"), "molvi_v2");
        assert_eq!(Settings::validate_wake_keyword("ok_123"), "ok_123");
        assert_eq!(Settings::validate_wake_keyword("молви"), "hey_jarvis");
        assert_eq!(Settings::validate_wake_keyword("hey jarvis"), "hey_jarvis");
        assert_eq!(Settings::validate_wake_keyword("molvi-2"), "hey_jarvis");
        assert_eq!(Settings::validate_wake_keyword(""), "hey_jarvis");
        assert_eq!(Settings::validate_wake_keyword("   "), "hey_jarvis");
        assert_eq!(
            Settings::validate_wake_keyword(&"a".repeat(64)),
            "a".repeat(64)
        );
        assert_eq!(
            Settings::validate_wake_keyword(&"a".repeat(65)),
            "hey_jarvis"
        );
    }

    #[test]
    fn enums_round_trip_through_ui_indexes() {
        let store = store();
        let settings = Settings {
            output_mode: OutputMode::ClipboardOnly,
            translation_backend: TranslationBackend::Local,
            local_device: LocalDevice::DirectMl,
            island_theme: 2,
            ..Default::default()
        };
        settings.save(&store).unwrap();

        assert_eq!(
            store.get_setting("output_mode").unwrap(),
            Some("1".to_string())
        );
        assert_eq!(
            store.get_setting("translation_backend").unwrap(),
            Some("1".to_string())
        );
        assert_eq!(
            store.get_setting("local_device").unwrap(),
            Some("1".to_string())
        );
        assert_eq!(
            store.get_setting("island_theme").unwrap(),
            Some("2".to_string())
        );

        let loaded = Settings::load(&store);
        assert_eq!(loaded.output_mode, OutputMode::ClipboardOnly);
        assert_eq!(loaded.translation_backend, TranslationBackend::Local);
        assert_eq!(loaded.local_device, LocalDevice::DirectMl);
        assert_eq!(loaded.island_theme, 2);

        // Direct index -> variant mapping for the remaining variants.
        store.set_setting("output_mode", "0").unwrap();
        store.set_setting("translation_backend", "0").unwrap();
        store.set_setting("local_device", "2").unwrap();
        let loaded = Settings::load(&store);
        assert_eq!(loaded.output_mode, OutputMode::Paste);
        assert_eq!(loaded.translation_backend, TranslationBackend::Cloud);
        assert_eq!(loaded.local_device, LocalDevice::Cpu);
    }

    #[test]
    fn save_and_load_round_trip_preserves_every_field() {
        let store = store();
        let expected = Settings {
            is_ptt_mode: false,
            hotkey_hold_or_toggle: true,
            selected_hotkey: "F8".to_string(),
            double_tap_toggle: false,
            output_mode: OutputMode::ClipboardOnly,
            keep_clipboard: false,
            wake_word_enabled: true,
            wake_word_keyword: "molvi_v2".to_string(),
            use_local_engine: true,
            local_device: LocalDevice::Cpu,
            stt_model: "whisper-large-v3".to_string(),
            stt_lang: "ru".to_string(),
            translate_enabled: true,
            translation_backend: TranslationBackend::Local,
            translation_provider: "RouterAI".to_string(),
            translation_url: "https://routerai.example/v1".to_string(),
            translate_model: "qwen2.5-72b".to_string(),
            ai_polish_enabled: false,
            pipeline_order: 1,
            remove_fillers: false,
            fix_quotes: false,
            ai_prompt: "Сделай текст чистым.".to_string(),
            selected_text_hotkey: "Ctrl + Alt + Q".to_string(),
            vocabulary_text: "Rust\nSlint".to_string(),
            fix_terms_by_rules: false,
            pass_vocab_to_llm: true,
            capture_edges: true,
            ctc_beam: true,
            kenlm_enabled: true,
            rnnoise_enabled: true,
            smart_formatting: true,
            windows_commands_enabled: true,
            local_llm_enabled: true,
            auto_update_enabled: true,
            local_llm_path: "test-local_llm_path".into(),
            kenlm_path: "test-kenlm_path".into(),
            update_channel: "test-update_channel".into(),
            update_public_key: "test-update_public_key".into(),
            voice_commands_enabled: true,
            show_island: false,
            collapse_island: false,
            pin_island: true,
            island_theme: 2,
            island_scale: 150,
            island_opacity: 40,
            live_preview: false,
            preview_timeout: 0,
            retention_days: 7,
            use_system_proxy: false,
            ..Default::default()
        };

        expected.save(&store).unwrap();
        assert_eq!(Settings::load(&store), expected);
    }

    #[test]
    fn reset_returns_defaults_and_persists_them() {
        let store = store();
        let mut settings = Settings {
            is_ptt_mode: false,
            island_scale: 180,
            wake_word_enabled: true,
            ..Default::default()
        };
        settings.save(&store).unwrap();
        assert_ne!(Settings::load(&store), Settings::default());

        settings.reset();
        assert_eq!(settings, Settings::default());
        settings.save(&store).unwrap();
        assert_eq!(Settings::load(&store), Settings::default());
    }

    #[test]
    fn old_hidden_dictionary_default_is_not_consent() {
        let store = HistoryStore::open_in_memory().unwrap();
        store.set_setting("pass_vocab_to_llm", "1").unwrap();
        let mut settings = Settings::load(&store);
        assert!(!settings.pass_vocab_to_llm && !settings.voice_commands_enabled);
        settings.pass_vocab_to_llm = true;
        settings.voice_commands_enabled = true;
        settings.save(&store).unwrap();
        assert_eq!(Settings::load(&store), settings);
        settings.pass_vocab_to_llm = false;
        settings.save(&store).unwrap();
        assert!(!Settings::load(&store).pass_vocab_to_llm);
    }

    #[test]
    fn resolve_stt_engine_respects_the_privacy_gate() {
        // Explicit local engine: never fall through to the cloud.
        let mut settings = Settings {
            use_local_engine: true,
            ..Default::default()
        };
        assert_eq!(
            settings.resolve_stt_engine(true, true),
            EngineResolution::Ready(EngineChoice::Local)
        );
        assert_eq!(
            settings.resolve_stt_engine(true, false),
            EngineResolution::Ready(EngineChoice::Local)
        );
        assert_eq!(
            settings.resolve_stt_engine(false, true),
            EngineResolution::LocalModelMissing
        );
        assert_eq!(
            settings.resolve_stt_engine(false, false),
            EngineResolution::LocalModelMissing
        );

        // Cloud preference: cloud key first, then installed local model.
        settings.use_local_engine = false;
        assert_eq!(
            settings.resolve_stt_engine(false, true),
            EngineResolution::Ready(EngineChoice::Cloud)
        );
        assert_eq!(
            settings.resolve_stt_engine(true, true),
            EngineResolution::Ready(EngineChoice::Cloud)
        );
        assert_eq!(
            settings.resolve_stt_engine(true, false),
            EngineResolution::Ready(EngineChoice::Local)
        );
        assert_eq!(
            settings.resolve_stt_engine(false, false),
            EngineResolution::CloudKeyMissing
        );
    }

    #[test]
    fn boolean_formats_are_accepted_case_insensitively() {
        let store = store();
        store.set_setting("is_ptt_mode", "FALSE").unwrap();
        store.set_setting("double_tap_toggle", "false").unwrap();
        store.set_setting("keep_clipboard", "0").unwrap();
        store.set_setting("wake_word_enabled", "True").unwrap();
        store.set_setting("ai_polish_enabled", "TRUE").unwrap();
        store.set_setting("translate_enabled", "1").unwrap();

        let settings = Settings::load(&store);
        assert!(!settings.is_ptt_mode);
        assert!(!settings.double_tap_toggle);
        assert!(!settings.keep_clipboard);
        assert!(settings.wake_word_enabled);
        assert!(settings.ai_polish_enabled);
        assert!(settings.translate_enabled);
    }

    #[test]
    fn gguf_translation_roundtrip_does_not_change_legacy_server_or_editing() {
        let store = store();
        store.set_setting("advanced_settings", "0").unwrap();
        store.set_setting("translation_backend", "1").unwrap();
        let mut settings = Settings::load(&store);
        assert_eq!(settings.translation_backend, TranslationBackend::Local);
        assert!(settings.translation_gguf_path.is_empty());
        settings.translation_backend = TranslationBackend::Gguf;
        settings.translation_gguf_path = "C:/Models/translate.gguf".into();
        settings.local_llm_path = "C:/Models/edit.gguf".into();
        settings.save(&store).unwrap();
        assert_eq!(Settings::load(&store), settings);
        assert!(settings.translation_backend.is_local());
        assert!(!settings.editing_is_local());
    }

    #[test]
    fn styles_migrate_and_limit_only_pins() {
        let store = store();
        store.set_setting("ai_prompt", "Старая инструкция").unwrap();
        let mut s = Settings::load(&store);
        assert!(s.dictation_styles.is_empty());
        store
            .set_setting(
                "dictation_styles",
                r#"[{"name":"Старый","badge":"С","prompt":"Сохрани смысл","pinned":true}]"#,
            )
            .unwrap();
        let old = Settings::load(&store);
        assert!(old.dictation_styles[0].icon.is_empty());
        assert_eq!(old.dictation_styles[0].badge, "С");
        s.dictation_styles = (1..=6)
            .map(|i| DictationStyle {
                name: format!("Стиль {i}"),
                prompt: "Правка".into(),
                pinned: true,
                ..Default::default()
            })
            .collect();
        s.dictation_styles[0].icon = "briefcase".into();
        s.save(&store).unwrap();
        let loaded = Settings::load(&store);
        assert_eq!(loaded.dictation_styles[0].icon, "briefcase");
        assert_eq!(loaded.dictation_styles.len(), 6);
        assert_eq!(
            loaded.dictation_styles.iter().filter(|s| s.pinned).count(),
            5
        );
        assert_eq!(loaded.ai_prompt, "Старая инструкция");
    }

    #[test]
    fn blank_strings_fall_back_to_defaults() {
        let store = store();
        for key in [
            "selected_hotkey",
            "stt_model",
            "stt_lang",
            "translation_provider",
            "translation_url",
            "translate_model",
            "ai_prompt",
            "selected_text_hotkey",
            "wake_word_keyword",
        ] {
            store.set_setting(key, "   ").unwrap();
        }
        store.set_setting("vocabulary_text", "").unwrap();

        assert_eq!(Settings::load(&store), Settings::default());
    }

    #[test]
    fn save_sanitises_values_before_writing() {
        let store = store();
        let settings = Settings {
            island_scale: 999,
            island_opacity: 255,
            pipeline_order: 9,
            preview_timeout: 90,
            retention_days: 99_999,
            island_theme: 5,
            wake_word_keyword: "  BAD KEY  ".to_string(),
            ai_prompt: "  trimmed prompt  ".to_string(),
            ..Default::default()
        };

        settings.save(&store).unwrap();

        assert_eq!(
            store.get_setting("island_scale").unwrap(),
            Some("200".to_string())
        );
        assert_eq!(
            store.get_setting("island_opacity").unwrap(),
            Some("70".to_string())
        );
        assert_eq!(
            store.get_setting("pipeline_order").unwrap(),
            Some("1".to_string())
        );
        assert_eq!(
            store.get_setting("preview_timeout").unwrap(),
            Some("60".to_string())
        );
        assert_eq!(
            store.get_setting("retention_days").unwrap(),
            Some("3650".to_string())
        );
        assert_eq!(
            store.get_setting("island_theme").unwrap(),
            Some("2".to_string())
        );
        assert_eq!(
            store.get_setting("wake_word_keyword").unwrap(),
            Some("hey_jarvis".to_string())
        );
        assert_eq!(
            store.get_setting("ai_prompt").unwrap(),
            Some("trimmed prompt".to_string())
        );

        let loaded = Settings::load(&store);
        assert_eq!(loaded.island_scale, 200);
        assert_eq!(loaded.island_opacity, 70);
        assert_eq!(loaded.pipeline_order, 1);
        assert_eq!(loaded.preview_timeout, 60);
        assert_eq!(loaded.retention_days, 3_650);
        assert_eq!(loaded.island_theme, 2);
        assert_eq!(loaded.wake_word_keyword, "hey_jarvis");
        assert_eq!(loaded.ai_prompt, "trimmed prompt");
    }

    #[test]
    fn save_does_not_touch_legacy_or_unknown_keys() {
        let store = store();
        let legacy = [
            ("store_audio", "1"),
            ("first_run_completed", "1"),
            ("selected_preset", "2"),
            ("vocabulary", "Rust\nSlint"),
            ("island_x", "100"),
            ("island_y", "200"),
            ("island_vertical", "1"),
            ("island_pinned", "1"),
            ("comp_mic", "0"),
            ("comp_translation", "1"),
        ];
        for (key, value) in legacy {
            store.set_setting(key, value).unwrap();
        }

        let settings = Settings {
            island_scale: 150,
            ..Default::default()
        };
        settings.save(&store).unwrap();
        let _ = Settings::load(&store);

        for (key, value) in legacy {
            assert_eq!(
                store.get_setting(key).unwrap(),
                Some(value.to_string()),
                "legacy key {key} must stay untouched"
            );
        }
    }

    #[test]
    fn explicit_unpin_overrides_legacy_pin_after_reload() {
        let store = store();
        assert!(!Settings::load(&store).pin_island);
        store.set_setting("island_pinned", "1").unwrap();
        let mut settings = Settings::load(&store);
        assert!(settings.pin_island);
        settings.pin_island = false;
        settings.save(&store).unwrap();
        assert!(!Settings::load(&store).pin_island);
    }

    #[test]
    fn legacy_vocabulary_is_migrated_into_vocabulary_text() {
        let store = store();
        store.set_setting("vocabulary", "Rust\nSlint").unwrap();

        // No typed key yet: the legacy row is used as a one-way fallback.
        let settings = Settings::load(&store);
        assert_eq!(settings.vocabulary_text, "Rust\nSlint");

        // Saving writes the typed key and leaves the legacy row in place.
        settings.save(&store).unwrap();
        assert_eq!(
            store.get_setting("vocabulary_text").unwrap(),
            Some("Rust\nSlint".to_string())
        );
        assert_eq!(
            store.get_setting("vocabulary").unwrap(),
            Some("Rust\nSlint".to_string())
        );
        assert_eq!(Settings::load(&store).vocabulary_text, "Rust\nSlint");
    }

    #[test]
    fn clearing_migrated_vocabulary_does_not_restore_legacy_words() {
        let store = store();
        store.set_setting("vocabulary", "private").unwrap();
        let mut settings = Settings::load(&store);
        assert_eq!(settings.vocabulary_text, "private");
        settings.vocabulary_text.clear();
        settings.save(&store).unwrap();
        assert!(Settings::load(&store).vocabulary_text.is_empty());
        assert_eq!(
            store.get_setting("vocabulary").unwrap().as_deref(),
            Some("private")
        );
    }

    #[test]
    fn typed_vocabulary_wins_over_the_legacy_key() {
        let store = store();
        store.set_setting("vocabulary_text", "Slint").unwrap();
        store.set_setting("vocabulary", "Rust\nSlint").unwrap();
        assert_eq!(Settings::load(&store).vocabulary_text, "Slint");
    }
}

#[cfg(test)]
mod scenario_setting_tests {
    use super::*;
    #[test]
    fn legacy_database_and_active_scenario_roundtrip() {
        let store = HistoryStore::open_in_memory().unwrap();
        assert!(Settings::load(&store).active_scenario.is_empty());
        let settings = Settings {
            active_scenario: "local".into(),
            ..Settings::default()
        };
        settings.save(&store).unwrap();
        assert_eq!(Settings::load(&store).active_scenario, "local");
    }
}
