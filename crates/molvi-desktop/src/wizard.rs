//! First-run and repeat setup. The settings window owns all model downloads.
use crate::{
    apply_settings_to_ui,
    hotkey::{HotkeyConfig, HotkeyManager},
    island, microphone_test, model_controls,
    onboarding::{self, apply_onboarding_config, is_first_run, OnboardingConfig},
    rewind, IslandWindow, SettingsWindow, WizardWindow,
};
#[cfg(windows)]
use crate::{center_window_on_active_monitor_keep_size, find_hwnd_by_title, WIZARD_TITLE};
use molvi_core::{HistoryStore, LocalAsrModel, LocalEngine, Settings};
use slint::ComponentHandle;
use std::{
    cell::RefCell,
    rc::Rc,
    sync::{Arc, Mutex},
};

pub(super) struct Services {
    pub settings_state: Arc<Mutex<Settings>>,
    pub history_store: Arc<HistoryStore>,
    pub local_engine: Arc<Option<LocalEngine>>,
    pub hotkeys: Arc<HotkeyManager>,
    pub mic_test: Arc<microphone_test::MicrophoneTest>,
    pub open_settings: Arc<dyn Fn()>,
    pub window_weak: slint::Weak<IslandWindow>,
    pub island_controller: Rc<RefCell<island::IslandController>>,
    pub rewind_service: rewind::RewindService,
}

