//! Onboarding & first-run wizard business logic and state management.

use anyhow::Result;
use molvi_core::{HistoryStore, LocalAsrModel, Settings};

pub const PROMPT_CLEAN_DICTATION: &str =
    "Исправь пунктуацию и ошибки, сохрани исходный смысл и тон речи.";
pub const PROMPT_TRANSLATOR: &str =
    "Переведи на чистый литературный английский язык, если текст на русском; или на русский, если на английском.";
pub const PROMPT_DEVELOPER: &str =
    "Сохраняй программные термины, переменные (camelCase, snake_case), команды bash/git и код без искажений. Форматируй код и списки при необходимости.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OnboardingConfig {
    pub preset_idx: i32, // 0: Dictation, 1: Translator, 2: Developer, 3: Custom
    pub use_local_engine: bool,
    pub local_asr_model: LocalAsrModel,
    pub groq_key: String,
    pub router_key: String,

    // Modular components
    pub comp_mic: bool,
    pub comp_rewind: bool,
    pub comp_hud_text: bool,
    pub comp_clean_fillers: bool,
    pub comp_punctuation: bool,
    pub comp_translation: bool,
    pub comp_code_protect: bool,
    pub comp_autopaste: bool,
    pub comp_clipboard: bool,
    pub comp_popup_hud: bool,
    pub comp_history: bool,
}

impl Default for OnboardingConfig {
    fn default() -> Self {
        Self {
            preset_idx: 0,
            use_local_engine: true,
            local_asr_model: LocalAsrModel::GigaAmV4,
            groq_key: "".into(),
            router_key: "".into(),
            comp_mic: true,
            comp_rewind: false,
            comp_hud_text: false,
            comp_clean_fillers: true,
            comp_punctuation: true,
            comp_translation: false,
            comp_code_protect: false,
            comp_autopaste: true,
            comp_clipboard: true,
            comp_popup_hud: true,
            comp_history: true,
        }
    }
}

/// Checks whether the user is running the application for the very first time.
pub fn is_first_run(store: &HistoryStore) -> bool {
    match store.get_setting("first_run_completed") {
        Ok(Some(val)) => val != "1",
        _ => true,
    }
}

#[derive(Clone, Copy, Default)]
pub struct QuickOptions {
    pub activation: i32,
    pub clipboard_only: bool,
}

impl QuickOptions {
    pub fn from_settings(settings: &Settings) -> Self {
        Self {
            activation: if settings.hotkey_hold_or_toggle {
                2
            } else {
                i32::from(!settings.is_ptt_mode)
            },
            clipboard_only: settings.output_mode == molvi_core::OutputMode::ClipboardOnly,
        }
    }

    pub fn apply(self, settings: &mut Settings) {
        settings.is_ptt_mode = self.activation != 1;
        settings.hotkey_hold_or_toggle = self.activation == 2;
        settings.output_mode = if self.clipboard_only {
            molvi_core::OutputMode::ClipboardOnly
        } else {
            molvi_core::OutputMode::Paste
        };
    }
}

pub fn apply_quick_setup(
    store: &HistoryStore,
    model: LocalAsrModel,
    shortcut: &str,
    history: bool,
    denoise: bool,
    options: QuickOptions,
) -> Result<()> {
    if !is_first_run(store) {
        return Ok(());
    }
    let mut settings = Settings::load(store);
    settings.use_local_engine = true;
    settings.local_asr_model = model;
    settings.selected_hotkey = shortcut.to_owned();
    settings.history_enabled = history;
    settings.rnnoise_enabled = denoise;
    options.apply(&mut settings);
    settings.microphone_enabled = true;
    settings.ai_polish_enabled = false;
    settings.translate_enabled = false;
    let staged = HistoryStore::open_in_memory()?;
    settings.save(&staged)?;
    staged.set_setting("first_run_completed", "1")?;
    commit_setup(store, &staged)
}