pub(super) fn connect(
    wizard_window: &WizardWindow,
    settings_window: &SettingsWindow,
    services: Services,
) -> slint::Timer {
    let Services {
        settings_state,
        history_store,
        local_engine,
        mic_test,
        hotkeys,
        open_settings,
        window_weak,
        island_controller,
        rewind_service,
    } = services;
    connect_examples(wizard_window);
    let wizard_weak = wizard_window.as_weak();
    let settings_weak = settings_window.as_weak();
    let startup_settings = settings_state.lock().unwrap().clone();
    // The global binding is provisional only while the fresh profile is being tried.
    let restore = {
        let hotkeys = hotkeys.clone();
        let state = settings_state.clone();
        let weak = wizard_weak.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                let current = state.lock().unwrap();
                if ui.get_first_setup() {
                    let options = onboarding::QuickOptions::from_settings(&current);
                    ui.set_activation(options.activation);
                    ui.set_clipboard_only(options.clipboard_only);
                    hotkeys.apply_config(HotkeyConfig::settings(&current));
                    ui.set_shortcut(current.selected_hotkey.clone().into());
                }
            }
        }
    };
    wizard_window.on_restore_shortcut(restore.clone());
    wizard_window.on_choose_shortcut({
        let weak = wizard_weak.clone();
        let state = settings_state.clone();
        let hotkeys = hotkeys.clone();
        move |key| {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            if !ui.get_first_setup() || ui.get_is_testing_mic() || ui.get_trial_busy() {
                return;
            }
            let mut preview = state.lock().unwrap().clone();
            if matches!(key.as_str(), "Space" | "Enter") {
                ui.set_mic_status(
                    "Для пробела или Enter добавьте модификатор, например Ctrl.".into(),
                );
                return;
            }
            if let Err(error) =
                molvi_core::key_chord::validate_bindings(&key, &preview.selected_text_hotkey)
            {
                ui.set_mic_status(error.to_string().into());
                return;
            }
            ui.set_mic_status("".into());
            preview.selected_hotkey = key.to_string();
            quick_options(&ui).apply(&mut preview);
            hotkeys.apply_config(HotkeyConfig::settings(&preview));
            ui.set_shortcut(key);
        }
    });
    wizard_window.on_microphone_settings({
        let weak = wizard_weak.clone();
        let mic = mic_test.clone();
        move |privacy| {
            mic.cancel();
            #[cfg(windows)]
            {
                use windows_sys::Win32::UI::Shell::ShellExecuteW;
                let uri: Vec<u16> = if privacy {
                    "ms-settings:privacy-microphone\0"
                } else {
                    "ms-settings:sound\0"
                }
                .encode_utf16()
                .collect();
                let result = unsafe {
                    ShellExecuteW(
                        std::ptr::null_mut(),
                        std::ptr::null(),
                        uri.as_ptr(),
                        std::ptr::null(),
                        std::ptr::null(),
                        1,
                    )
                };
                if result as isize <= 32 {
                    if let Some(ui) = weak.upgrade() {
                        ui.set_mic_status(
                            "Откройте настройки звука и разрешения микрофона в Windows.".into(),
                        );
                    }
                }
            }
        }
    });
    wizard_window.window().on_close_requested({
        let restore = restore.clone();
        let mic_test = mic_test.clone();
        move || {
            mic_test.cancel();
            restore();
            slint::CloseRequestResponse::HideWindow
        }
    });

    settings_window.on_run_wizard({
        let wizard_weak = wizard_weak.clone();
        let settings_state = settings_state.clone();
        let store = history_store.clone();
        let local_engine = local_engine.clone();
        let mic_test = mic_test.clone();
        move || {
            if let Some(ww) = wizard_weak.upgrade() {
                mic_test.cancel();
                ww.invoke_restore_shortcut();
                prepare_quick_wizard(
                    &ww,
                    &settings_state.lock().unwrap(),
                    is_first_run(&store),
                    local_engine.as_ref().as_ref(),
                );
                load_profile(&ww, &store);
                let _ = ww.show();
                slint::Timer::single_shot(std::time::Duration::from_millis(120), move || {
                    #[cfg(target_os = "windows")]
                    center_window_on_active_monitor_keep_size(WIZARD_TITLE);
                });
            }
        }
    });

    {
        prepare_quick_wizard(
            wizard_window,
            &startup_settings,
            is_first_run(&history_store),
            local_engine.as_ref().as_ref(),
        );
        load_profile(wizard_window, &history_store);

        wizard_window.on_open_settings({
            let open_settings = Arc::clone(&open_settings);
            move || {
                open_settings();
            }
        });

        wizard_window.on_leave_microphone({
            let mic_test = mic_test.clone();
            move || mic_test.cancel()
        });
        wizard_window.on_request_model({
            let weak = settings_weak.clone();
            let wizard_weak = wizard_weak.clone();
            move |offline| {
                if let (Some(sw), Some(wizard)) = (weak.upgrade(), wizard_weak.upgrade()) {
                    if sw.get_local_model_downloading() {
                        return;
                    }
                    sw.set_local_asr_model(wizard.get_model_index());
                    sw.invoke_refresh_local_model();
                    if offline {
                        sw.invoke_import_local_model();
                    } else {
                        sw.invoke_download_local_model();
                    }
                    wizard.set_model_busy(sw.get_local_model_downloading());
                }
            }
        });
        wizard_window.on_cancel_model({
            let settings_weak = settings_weak.clone();
            move || {
                if let Some(settings) = settings_weak.upgrade() {
                    settings.invoke_cancel_local_model();
                }
            }
        });
        wizard_window.on_toggle_trial({
            let wizard_weak = wizard_weak.clone();
            let local_engine = local_engine.clone();
            let settings_state = settings_state.clone();
            let mic_test = mic_test.clone();
            move || {
                let Some(wizard) = wizard_weak.upgrade() else {
                    return;
                };
                if wizard.get_is_testing_mic() {
                    let mut settings = settings_state.lock().unwrap().clone();
                    settings.rnnoise_enabled = wizard.get_denoise();
                    let model = LocalAsrModel::from_index(wizard.get_model_index().into());
                    mic_test.stop_trial(
                        local_engine.as_ref().as_ref().map(|e| e.for_model(model)),
                        settings,
                    );
                } else {
                    mic_test.start_trial();
                }
            }
        });
        wizard_window.on_finish_quick_setup({
            let wizard_weak = wizard_weak.clone();
            let island = window_weak.clone();
            let controller = island_controller.clone();
            let settings_weak = settings_weak.clone();
            let settings_state = settings_state.clone();
            let store = history_store.clone();
            let mic_test = mic_test.clone();
            let open_settings = open_settings.clone();
            move |defer_download, notepad| {
                let Some(wizard) = wizard_weak.upgrade() else {
                    return;
                };
                mic_test.cancel();
                let Some(settings) = settings_weak.upgrade() else {
                    return;
                };
                let open_notepad = notepad && !defer_download && wizard.get_first_setup()
                    && !wizard.get_trial_text().is_empty() && is_first_run(&store);
                let finished = finish_quick(
                    &wizard,
                    &settings,
                    &store,
                    defer_download,
                    |saved| {
                        hotkeys.apply_config(HotkeyConfig::settings(&saved));
                        island::apply_settings(&island, &saved, &controller);
                        *settings_state.lock().unwrap() = saved;
                        if let Some(window) = island.upgrade() {
                            window.invoke_refresh_processing(true);
                        }
                    },
                    &*open_settings,
                );
                if finished && open_notepad && !launch_notepad() {
                    open_settings();
                    settings.set_settings_status("Настройки сохранены. Не удалось открыть Блокнот. Откройте любой редактор для диктовки.".into());
                }
            }
        });
        wizard_window.on_preview_sample({
            let weak = wizard_weak.clone();
            move || {
                if let Some(w) = weak.upgrade() {
                    let result = molvi_core::text_rules::TextRules::apply_with(
                        "эээ привет ну это тест",
                        molvi_core::text_rules::TextRuleOptions {
                            clean_fillers: w.get_comp_clean_fillers(),
                            fix_terms: true,
                            balance_quotes: w.get_comp_punctuation(),
                        },
                    );
                    w.set_sample_result(result.into());
                }
            }
        });
        wizard_window.on_toggle_mic_test({
            let mic_test = mic_test.clone();
            move || mic_test.toggle()
        });
        wizard_window.on_close_wizard({
            let mic_test = mic_test.clone();
            let wizard_weak = wizard_weak.clone();
            move || {
                mic_test.cancel();
                restore();
                if let Some(ww) = wizard_weak.upgrade() {
                    let _ = ww.hide();
                }
            }
        });

        let island_window_weak_onboarding = window_weak.clone();
        let island_controller_onboarding = Rc::clone(&island_controller);
        wizard_window.on_finish_wizard({
            let rewind_service = rewind_service.clone();
            let store = Arc::clone(&history_store);
            let wizard_weak = wizard_weak.clone();
            let settings_weak = settings_weak.clone();
            let mic_test = mic_test.clone();
            let settings_state = Arc::clone(&settings_state);
            move |preset_idx,
                  is_local,
                  groq,
                  router,
                  comp_mic,
                  comp_rewind,
                  comp_hud_text,
                  comp_clean_fillers,
                  comp_punctuation,
                  comp_translation,
                  comp_code_protect,
                  comp_autopaste,
                  comp_clipboard,
                  comp_popup_hud,
                  comp_history| {
                mic_test.cancel();

                let Some(wizard) = wizard_weak.upgrade() else {
                    return;
                };
                let cfg = OnboardingConfig {
                    local_asr_model: LocalAsrModel::from_index(wizard.get_model_index().into()),
                    preset_idx,
                    use_local_engine: is_local,
                    groq_key: groq.to_string(),
                    router_key: router.to_string(),
                    comp_mic,
                    comp_rewind,
                    comp_hud_text,
                    comp_clean_fillers,
                    comp_punctuation,
                    comp_translation,
                    comp_code_protect,
                    comp_autopaste,
                    comp_clipboard,
                    comp_popup_hud,
                    comp_history,
                };

                if let Err(e) = apply_onboarding_config(&store, &cfg) {
                    tracing::error!("Failed to save onboarding config: {}", e);
                    if let Some(w) = wizard_weak.upgrade() {
                        w.set_sample_result(format!("Не удалось сохранить настройки: {e}").into());
                        w.set_current_step(6);
                    }
                    return;
                }

                // Onboarding writes the same store keys as the typed Settings contract:
                // reload them once and apply the result everywhere (single source of truth).
                let reloaded = Settings::load(&store);
                *settings_state.lock().unwrap() = reloaded.clone();
                if let Some(window) = island_window_weak_onboarding.upgrade() {
                    window.invoke_refresh_processing(true);
                }
                if let Some(sw) = settings_weak.upgrade() {
                    if !cfg.groq_key.trim().is_empty() {
                        sw.set_groq_key(cfg.groq_key.clone().into());
                    }
                    if !cfg.router_key.trim().is_empty()
                        && reloaded.translation_provider == "RouterAI"
                    {
                        sw.set_router_key(cfg.router_key.clone().into());
                    }
                    apply_settings_to_ui(&sw, &reloaded);
                    island::apply_settings(
                        &island_window_weak_onboarding,
                        &reloaded,
                        &island_controller_onboarding,
                    );
                    rewind_service.configure(&reloaded);
                    tracing::info!(
                        "Onboarding applied: preset={}, local_engine={}, translate={}, polish={}",
                        preset_idx,
                        reloaded.use_local_engine,
                        reloaded.translate_enabled,
                        reloaded.ai_polish_enabled
                    );
                }

                if let Some(ww) = wizard_weak.upgrade() {
                    let _ = ww.hide();
                }
            }
        });
    }

    {
        let timer = slint::Timer::default();
        let wizard = wizard_weak.clone();
        let settings = settings_weak.clone();
        timer.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_millis(250),
            move || {
                if let (Some(w), Some(s)) = (wizard.upgrade(), settings.upgrade()) {
                    if !w.window().is_visible() {
                        return;
                    }
                    let same_model = w.get_model_index() == s.get_local_asr_model();
                    w.set_model_retry(same_model && s.get_model_retry());
                    w.set_model_cancelable(same_model && !s.get_local_model_removing());
                    if !same_model {
                        // This model's readiness was checked when the wizard opened.
                        // A download initiated here always selects it in settings first.
                        w.set_model_busy(s.get_local_model_downloading());
                        w.set_model_progress(0.0);
                        w.set_local_model_status(
                            if s.get_local_model_downloading() {
                                "Дождитесь завершения операции с другой моделью"
                            } else if w.get_local_model_ready() {
                                "Модель установлена"
                            } else {
                                "Модель не установлена"
                            }
                            .into(),
                        );
                    } else {
                        w.set_model_busy(s.get_local_model_downloading());
                        w.set_model_progress(s.get_local_model_progress());
                        w.set_local_model_ready(s.get_local_model_ready());
                        if w.get_quick_setup()
                            && !w.get_local_model_ready()
                            && !w.get_is_testing_mic()
                            && !w.get_trial_busy()
                        {
                            w.set_quick_step(1);
                        }
                        w.set_local_model_status(s.get_local_model_status());
                    }
                }
            },
        );
        timer
    }
}