fn commit_setup(destination: &HistoryStore, staged: &HistoryStore) -> Result<()> {
    let values = staged.settings_entries()?;
    let entries: Vec<_> = values
        .iter()
        .map(|(key, value)| (key.as_str(), value.clone()))
        .collect();
    destination.set_settings_batch(&entries)?;
    Ok(())
}

/// Applies the onboarding choices into persistent SQLite storage and OS DPAPI Keyring.
pub fn apply_onboarding_config(store: &HistoryStore, config: &OnboardingConfig) -> Result<()> {
    apply_with_credentials(store, config, |name, key| {
        keyring::Entry::new("molviflow", name)?.set_password(key)?;
        Ok(())
    })
}
fn apply_with_credentials(
    store: &HistoryStore,
    config: &OnboardingConfig,
    save_key: impl Fn(&str, &str) -> Result<()>,
) -> Result<()> {
    for (name, key) in [
        ("groq_api_key", &config.groq_key),
        ("routerai_api_key", &config.router_key),
    ] {
        if !key.trim().is_empty() {
            save_key(name, key)?;
        }
    }
    // Assemble all typed and compatibility settings in RAM, then commit once.
    let destination = store;
    let staged = HistoryStore::open_in_memory()?;
    molvi_core::Settings::load(store).save(&staged)?;
    let store = &staged;
    // 1. Store selected preset
    store.set_setting("selected_preset", &config.preset_idx.to_string())?;

    // 2. Configure AI prompt and translation mode based on preset or custom components
    match config.preset_idx {
        0 => {
            store.set_setting("ai_prompt", PROMPT_CLEAN_DICTATION)?;
            store.set_setting("translate_enabled", "0")?;
            store.set_setting("ai_polish_enabled", "1")?;
        }
        1 => {
            store.set_setting("ai_prompt", PROMPT_TRANSLATOR)?;
            store.set_setting("translate_enabled", "1")?;
            store.set_setting("ai_polish_enabled", "1")?;
        }
        2 => {
            store.set_setting("ai_prompt", PROMPT_DEVELOPER)?;
            store.set_setting("translate_enabled", "0")?;
            store.set_setting("ai_polish_enabled", "1")?;
        }
        _ => {
            // Preset 3: Custom Scenario assembling
            let mut prompt_parts = Vec::new();
            if config.comp_clean_fillers {
                prompt_parts.push("Удали слова-паразиты, заминки и повторы.");
            }
            if config.comp_punctuation {
                prompt_parts
                    .push("Исправь пунктуацию и ошибки, сохрани исходный смысл и тон речи.");
            }
            if config.comp_code_protect {
                prompt_parts.push("Сохраняй программные термины, переменные (camelCase, snake_case), команды bash/git и код без искажений.");
            }
            if config.comp_translation {
                prompt_parts.push("Переведи на чистый литературный английский язык, если текст на русском; или на русский, если на английском.");
            }
            let custom_prompt = if prompt_parts.is_empty() {
                PROMPT_CLEAN_DICTATION.to_string()
            } else {
                prompt_parts.join(" ")
            };

            store.set_setting("ai_prompt", &custom_prompt)?;
            store.set_setting(
                "translate_enabled",
                if config.comp_translation { "1" } else { "0" },
            )?;
            store.set_setting(
                "ai_polish_enabled",
                if config.comp_clean_fillers || config.comp_punctuation || config.comp_code_protect
                {
                    "1"
                } else {
                    "0"
                },
            )?;
        }
    }

    // 3. Persist individual component flags for modular DAG execution
    store.set_setting("comp_mic", if config.comp_mic { "1" } else { "0" })?;
    store.set_setting("comp_rewind", if config.comp_rewind { "1" } else { "0" })?;
    store.set_setting(
        "comp_hud_text",
        if config.comp_hud_text { "1" } else { "0" },
    )?;
    store.set_setting(
        "comp_clean_fillers",
        if config.comp_clean_fillers { "1" } else { "0" },
    )?;
    store.set_setting(
        "comp_punctuation",
        if config.comp_punctuation { "1" } else { "0" },
    )?;
    store.set_setting(
        "comp_translation",
        if config.comp_translation { "1" } else { "0" },
    )?;
    store.set_setting(
        "comp_code_protect",
        if config.comp_code_protect { "1" } else { "0" },
    )?;
    store.set_setting(
        "comp_autopaste",
        if config.comp_autopaste { "1" } else { "0" },
    )?;
    store.set_setting(
        "comp_clipboard",
        if config.comp_clipboard { "1" } else { "0" },
    )?;
    store.set_setting(
        "comp_popup_hud",
        if config.comp_popup_hud { "1" } else { "0" },
    )?;
    store.set_setting("comp_history", if config.comp_history { "1" } else { "0" })?;

    let mut settings = molvi_core::Settings::load(store);
    settings.translate_enabled = config.comp_translation;
    if !config.router_key.trim().is_empty() && config.comp_translation {
        settings.translation_provider = "RouterAI".into();
        settings.translation_url = "https://routerai.ru/api/v1".into();
        settings.translation_backend = molvi_core::TranslationBackend::Cloud;
    }
    settings.rewind_enabled = config.comp_rewind;
    settings.microphone_enabled = config.comp_mic;
    settings.hud_enabled = config.comp_hud_text;
    settings.history_enabled = config.comp_history;
    settings.remove_fillers = config.comp_clean_fillers;
    settings.fix_quotes = config.comp_punctuation;
    settings.protect_code = config.comp_code_protect;
    settings.output_mode = if config.comp_autopaste {
        molvi_core::OutputMode::Paste
    } else {
        molvi_core::OutputMode::ClipboardOnly
    };
    settings.keep_clipboard = config.comp_clipboard;
    settings.live_preview = config.comp_popup_hud;
    settings.use_local_engine = config.use_local_engine;
    if config.use_local_engine {
        settings.local_asr_model = config.local_asr_model;
    }
    settings.save(store)?;

    // Mark onboarding completed
    store.set_setting("first_run_completed", "1")?;
    commit_setup(destination, store)?;
    tracing::info!(
        "Onboarding configuration saved: preset={}, local_engine={}",
        config.preset_idx,
        config.use_local_engine
    );

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_draft_is_on_for_new_presets_and_respects_an_explicit_opt_out() {
        let store = HistoryStore::open_in_memory().unwrap();
        let mut config = OnboardingConfig::default();
        apply_with_credentials(&store, &config, |_, _| Ok(())).unwrap();
        assert!(Settings::load(&store).live_preview);
        config.comp_popup_hud = false;
        apply_with_credentials(&store, &config, |_, _| Ok(())).unwrap();
        assert!(!Settings::load(&store).live_preview);
    }

    #[test]
    fn advanced_setup_preserves_the_displayed_model_across_engine_changes() {
        let store = HistoryStore::open_in_memory().unwrap();
        for model in [
            LocalAsrModel::GigaAmV4,
            LocalAsrModel::MultilingualV2,
            LocalAsrModel::GigaAmV3,
        ] {
            let config = OnboardingConfig {
                local_asr_model: model,
                ..Default::default()
            };
            apply_with_credentials(&store, &config, |_, _| Ok(())).unwrap();
            assert_eq!(Settings::load(&store).local_asr_model, model);
            let cloud = OnboardingConfig {
                use_local_engine: false,
                ..Default::default()
            };
            apply_with_credentials(&store, &cloud, |_, _| Ok(())).unwrap();
            let saved = Settings::load(&store);
            assert!(!saved.use_local_engine);
            assert_eq!(saved.local_asr_model, model);
        }
    }

    #[test]
    fn quick_recording_and_output_are_independent() {
        for activation in 0..=2 {
            for clipboard_only in [false, true] {
                let store = HistoryStore::open_in_memory().unwrap();
                let options = QuickOptions {
                    activation,
                    clipboard_only,
                };
                apply_quick_setup(&store, LocalAsrModel::GigaAmV4, "F8", true, false, options)
                    .unwrap();
                let saved = Settings::load(&store);
                assert_eq!(saved.is_ptt_mode, activation != 1);
                assert_eq!(saved.hotkey_hold_or_toggle, activation == 2);
                assert_eq!(
                    saved.output_mode == molvi_core::OutputMode::ClipboardOnly,
                    clipboard_only
                );
                let reopened = QuickOptions::from_settings(&saved);
                assert_eq!(reopened.activation, activation);
                assert_eq!(reopened.clipboard_only, clipboard_only);
            }
        }
    }

    #[test]
    fn quick_setup_chooses_local_and_reopening_preserves_profile() {
        let store = HistoryStore::open_in_memory().unwrap();
        assert!(apply_quick_setup(
            &store,
            LocalAsrModel::GigaAmV4,
            "Alt+H",
            true,
            false,
            Default::default()
        )
        .is_err());
        assert!(is_first_run(&store));
        apply_quick_setup(
            &store,
            LocalAsrModel::GigaAmV4,
            "F8",
            false,
            true,
            Default::default(),
        )
        .unwrap();
        let mut settings = Settings::load(&store);
        assert_eq!(settings.selected_hotkey, "F8");
        assert!(settings.is_ptt_mode && !settings.hotkey_hold_or_toggle);
        assert_eq!(settings.output_mode, molvi_core::OutputMode::Paste);
        assert!(settings.rnnoise_enabled);
        assert!(!settings.history_enabled);
        assert!(settings.use_local_engine && settings.microphone_enabled);
        assert!(!settings.ai_polish_enabled && !settings.translate_enabled);
        assert_eq!(settings.local_asr_model, LocalAsrModel::GigaAmV4);
        assert!(!is_first_run(&store));
        settings.selected_hotkey = "Ctrl+Win".into();
        settings.use_local_engine = false;
        settings.save(&store).unwrap();
        apply_quick_setup(
            &store,
            LocalAsrModel::GigaAmV3,
            "Right Alt",
            true,
            false,
            Default::default(),
        )
        .unwrap();
        assert_eq!(Settings::load(&store), settings);
    }
    // Unit tests must never access the user's native credential store.
    fn apply_onboarding_config(store: &HistoryStore, config: &OnboardingConfig) -> Result<()> {
        apply_with_credentials(store, config, |_, _| Ok(()))
    }
    #[test]
    fn credential_failure_does_not_change_database_or_complete_wizard() {
        let store = HistoryStore::open_in_memory().unwrap();
        let config = OnboardingConfig {
            groq_key: "synthetic".into(),
            ..Default::default()
        };
        assert!(
            apply_with_credentials(&store, &config, |_, _| anyhow::bail!("test failure")).is_err()
        );
        assert!(is_first_run(&store));
        assert!(store.get_setting("selected_preset").unwrap().is_none());
    }

    #[test]
    fn test_is_first_run_initial() {
        let store = HistoryStore::open_in_memory().unwrap();
        assert!(
            is_first_run(&store),
            "Fresh store must be marked as first run"
        );
    }

    #[test]
    fn test_apply_onboarding_dictation_preset() {
        let store = HistoryStore::open_in_memory().unwrap();
        let cfg = OnboardingConfig {
            preset_idx: 0,
            use_local_engine: true,
            ..Default::default()
        };

        apply_onboarding_config(&store, &cfg).unwrap();

        assert!(
            !is_first_run(&store),
            "Should not be first run after completion"
        );
        assert_eq!(
            store.get_setting("first_run_completed").unwrap(),
            Some("1".into())
        );
        assert_eq!(
            store.get_setting("selected_preset").unwrap(),
            Some("0".into())
        );
        assert_eq!(
            store.get_setting("ai_prompt").unwrap(),
            Some(PROMPT_CLEAN_DICTATION.into())
        );
        assert_eq!(
            store.get_setting("translate_enabled").unwrap(),
            Some("0".into())
        );
        assert_eq!(
            store.get_setting("ai_polish_enabled").unwrap(),
            Some("1".into())
        );
        assert_eq!(
            store.get_setting("use_local_engine").unwrap(),
            Some("1".into())
        );
        assert_eq!(store.get_setting("comp_mic").unwrap(), Some("1".into()));
        assert_eq!(
            store.get_setting("comp_autopaste").unwrap(),
            Some("1".into())
        );
    }

    #[test]
    fn test_apply_onboarding_translator_preset() {
        let store = HistoryStore::open_in_memory().unwrap();
        let cfg = OnboardingConfig {
            preset_idx: 1,
            use_local_engine: false,
            groq_key: "test-groq-key".into(),
            router_key: "test-router-key".into(),
            comp_translation: true,
            comp_hud_text: true,
            ..Default::default()
        };

        apply_onboarding_config(&store, &cfg).unwrap();

        assert!(!is_first_run(&store));
        assert_eq!(
            store.get_setting("selected_preset").unwrap(),
            Some("1".into())
        );
        assert_eq!(
            store.get_setting("ai_prompt").unwrap(),
            Some(PROMPT_TRANSLATOR.into())
        );
        assert_eq!(
            store.get_setting("translate_enabled").unwrap(),
            Some("1".into())
        );
        assert_eq!(
            store.get_setting("comp_hud_text").unwrap(),
            Some("1".into())
        );
    }

    #[test]
    fn test_apply_onboarding_developer_preset() {
        let store = HistoryStore::open_in_memory().unwrap();
        let cfg = OnboardingConfig {
            preset_idx: 2,
            comp_code_protect: true,
            comp_rewind: true,
            ..Default::default()
        };

        apply_onboarding_config(&store, &cfg).unwrap();

        assert!(!is_first_run(&store));
        assert_eq!(
            store.get_setting("selected_preset").unwrap(),
            Some("2".into())
        );
        assert_eq!(
            store.get_setting("ai_prompt").unwrap(),
            Some(PROMPT_DEVELOPER.into())
        );
        assert_eq!(
            store.get_setting("comp_code_protect").unwrap(),
            Some("1".into())
        );
        assert_eq!(store.get_setting("comp_rewind").unwrap(), Some("1".into()));
        assert!(molvi_core::Settings::load(&store).rewind_enabled);
    }

    #[test]
    fn test_apply_onboarding_custom_preset_assembly() {
        let store = HistoryStore::open_in_memory().unwrap();
        let cfg = OnboardingConfig {
            preset_idx: 3, // Custom Builder
            comp_mic: true,
            comp_rewind: true,
            comp_code_protect: true,
            comp_translation: true,
            comp_clean_fillers: true,
            comp_punctuation: true,
            comp_autopaste: false,
            comp_clipboard: true,
            comp_popup_hud: true,
            ..Default::default()
        };

        apply_onboarding_config(&store, &cfg).unwrap();

        assert!(!is_first_run(&store));
        assert_eq!(
            store.get_setting("selected_preset").unwrap(),
            Some("3".into())
        );
        assert_eq!(store.get_setting("comp_rewind").unwrap(), Some("1".into()));
        assert!(molvi_core::Settings::load(&store).rewind_enabled);
        assert_eq!(
            store.get_setting("comp_code_protect").unwrap(),
            Some("1".into())
        );
        assert_eq!(
            store.get_setting("comp_translation").unwrap(),
            Some("1".into())
        );
        assert_eq!(
            store.get_setting("comp_autopaste").unwrap(),
            Some("0".into())
        );
        assert_eq!(
            store.get_setting("comp_popup_hud").unwrap(),
            Some("1".into())
        );

        // Verify generated prompt contains code protect & translation instructions
        let prompt = store.get_setting("ai_prompt").unwrap().unwrap();
        assert!(prompt.contains("camelCase"));
        assert!(prompt.contains("Переведи"));
    }
}