pub(super) fn connect_examples(wizard: &WizardWindow) {
    use molvi_core::text_rules::{TextRuleOptions, TextRules};
    wizard.on_format_example(|text, clean_fillers, fix_terms, balance_quotes| {
        TextRules::apply_with(
            &text,
            TextRuleOptions {
                clean_fillers,
                fix_terms,
                balance_quotes,
            },
        )
        .into()
    });
}

fn load_profile(wizard_window: &WizardWindow, history_store: &HistoryStore) {
    wizard_window.set_groq_key("".into());
    wizard_window.set_router_key("".into());
    if let Ok(entry) = keyring::Entry::new("molviflow", "groq_api_key") {
        if let Ok(k) = entry.get_password() {
            wizard_window.set_groq_key(k.into());
        }
    }
    if let Ok(entry) = keyring::Entry::new("molviflow", "routerai_api_key") {
        if let Ok(k) = entry.get_password() {
            wizard_window.set_router_key(k.into());
        }
    }

    if let Ok(Some(preset_str)) = history_store.get_setting("selected_preset") {
        if let Ok(p) = preset_str.parse::<i32>() {
            wizard_window.set_selected_preset(p);
        }
    }
}

/// Only an explicit deferral may leave setup without a usable local model.
fn quick_options(ui: &WizardWindow) -> onboarding::QuickOptions {
    onboarding::QuickOptions {
        activation: ui.get_activation(),
        clipboard_only: ui.get_clipboard_only(),
    }
}

/// Reopening the quick flow must never overwrite an existing profile.
fn launch_notepad() -> bool {
    // No transcript, file or command line is passed to the editor.
    let Some(windows) = std::env::var_os("SystemRoot") else {
        return false;
    };
    std::process::Command::new(
        std::path::PathBuf::from(windows)
            .join("System32")
            .join("notepad.exe"),
    )
    .spawn()
    .is_ok()
}

pub(super) fn finish_quick(
    wizard: &WizardWindow,
    settings: &SettingsWindow,
    store: &HistoryStore,
    defer_download: bool,
    apply_saved: impl FnOnce(Settings),
    open_settings: &dyn Fn(),
) -> bool {
    let allowed = if defer_download {
        wizard.get_quick_step() == 1
    } else {
        wizard.get_quick_step() == 2 && wizard.get_local_model_ready()
    };
    if wizard.get_trial_busy() || wizard.get_is_testing_mic() || wizard.get_model_busy() {
        return false;
    }
    if !allowed {
        wizard.set_quick_step(1);
        return false;
    }
    if is_first_run(store) {
        let model = LocalAsrModel::from_index(wizard.get_model_index().into());
        if let Err(err) = onboarding::apply_quick_setup(
            store,
            model,
            &wizard.get_shortcut(),
            wizard.get_keep_history(),
            wizard.get_denoise(),
            quick_options(wizard),
        ) {
            wizard.set_trial_status(format!("Не удалось сохранить настройки: {err}").into());
            return false;
        }
        let saved = Settings::load(store);
        apply_settings_to_ui(settings, &saved);
        apply_saved(saved);
    }
    let _ = wizard.hide();
    if defer_download {
        settings.invoke_navigate(1);
        settings.invoke_refresh_local_model();
        open_settings();
    }
    true
}

pub(super) fn prepare_quick_wizard(
    wizard: &WizardWindow,
    settings: &Settings,
    first: bool,
    engine: Option<&LocalEngine>,
) {
    let model = if first {
        LocalAsrModel::GigaAmV4
    } else {
        settings.local_asr_model
    };
    let local_available = cfg!(feature = "local-ai") && engine.is_some();
    let ready = local_available && engine.is_some_and(|e| e.for_model(model).is_installed());
    wizard.set_model_size_mb(model_controls::model_size_mb(model));
    wizard.set_local_model_ready(ready);
    wizard.set_local_model_status(
        if ready {
            "Модель установлена"
        } else {
            "Модель не установлена"
        }
        .into(),
    );
    wizard.set_model_busy(false);
    wizard.set_model_progress(0.0);
    wizard.set_advanced_setup(false);
    wizard.set_use_local_engine(local_available && (first || settings.use_local_engine));
    wizard.set_examples_open(false);
    wizard.set_example_index(0);
    wizard.set_example_fillers(true);
    wizard.set_example_terms(true);
    wizard.set_example_quotes(true);
    wizard.set_quick_available(local_available);
    wizard.invoke_start_quick_setup();
    wizard.set_mic_status("".into());
    wizard.set_current_step(0);
    wizard.set_first_setup(first);
    wizard.set_mic_device("".into());
    wizard.set_keep_history(settings.history_enabled);
    wizard.set_comp_rewind(settings.rewind_enabled);
    wizard.set_denoise(settings.rnnoise_enabled);
    wizard.set_history_label(if settings.retention_days == 0 {
        "Хранить историю диктовок без ограничения срока".into()
    } else {
        format!(
            "Хранить историю диктовок на этом ПК · {} дн.",
            settings.retention_days
        )
        .into()
    });
    wizard.set_model_retry(false);
    wizard.set_model_languages(
        match model {
            LocalAsrModel::GigaAmV3 => "Русский",
            LocalAsrModel::GigaAmV4 | LocalAsrModel::V4Rnnt | LocalAsrModel::V4Fp32 => {
                "Русский и английский"
            }
            LocalAsrModel::MultilingualV2 => "21 язык",
        }
        .into(),
    );
    wizard.set_trial_status("".into());
    wizard.set_trial_text("".into());
    wizard.set_trial_reference(crate::microphone_test::TRIAL_PHRASE.into());
    wizard.set_model_name(model.label().into());
    wizard.set_model_index(model.index() as i32);
    wizard.set_hud_shortcut(settings.selected_text_hotkey.clone().into());
    wizard.set_shortcut(settings.selected_hotkey.clone().into());
    let options = onboarding::QuickOptions::from_settings(settings);
    wizard.set_activation(options.activation);
    wizard.set_clipboard_only(options.clipboard_only);
}

pub(super) fn quick_wizard_focused(wizard: &WizardWindow) -> bool {
    #[cfg(windows)]
    let focused = unsafe {
        let hwnd = find_hwnd_by_title(WIZARD_TITLE);
        !hwnd.is_null()
            && hwnd == windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow()
    };
    #[cfg(not(windows))]
    let focused = false;
    focused && wizard.get_quick_setup() && wizard.window().is_visible()
}
