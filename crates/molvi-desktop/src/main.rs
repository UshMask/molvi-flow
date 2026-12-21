#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Molviflow Desktop Application Entrypoint
//! Architecture: Rust + Slint + SQLite (WAL) + Low-Level Win32 Hook + Tray + Audio Sound Cues

use anyhow::Result;
use molvi_core::{
    local_asr_language_index, AudioLevelState, HistoryStore, HudAction, LocalAsrModel, LocalDevice,
    LocalEngine, OutputMode, Settings, TranslationBackend, LOCAL_ASR_LANGUAGES,
};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

mod application;
mod autostart;
mod captions;
mod context;
mod context_settings;
mod coordinator;
mod diagnostics;
mod dictionary;
mod history;
mod live_preview;
mod microphone_test;
mod model_controls;
mod processing_setup;
mod quick_history;
mod recording;
mod speech;
mod styles;
mod text_models;
mod window_context;
use molvi_core::capture::CaptureService;
mod scenarios;
use molvi_core::session::{SessionCoordinator, SessionTicket};
use molvi_core::target::{TargetHistory, TargetWindow};
mod hotkey;
mod hud;
mod island;
mod ocr;
mod onboarding;
mod phone;
mod recovery;
mod retention;
mod rewind;
mod sound;
mod tray;
#[cfg(test)]
mod ui_tests;
mod updates;
mod wake;
mod windows_commands;
mod wizard;
use hotkey::{HotkeyAction, HotkeyConfig, HotkeyManager};
use onboarding::is_first_run;
use tray::SystemTray;

slint::include_modules!();

const ISLAND_TITLE: &str = "Molviflow Island";
const PREVIEW_TITLE: &str = "Molviflow Preview";
const WIZARD_TITLE: &str = "Настройка — Molvi Flow";
const HUD_TITLE: &str = "Molviflow HUD";
const SETTINGS_TITLE: &str = "Настройки — Molvi Flow";
const HISTORY_TITLE: &str = "История диктовок и переводов — Molvi Flow";

fn interface_motion_enabled() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION,
        };
        let mut enabled = 1i32;
        // SPI_GETCLIENTAREAANIMATION writes one Win32 BOOL into the supplied buffer.
        unsafe {
            SystemParametersInfoW(
                SPI_GETCLIENTAREAANIMATION,
                0,
                (&mut enabled as *mut i32).cast(),
                0,
            );
        }
        enabled != 0
    }
    #[cfg(not(windows))]
    {
        true
    }
}

fn log_startup(msg: &str) {
    if let Ok(app_data) = std::env::var("APPDATA") {
        let p = std::path::PathBuf::from(app_data)
            .join("Molviflow")
            .join("startup.log");
        let result = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(p)
            .and_then(|mut f| {
                use std::io::Write;
                writeln!(f, "{}", msg)
            });
        if let Err(error) = result {
            if msg.starts_with("Keyboard ready=") && std::env::args().any(|a| a == "--input-status")
            {
                eprintln!("Startup log write failed: {error}");
            }
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).is_some_and(|a| a == "--context-helper") {
        return window_context::helper(&args);
    }
    std::panic::set_hook(Box::new(|info| {
        log_startup(&format!("PANIC: {}", info));
        eprintln!("PANIC: {}", info);
    }));

    log_startup("1. main() started");
    // 1. Initialize logging
    tracing_subscriber::fmt::init();
    tracing::info!("Initializing Molviflow Desktop (Rust + Slint + SQLite + Tray)...");

    if std::env::args().any(|a| a == "--runtime-demo" || a == "--external-output-demo") {
        return diagnostics::run();
    }

    if std::env::args().any(|a| a == "--settings-demo") {
        let settings = SettingsWindow::new()?;
        apply_settings_to_ui(&settings, &Settings::default());
        settings.set_active_tab(6);
        settings.set_settings_status(
            "Просмотр интерфейса · настройки и аудиоустройства не подключены".into(),
        );
        settings.run()?;
        return Ok(());
    }

    #[cfg(all(windows, debug_assertions))]
    if args.iter().any(|a| a == "--quick-history-check") {
        return quick_history::native_check();
    }

    if args.iter().any(|a| a == "--dictation-overlay-demo") {
        return island::run_preview_demo(args.iter().any(|a| a == "--auto-close"));
    }

    // Isolated UI verification never opens the user's database or starts global services.
    if std::env::args().any(|a| a == "--scenarios-demo") {
        let store = Arc::new(HistoryStore::open_in_memory()?);
        let state = Arc::new(Mutex::new(Settings::default()));
        let settings = SettingsWindow::new()?;
        let scenarios = ScenariosWindow::new()?;
        scenarios::connect(&scenarios, &settings, store, state, None);
        settings.invoke_open_scenarios();
        return Ok(slint::run_event_loop()?);
    }
    if std::env::args().any(|a| a == "--ui-smoke") {
        let _ = (
            IslandWindow::new()?,
            ProcessingSetupWindow::new()?,
            PreviewWindow::new()?,
            HistoryWindow::new()?,
            SettingsWindow::new()?,
            WizardWindow::new()?,
            HudWindow::new()?,
            ScenariosWindow::new()?,
            DiagnosticsWindow::new()?,
            DictionaryWindow::new()?,
            ContextWindow::new()?,
            SpeechWindow::new()?,
            CaptionsWindow::new()?,
        );
        println!("All Slint windows instantiated");
        return Ok(());
    }

    // 2. Open SQLite persistent storage
    let history_store = Arc::new(HistoryStore::open()?);
    log_startup("2. HistoryStore opened");

    // 2.0 Typed settings (P0-1): single source of truth for the whole app.
    let settings_state = Arc::new(Mutex::new(Settings::load(&history_store)));
    let startup_settings = settings_state.lock().unwrap().clone();
    log_startup(&format!(
        "Settings loaded: local_engine={}, wake_word={}:{}, rules(fillers={}, quotes={}, terms={}), output={:?}, retention={}d",
        startup_settings.use_local_engine,
        startup_settings.wake_word_enabled,
        startup_settings.wake_word_keyword,
        startup_settings.remove_fillers,
        startup_settings.fix_quotes,
        startup_settings.fix_terms_by_rules,
        startup_settings.output_mode,
        startup_settings.retention_days
    ));

    // 2.0.2 Apply the history retention policy (0 = keep forever).
    match history_store.purge_older_than(startup_settings.retention_days) {
        Ok(0) => {}
        Ok(purged) => tracing::info!(
            "History retention: purged {} record(s) older than {} day(s)",
            purged,
            startup_settings.retention_days
        ),
        Err(err) => tracing::warn!("History retention purge failed: {err}"),
    }

    // 2.2 Global hotkeys: mode/double-tap/primary key come from typed settings.
    let sessions = SessionCoordinator::default();
    let hotkey_config = HotkeyConfig::settings(&startup_settings);
    let (hotkey_manager, mut hotkey_rx) = HotkeyManager::start(hotkey_config, sessions.clone());
    let hotkey_manager = Arc::new(hotkey_manager);
    let input_status = format!(
        "Keyboard ready={} ctrl_win={} island_idle={}",
        hotkey_manager.is_installed(),
        molvi_core::key_chord::CTRL_WIN
            .matches(hotkey_config.primary_vk, hotkey_config.primary_modifiers),
        startup_settings.show_island,
    );
    log_startup(&input_status);
    if args.iter().any(|a| a == "--input-status") {
        eprintln!("{input_status}");
    }

    // 2.1 Initialize local GigaAM recognition.
    let local_engine = match LocalEngine::new() {
        Ok(engine) => {
            tracing::info!(
                "LocalEngine initialized (model installed: {})",
                engine
                    .for_model(startup_settings.local_asr_model)
                    .is_installed()
            );
            Arc::new(Some(engine))
        }
        Err(err) => {
            tracing::warn!("LocalEngine failed to initialize: {}", err);
            Arc::new(None)
        }
    };

    live_preview::preload(&local_engine, &startup_settings);
    // 3. Instantiate UI Windows
    let target_history = Arc::new(Mutex::new(TargetHistory::default()));
    let initial_target = target_history
        .lock()
        .unwrap()
        .observe(TargetWindow::current());
    let target_timer = slint::Timer::default();
    {
        let history = target_history.clone();
        target_timer.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_millis(40),
            move || {
                history.lock().unwrap().observe(TargetWindow::current());
            },
        );
    }
    let window = IslandWindow::new()?;
    let processing_setup = ProcessingSetupWindow::new()?;
    let motion = interface_motion_enabled();
    window.set_motion(motion);
    let window_weak = window.as_weak();

    let preview_window = PreviewWindow::new()?;
    island::connect_preview(&window, &preview_window);
    let preview_weak = preview_window.as_weak();

    let history_window = HistoryWindow::new()?;
    let history_weak = history_window.as_weak();

    let settings_window = SettingsWindow::new()?;
    settings_window.set_app_version(env!("CARGO_PKG_VERSION").into());
    #[cfg(windows)]
    {
        let weak = settings_window.as_weak();
        settings_window.on_open_releases(move || {
            use windows_sys::Win32::UI::Shell::ShellExecuteW;
            const URL: &str = concat!(env!("CARGO_PKG_REPOSITORY"), "/releases");
            let uri: Vec<u16> = URL.encode_utf16().chain([0]).collect();
            // Only the project's build-time HTTPS URL goes to the Windows handler.
            let opened = URL.starts_with("https://github.com/")
                && unsafe {
                    ShellExecuteW(
                        std::ptr::null_mut(),
                        std::ptr::null(),
                        uri.as_ptr(),
                        std::ptr::null(),
                        std::ptr::null(),
                        1,
                    ) as isize
                } > 32;
            if !opened {
                if let Some(ui) = weak.upgrade() {
                    ui.set_settings_status(format!("Откройте в браузере {URL}").into());
                }
            }
        });
    }
    let settings_weak = settings_window.as_weak();
    phone::connect(
        &settings_window,
        settings_state.clone(),
        history_store.clone(),
        local_engine.clone(),
    );
    settings_window.window().on_close_requested({
        let weak = settings_weak.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                if !ui.invoke_allow_leave() {
                    return slint::CloseRequestResponse::KeepWindowShown;
                }
                ui.set_phone_received("".into());
            }
            slint::CloseRequestResponse::HideWindow
        }
    });
    let _dashboard = recovery::connect(
        &settings_window,
        &history_window,
        &window,
        settings_state.clone(),
        history_store.clone(),
        target_history.clone(),
        sessions.clone(),
    );
    let context_window = ContextWindow::new()?;
    context_settings::connect(
        &context_window,
        &settings_window,
        settings_state.clone(),
        history_store.clone(),
    );
    let dictionary_window = DictionaryWindow::new()?;
    dictionary::connect(&dictionary_window, &settings_window, history_store.clone());
    let scenarios_window = ScenariosWindow::new()?;
    scenarios::connect(
        &scenarios_window,
        &settings_window,
        history_store.clone(),
        settings_state.clone(),
        Some(&window),
    );

    let wizard_window = WizardWindow::new()?;
    wizard_window.set_motion(motion);
    let wizard_weak = wizard_window.as_weak();

    let hud_window = HudWindow::new()?;
    hud_window.set_motion(motion);
    log_startup("3. Windows instantiated (including WizardWindow and HudWindow)");

    // 3.1 Floating-island runtime: live drag, 90° rotation around the microphone
    // and edge docking. All state is owned here and driven from the island timer.
    let island_controller = Rc::new(RefCell::new(island::IslandController::new()));

    // 3.2 Apply island appearance (scale / theme / opacity / visibility) from the
    // typed settings before the island is positioned for the first time.
    island::apply_settings(&window_weak, &startup_settings, &island_controller);
    initial_target.restore_from_own_ui();

    // 4. Audio Recorder & Reactive Audio State
    let level_state = AudioLevelState::new();
    let capture = CaptureService::new(level_state.clone())?;
    let rewind_service = rewind::RewindService::new()?;
    rewind_service.configure(&startup_settings);
    let speech_window = SpeechWindow::new()?;
    speech::connect(
        &speech_window,
        &settings_window,
        settings_state.clone(),
        history_store.clone(),
    );
    hud_window.on_speak_result({
        let hud = hud_window.as_weak();
        let speech = speech_window.as_weak();
        let settings = settings_state.clone();
        move || {
            if let (Some(hud), Some(speech)) = (hud.upgrade(), speech.upgrade()) {
                if !speech.get_busy() {
                    let settings = settings.lock().unwrap();
                    speech.set_text(hud.get_final_result());
                    speech.set_executable(settings.tts_piper_exe.clone().into());
                    speech.set_model(settings.tts_piper_model.clone().into());
                    let _ = speech.show();
                    speech.invoke_speak();
                }
            }
        }
    });
    let captions_window = CaptionsWindow::new()?;
    captions::connect(
        &captions_window,
        &settings_window,
        rewind_service.capture(),
        local_engine.clone(),
        settings_state.clone(),
        history_store.clone(),
    );
    // Slint globals belong to individual top-level windows. Keep only weak
    // references so a settings callback cannot keep its own window alive.
    let apply_theme = {
        let settings_window = settings_window.as_weak();
        let history_window = history_window.as_weak();
        let wizard_window = wizard_window.as_weak();
        let hud_window = hud_window.as_weak();
        let context_window = context_window.as_weak();
        let dictionary_window = dictionary_window.as_weak();
        let scenarios_window = scenarios_window.as_weak();
        let speech_window = speech_window.as_weak();
        let captions_window = captions_window.as_weak();
        let processing_setup = processing_setup.as_weak();
        let window = window.as_weak();
        let preview_window = preview_window.as_weak();
        move |settings: &Settings| {
            let light = island::island_is_light(settings.island_theme);
            macro_rules! paint {
                ($($window:ident),+) => {
                    $(if let Some(ui) = $window.upgrade() {
                        ui.global::<SettingsColors>().invoke_apply_theme(light);
                    })+
                };
            }
            paint!(
                settings_window,
                history_window,
                wizard_window,
                hud_window,
                context_window,
                dictionary_window,
                scenarios_window,
                speech_window,
                captions_window,
                processing_setup,
                window,
                preview_window
            );
        }
    };
    apply_theme(&startup_settings);
    let mic_test = microphone_test::MicrophoneTest::new(
        capture.clone(),
        level_state.clone(),
        wizard_weak.clone(),
    );
    // 4.1 Wake Word (openWakeWord KWS cascade) runtime plumbing
    let (wake_tx, wake_rx) = tokio::sync::mpsc::unbounded_channel::<wake::WakeEvent>();
    let wake_service = Arc::new(wake::WakeWordService::new(wake_tx, capture.clone()));

    // 5. Settings Window Callbacks & Initial Values
    {
        let store = Arc::clone(&history_store);
        let settings_weak_clone = settings_weak.clone();

        // Load API keys
        if let Ok(entry) = keyring::Entry::new("molviflow", "groq_api_key") {
            if let Ok(k) = entry.get_password() {
                settings_window.set_groq_key(k.into());
            }
        }
        if startup_settings.translation_provider != "Custom" {
            if let Ok(entry) = keyring::Entry::new(
                "molviflow",
                coordinator::translation_credential_name(&startup_settings.translation_provider),
            ) {
                if let Ok(k) = entry.get_password() {
                    settings_window.set_router_key(k.into());
                }
            }
        }

        // Apply every typed setting to the Slint properties (single mapping table).
        apply_settings_to_ui(&settings_window, &startup_settings);
        updates::connect(&settings_window, settings_state.clone(), sessions.clone());
        styles::connect(&settings_window);
        text_models::connect(&settings_window, settings_state.clone());

        // Wake Word models status (probed from disk, independent of the settings load).
        let (wake_ready, wake_keywords, wake_status) = wake::probe_models();
        let wake_keyword = if wake_keywords
            .iter()
            .any(|k| k == &startup_settings.wake_word_keyword)
        {
            startup_settings.wake_word_keyword.clone()
        } else {
            wake_keywords
                .first()
                .cloned()
                .unwrap_or_else(|| "hey_jarvis".to_string())
        };
        settings_window.set_wake_word_models_ready(wake_ready);
        settings_window.set_wake_word_status(wake_status.into());
        settings_window.set_wake_word_keyword(wake_keyword.into());
        let wake_service_settings = Arc::clone(&wake_service);
        let local_engine_settings = Arc::clone(&local_engine);
        let settings_state_for_save = Arc::clone(&settings_state);
        let settings_state_for_reset = Arc::clone(&settings_state);

        settings_window.on_save_all_settings({
            let preload_engine = local_engine.clone();
            let history = history_weak.clone();
            let rewind_service = rewind_service.clone();
            let store = Arc::clone(&store);
            let settings_weak = settings_weak_clone.clone();
            let wake_service = Arc::clone(&wake_service_settings);
            let settings_state = Arc::clone(&settings_state_for_save);
            let hotkey_manager = Arc::clone(&hotkey_manager);
            let island_window_weak = window_weak.clone();
            let apply_theme = apply_theme.clone();
            let island_controller_save = Rc::clone(&island_controller);
            move || {
                let Some(sw) = settings_weak.upgrade() else {
                    return;
                };

                if let Err(error) = molvi_core::key_chord::validate_bindings(
                    &sw.get_selected_hotkey(),
                    &sw.get_selected_text_hotkey(),
                ) {
                    sw.set_settings_status(error.to_string().into());
                    return;
                }
                let mut settings = settings_state.lock().unwrap().clone();
                match styles::read(&sw) {
                    Ok(styles) => settings.dictation_styles = styles,
                    Err(message) => {
                        sw.invoke_navigate(3);
                        sw.set_settings_status(message.into());
                        return;
                    }
                }
                if let Err(e) = text_models::read_translation(&sw, &mut settings) {
                    sw.set_translate_options(true);
                    sw.invoke_navigate(2);
                    sw.set_settings_status(format!("Перевод — {e}").into());
                    return;
                }
                let editing_key = match text_models::read_editing(&sw, &mut settings) {
                    Ok(key) => key,
                    Err(e) => {
                        sw.set_edit_options(true);
                        sw.invoke_navigate(3);
                        sw.set_settings_status(format!("Редактирование — {e}").into());
                        return;
                    }
                };
                let channel = sw.get_update_channel();
                let key = sw.get_update_public_key();
                if sw.get_auto_update_enabled() || !channel.trim().is_empty() || !key.trim().is_empty() {
                    if let Err(e) = updates::validate(channel.trim(), key.trim()) {
                        sw.set_settings_status(e.to_string().into());
                        return;
                    }
                    let changed = settings_state.lock().unwrap().update_public_key != key.trim();
                    if changed && !key.trim().is_empty() && !retention::confirm(&format!("Доверять этому ключу издателя для установки программ? Сверьте его с издателем.\n\n{}",key.trim())) {
                        sw.set_settings_status("Изменение ключа отменено".into());
                        return;
                    }
                }
                let old_days = settings_state.lock().unwrap().retention_days;
                if sw.get_retention_days().trim().parse::<u32>().ok() != Some(old_days)
                    && history
                        .upgrade()
                        .is_some_and(|hw| hw.get_editing() || hw.get_processing())
                {
                    sw.set_settings_status(
                        "Завершите редактирование в истории перед изменением срока хранения".into(),
                    );
                    return;
                }
                let retention_days =
                    match retention::validate(&store, &sw.get_retention_days(), old_days) {
                        Ok(days) => days,
                        Err(error) => {
                            sw.set_settings_status(error.to_string().into());
                            return;
                        }
                    };
                // 1. API keys are stored in the Windows DPAPI keyring, never in SQLite.
                let groq = sw.get_groq_key().to_string();
                let router = sw.get_router_key().to_string();
                for (purpose, url, key) in [
                    ("stt", sw.get_stt_url(), sw.get_custom_stt_key()),
                    ("translation-local", sw.get_translation_server_url(), sw.get_translation_server_key()),
                    ("llm", settings.llm_url.as_str().into(), editing_key),
                ] {
                    if url.trim().is_empty()
                        || (purpose == "llm" && settings.local_llm_enabled)
                        || (purpose == "translation-local" && settings.translation_backend != TranslationBackend::Local)
                    {
                        continue;
                    }
                    let endpoint = match molvi_core::provider::Endpoint::parse(&url) {
                        Ok(endpoint) => endpoint,
                        Err(error) => {
                            sw.set_settings_status(format!("{purpose}: {error}").into());
                            return;
                        }
                    };
                    if !key.trim().is_empty() {
                        if let Err(error) =
                            keyring::Entry::new("molviflow", &endpoint.credential_name(purpose))
                                .and_then(|entry| entry.set_password(&key))
                        {
                            sw.set_settings_status(
                                format!("Не удалось сохранить ключ {purpose}: {error}").into(),
                            );
                            return;
                        }
                    }
                }
                if let Err(error) = keyring::Entry::new("molviflow", "groq_api_key")
                    .and_then(|entry| entry.set_password(&groq))
                {
                    sw.set_settings_status(
                        format!("Не удалось сохранить ключ Groq: {error}").into(),
                    );
                    return;
                }
                if settings.translation_backend == TranslationBackend::Cloud {
                    if sw.get_translation_provider().as_str() == "Custom" {
                        let saved = (|| -> Result<()> {
                            let endpoint = molvi_core::provider::Endpoint::parse(
                                sw.get_translation_url().as_str(),
                            )?;
                            if !router.trim().is_empty() {
                                keyring::Entry::new(
                                    "molviflow",
                                    &endpoint.credential_name("translation"),
                                )?
                                .set_password(&router)?;
                            }
                            Ok(())
                        })();
                        if let Err(error) = saved {
                            sw.set_settings_status(error.to_string().into());
                            return;
                        }
                    } else if sw.get_translation_provider().as_str() != "Groq" && !router.trim().is_empty() {
                        if let Err(error) = keyring::Entry::new(
                            "molviflow",
                            coordinator::translation_credential_name(
                                sw.get_translation_provider().as_str(),
                            ),
                        )
                        .and_then(|entry| entry.set_password(&router))
                        {
                            sw.set_settings_status(
                                format!("Не удалось сохранить ключ перевода: {error}").into(),
                            );
                            return;
                        }
                    }
                }
                // 2. Collect the remaining settings and persist atomically.
                settings.is_ptt_mode = sw.get_hotkey_activation() != 1;
                settings.hotkey_hold_or_toggle = sw.get_hotkey_activation() == 2;
                settings.selected_hotkey = sw.get_selected_hotkey().to_string();
                settings.double_tap_toggle = sw.get_double_tap_toggle();
                settings.output_mode = if sw.get_output_mode() == 1 {
                    OutputMode::ClipboardOnly
                } else {
                    OutputMode::Paste
                };
                settings.keep_clipboard = sw.get_keep_clipboard();
                settings.rewind_enabled = sw.get_rewind_enabled();
                settings.rewind_seconds = sw.get_rewind_seconds().clamp(5, 120) as u16;
                settings.wake_word_enabled = sw.get_wake_word_enabled();
                settings.wake_word_keyword =
                    Settings::validate_wake_keyword(&sw.get_wake_word_keyword());
                settings.use_local_engine = sw.get_use_local_engine();
                settings.local_asr_model =
                    LocalAsrModel::from_index(sw.get_local_asr_model().into());
                settings.local_asr_language = LOCAL_ASR_LANGUAGES
                    .get(sw.get_local_asr_language() as usize)
                    .unwrap_or(&LOCAL_ASR_LANGUAGES[0])
                    .0
                    .into();
                settings.local_device = match sw.get_local_device() {
                    1 => LocalDevice::DirectMl,
                    2 => LocalDevice::Cpu,
                    _ => LocalDevice::Auto,
                };
                settings.stt_model = sw.get_stt_model().to_string();
                settings.stt_lang = sw.get_stt_lang().to_string();
                settings.translate_enabled = sw.get_translate_enabled();
                settings.ai_polish_enabled = sw.get_ai_polish_enabled();
                settings.pipeline_order = sw.get_pipeline_order().clamp(0, 1) as u8;
                settings.remove_fillers = sw.get_remove_fillers();
                settings.fix_quotes = sw.get_fix_quotes();
                settings.ai_prompt = sw.get_ai_prompt().to_string();
                settings.selected_text_hotkey = sw.get_selected_text_hotkey().to_string();
                settings.vocabulary_text = sw.get_vocabulary_text().to_string();
                settings.fix_terms_by_rules = sw.get_fix_terms_by_rules();
                settings.pass_vocab_to_llm = sw.get_pass_vocab_to_llm();
                settings.capture_edges=sw.get_capture_edges();
                settings.ctc_beam = sw.get_ctc_beam();
                settings.kenlm_enabled = sw.get_kenlm_enabled();
                settings.kenlm_path = sw.get_kenlm_path().trim().to_owned();
                settings.rnnoise_enabled = sw.get_rnnoise_enabled();
                settings.smart_formatting = sw.get_smart_formatting();
                settings.windows_commands_enabled = sw.get_windows_commands_enabled();
                settings.auto_update_enabled = sw.get_auto_update_enabled();
                settings.update_channel = sw.get_update_channel().trim().to_string();
                settings.update_public_key = sw.get_update_public_key().trim().to_string();
                settings.voice_commands_enabled = sw.get_voice_commands_enabled();
                settings.hud_anchor = sw.get_hud_anchor() as u8;
                settings.hud_opacity = sw.get_hud_opacity() as u8;
                settings.autostart = sw.get_autostart();
                settings.show_island = sw.get_show_island();
                settings.pin_island = sw.get_pin_island();
                settings.collapse_island = sw.get_collapse_island();
                settings.compact_island = sw.get_compact_island();
                settings.island_theme = if sw.get_theme_index() == 1 { 2 } else { 1 };
                settings.island_scale = sw.get_island_scale().clamp(75, 200) as u16;
                settings.island_opacity = sw.get_island_opacity().clamp(0, 70) as u8;
                settings.live_preview = sw.get_live_preview();
                settings.preview_timeout = sw.get_preview_timeout().clamp(-1, 60);
                settings.stt_url = sw.get_stt_url().to_string();
                settings.microphone_enabled = sw.get_microphone_enabled();
                settings.hud_enabled = sw.get_hud_enabled();
                settings.protect_code = sw.get_protect_code();
                settings.history_enabled = sw.get_history_enabled();
                settings.history_hover = sw.get_history_hover();
                settings.retention_days = retention_days;
                settings.use_system_proxy = sw.get_use_system_proxy();
                settings.validate();

                #[cfg(feature = "local-ai")]
                if settings.use_local_engine && settings.ctc_beam && settings.kenlm_enabled
                    && matches!(settings.local_asr_model, LocalAsrModel::GigaAmV4 | LocalAsrModel::V4Fp32)
                    && !molvi_core::speech_quality::model_path(&settings.kenlm_path).is_ok_and(|p|p.is_file())
                {
                    sw.set_advanced_asr(true);
                    sw.invoke_navigate(1);
                    sw.set_settings_status("Укажите полный путь к локальному файлу KenLM или положите ru.arpa рядом с программой.".into());
                    return;
                }
                if settings.autostart != settings_state.lock().unwrap().autostart {
                    if let Err(err) = autostart::apply(settings.autostart) {
                        sw.set_settings_status(format!("{err}").into());
                        return;
                    }
                }
                if let Err(err) = settings.save(&store) {
                    if settings.autostart != settings_state.lock().unwrap().autostart {
                        let _ = autostart::apply(settings_state.lock().unwrap().autostart);
                    }
                    tracing::error!("Failed to save settings: {err}");
                    sw.set_settings_status(
                        format!("⚠️ Не удалось сохранить настройки: {err}").into(),
                    );
                    return;
                }
                *settings_state.lock().unwrap() = settings.clone();
                if let Some(hw) = history.upgrade() {
                    hw.set_history_enabled(settings.history_enabled);
                }
                live_preview::preload(&preload_engine, &settings);
                apply_settings_to_ui(&sw, &settings);
                island::apply_settings(&island_window_weak, &settings, &island_controller_save);
                apply_theme(&settings);
                if let Some(window) = island_window_weak.upgrade() {
                    window.invoke_refresh_processing(true);
                }

                // 3. Apply runtime-affecting settings immediately (no restart needed).
                hotkey_manager.apply_config(HotkeyConfig::settings(&settings));
                let mut status = "Настройки сохранены".to_string();
                if old_days != retention_days {
                    match store.purge_older_than(retention_days) {
                        Ok(0) => (),
                        Ok(n) => {
                            status.push_str(&format!(". Удалено записей — {n}"));
                            if let Some(hw) = history.upgrade() {
                                history::refresh(&hw, &store);
                            }
                        }
                        Err(err) => status.push_str(&format!(". Ошибка очистки — {err}")),
                    }
                }

                if !settings.history_enabled || !settings.use_local_engine || !settings.microphone_enabled {
                    store.trial_start(false);
                }
                rewind_service.configure(&settings);

                // 4. Wake Word service: start/stop immediately.
                let (ready, _, missing_status) = wake::probe_models();
                sw.set_wake_word_models_ready(ready);
                let keyword = settings.wake_word_keyword.clone();
                if settings.wake_word_enabled && settings.microphone_enabled && ready {
                    let config = wake::config_for_keyword(&keyword);
                    match wake_service.start(config,settings.capture_edges) {
                        Ok(()) => sw.set_wake_word_status(wake_service.status().into()),
                        Err(err) => sw.set_wake_word_status(format!("⚠️ {err}").into()),
                    }
                } else {
                    wake_service.stop();
                    if !ready {
                        sw.set_wake_word_status(missing_status.into());
                    } else {
                        sw.set_wake_word_status("Wake Word выключен".into());
                    }
                }

                sw.set_settings_status(status.into());
                tracing::info!("Settings saved atomically to SQLite and Windows DPAPI");
            }
        });

        settings_window.on_reset_settings({
            let history = history_weak.clone();
            let rewind_service = rewind_service.clone();
            let settings_weak = settings_weak_clone.clone();
            let store = Arc::clone(&store);
            let wake_service = Arc::clone(&wake_service_settings);
            let settings_state = Arc::clone(&settings_state_for_reset);
            let hotkey_manager = Arc::clone(&hotkey_manager);
            let island_window_weak = window_weak.clone();
            let apply_theme = apply_theme.clone();
            let island_controller_reset = Rc::clone(&island_controller);
            move || {
                let Some(sw) = settings_weak.upgrade() else {
                    return;
                };
                if !retention::confirm("Сбросить настройки? Диктовка станет локальной без обработки ИИ. Срок хранения и разрешение на сохранение истории останутся прежними.") { return; }
                let defaults = {
                    let old = settings_state.lock().unwrap();
                    Settings { retention_days: old.retention_days, history_enabled: old.history_enabled,
                        use_local_engine:true, local_asr_model:old.local_asr_model, ai_polish_enabled:false,
                        microphone_enabled:old.microphone_enabled, ..Settings::default() }
                };
                if settings_state.lock().unwrap().autostart {
                    if let Err(err) = autostart::apply(false) {
                        sw.set_settings_status(err.to_string().into());
                        return;
                    }
                }
                if let Err(err) = defaults.save(&store) {
                    if settings_state.lock().unwrap().autostart {
                        let _ = autostart::apply(true);
                    }
                    tracing::error!("Failed to persist reset settings: {err}");
                    sw.set_settings_status(
                        format!("⚠️ Не удалось сбросить настройки: {err}").into(),
                    );
                    return;
                }
                *settings_state.lock().unwrap() = defaults.clone();
                if let Some(hw) = history.upgrade() {
                    hw.set_history_enabled(defaults.history_enabled);
                }
                apply_settings_to_ui(&sw, &defaults);
                island::apply_settings(&island_window_weak, &defaults, &island_controller_reset);
                apply_theme(&defaults);
                if let Some(window) = island_window_weak.upgrade() {
                    window.invoke_refresh_processing(true);
                }
                hotkey_manager.apply_config(HotkeyConfig::settings(&defaults));
                wake_service.stop();
                store.trial_start(false);
                rewind_service.configure(&defaults);
                let (ready, _keywords, status) = wake::probe_models();
                sw.set_wake_word_models_ready(ready);
                sw.set_wake_word_status(status.into());
                sw.set_settings_status("✓ Настройки сброшены к значениям по умолчанию".into());
                tracing::info!("Settings reset to defaults and persisted atomically");
            }
        });

        settings_window.on_clear_all_history({
            let settings_weak = settings_weak_clone.clone();
            let history = history_weak.clone();
            let store = Arc::clone(&store);
            move || {
                let Some(sw) = settings_weak.upgrade() else { return };
                let result = store.history_count().and_then(|n| {
                    anyhow::ensure!(!history.upgrade().is_some_and(|hw|hw.get_editing() || hw.get_processing()),"Завершите редактирование в истории перед очисткой");
                    if n == 0 {return Ok("История уже пуста".to_string())}
                    if !retention::confirm(&format!("Удалить всю историю, включая избранное? Записей — {n}. Восстановить их будет нельзя.")) {
                        return Ok("Очистка отменена".to_string())
                    }
                    let deleted = store.delete_all()?;
                    recovery::clear();
                    if let Some(hw) = history.upgrade() { history::refresh(&hw, &store); }
                    Ok(format!("Удалено записей — {deleted}"))
                });
                sw.set_settings_status(result.unwrap_or_else(|e|format!("Ошибка очистки истории — {e}")).into());
            }
        });

        settings_window.on_close_window({
            let settings_weak = settings_weak_clone.clone();
            move || {
                if let Some(sw) = settings_weak.upgrade() {
                    if !sw.invoke_allow_leave() {
                        return;
                    }
                    sw.set_phone_received("".into());
                    let _ = sw.hide();
                }
            }
        });

        model_controls::connect(&settings_window, Arc::clone(&local_engine_settings));

        settings_window.on_validate_groq_key({
            let settings_weak = settings_weak_clone.clone();
            move || {
                if let Some(sw) = settings_weak.upgrade() {
                    let key = sw.get_groq_key().to_string();
                    if key.trim().is_empty() {
                        sw.set_key_validation_status("⚠️ Введите API ключ Groq".into());
                    } else if key.starts_with("gsk_") {
                        sw.set_key_validation_status("✓ Ключ формата Groq принят".into());
                    } else {
                        sw.set_key_validation_status(
                            "⚠️ Проверьте формат ключа (обычно начинается с gsk_)".into(),
                        );
                    }
                }
            }
        });

        settings_window.on_translation_provider_changed({
            let weak = settings_weak_clone.clone();
            move || {
                if let Some(sw) = weak.upgrade() {
                    if sw.get_translation_provider().as_str() == "Custom" {
                        sw.set_router_key("".into());
                        return;
                    }
                    let key = keyring::Entry::new(
                        "molviflow",
                        coordinator::translation_credential_name(
                            sw.get_translation_provider().as_str(),
                        ),
                    )
                    .ok()
                    .and_then(|entry| entry.get_password().ok())
                    .unwrap_or_default();
                    sw.set_router_key(key.into());
                }
            }
        });

        settings_window.on_test_translation_service({
            let settings_weak = settings_weak_clone.clone();
            let state = settings_state.clone();
            move || {
                let Some(sw) = settings_weak.upgrade() else {
                    return;
                };
                let mut settings = state.lock().unwrap().clone();
                if sw.get_translation_busy() {
                    return;
                }
                if let Err(e) = text_models::read_translation(&sw, &mut settings) {
                    sw.set_translation_test_status(e.to_string().into());
                    return;
                }
                settings.use_system_proxy = sw.get_use_system_proxy();
                sw.set_translation_busy(true);
                sw.set_translation_test_status("Проверяем на коротком примере…".into());
                let entered_key = text_models::translation_key(&sw).to_string();
                let weak = settings_weak.clone();
                tokio::spawn(async move {
                    let result = match coordinator::translation_client_with_key(
                        &settings,
                        Some(entered_key.clone()).filter(|k| !k.trim().is_empty()),
                    ) {
                        Ok(client) => {
                            let example = match settings.translation_source.as_str() {
                                "ru" => "Доброе утро!",
                                "auto" if settings.translation_target == "en" => "Доброе утро!",
                                _ => "Good morning!",
                            };
                            client
                                .edit_selection(
                                    example,
                                    &coordinator::translation_instruction(&settings),
                                )
                                .await
                        }
                        Err(error) => Err(error),
                    };
                    let message = match result {
                        Ok(text) => format!("Ответ: {text}"),
                        Err(error) => format!("Ошибка: {error}"),
                    };
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(sw) = weak.upgrade() {
                            sw.set_translation_busy(false);
                            let mut current = settings.clone();
                            if text_models::read_translation(&sw, &mut current).is_ok()
                                && current == settings
                                && text_models::translation_key(&sw).as_str() == entered_key
                            {
                                sw.set_translation_test_status(message.into());
                            } else {
                                sw.set_translation_test_status("".into());
                            }
                        }
                    });
                });
            }
        });

        settings_window.on_set_prompt_preset({
            let settings_weak = settings_weak_clone.clone();
            move |preset_idx| {
                if let Some(sw) = settings_weak.upgrade() {
                    let p = match preset_idx {
                        1 => "Сократи и сформулируй максимально ёмко, сохранив суть.",
                        2 => "Сформулируй в строгом деловом стиле, вежливо и грамотно.",
                        _ => "Исправь пунктуацию и ошибки, сохрани исходный смысл и тон речи.",
                    };
                    sw.set_ai_prompt(p.into());
                }
            }
        });
    }

    // 6. Master-Detail History Window Callbacks (Alt+H)
    history::connect(
        &history_window,
        history_store.clone(),
        settings_state.clone(),
    );

    let open_history = {
        let state = settings_state.clone();
        let history_weak = history_weak.clone();
        let store = Arc::clone(&history_store);
        Arc::new(move || {
            if let Some(hw) = history_weak.upgrade() {
                hw.set_history_enabled(state.lock().unwrap().history_enabled);
                if !hw.get_locked() {
                    hw.set_status_message("".into());
                    history::refresh(&hw, &store);
                }
                #[cfg(target_os = "windows")]
                let opening = !hw.window().is_visible();
                hw.window().set_minimized(false);
                let _ = hw.show();
                hw.invoke_focus_search();
                #[cfg(target_os = "windows")]
                {
                    bring_window_forward(HISTORY_TITLE);
                    if opening {
                        let weak = hw.as_weak();
                        slint::Timer::single_shot(
                            std::time::Duration::from_millis(120),
                            move || {
                                if weak.upgrade().is_some_and(|ui| {
                                    ui.window().is_visible() && !ui.window().is_minimized()
                                }) {
                                    center_window_on_active_monitor_keep_size(HISTORY_TITLE);
                                }
                            },
                        );
                    }
                }
            }
        })
    };

    let quick_panel = quick_history::connect(
        &window,
        history_store.clone(),
        open_history.clone(),
        settings_state.clone(),
        preview_window.as_weak(),
    )?;

    quick_panel.on_edit_record({
        let panel = quick_panel.as_weak();
        let history = history_weak.clone();
        let store = history_store.clone();
        move |id, text| {
            let (Some(panel), Some(hw)) = (panel.upgrade(), history.upgrade()) else {
                return;
            };
            match history::prepare_quick_edit(&hw, &store, &id, &text) {
                Ok(()) => panel.invoke_open_full(),
                Err(error) => panel.set_problem(error.to_string().into()),
            }
        }
    });

    let open_settings = {
        let settings_weak = settings_weak.clone();
        let hotkeys = hotkey_manager.clone();
        Arc::new(move || {
            if let Some(sw) = settings_weak.upgrade() {
                if !hotkeys.is_installed() {
                    sw.set_settings_status(
                        "Windows не подключила горячие клавиши. Перезапустите Molvi Flow.".into(),
                    );
                }
                sw.window().set_minimized(false);
                let _ = sw.show();
                #[cfg(target_os = "windows")]
                bring_window_forward(SETTINGS_TITLE);
                let visible_settings = settings_weak.clone();
                slint::Timer::single_shot(std::time::Duration::from_millis(120), move || {
                    #[cfg(target_os = "windows")]
                    if let Some(ui) = visible_settings
                        .upgrade()
                        .filter(|ui| ui.window().is_visible())
                    {
                        center_window_on_active_monitor_keep_size(SETTINGS_TITLE);
                        ui.window().set_minimized(false);
                        bring_window_forward(SETTINGS_TITLE);
                    }
                });
            }
        })
    };

    let _wizard_model_timer = wizard::connect(
        &wizard_window,
        &settings_window,
        wizard::Services {
            settings_state: settings_state.clone(),
            history_store: history_store.clone(),
            local_engine: local_engine.clone(),
            mic_test: mic_test.clone(),
            hotkeys: hotkey_manager.clone(),
            open_settings: open_settings.clone(),
            window_weak: window_weak.clone(),
            island_controller: island_controller.clone(),
            rewind_service: rewind_service.clone(),
        },
    );

    history_window.on_history_settings({
        let open = open_settings.clone();
        let weak = settings_window.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                ui.invoke_navigate(6);
                if ui.get_active_tab() == 6 {
                    open();
                }
            }
        }
    });

    settings_window.on_open_history({
        let open_history = Arc::clone(&open_history);
        move || {
            open_history();
        }
    });

    settings_window.on_check_custom_provider({
        let weak = settings_weak.clone();
        let state = settings_state.clone();
        move |stt| {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let mut settings = state.lock().unwrap().clone();
            settings.stt_url = ui.get_stt_url().to_string();
            settings.llm_url = ui.get_llm_url().to_string();
            settings.stt_model = ui.get_stt_model().to_string();
            settings.llm_model = ui.get_llm_model().to_string();
            let url = if stt {
                settings.stt_url.clone()
            } else {
                settings.llm_url.clone()
            };
            let key = if stt {
                ui.get_custom_stt_key()
            } else {
                ui.get_custom_llm_key()
            }
            .to_string();
            ui.set_settings_status("Проверка endpoint на синтетических данных…".into());
            let weak = weak.clone();
            tokio::spawn(async move {
                let result = coordinator::probe_custom(&settings, stt, key).await;
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        let current = if stt {
                            ui.get_stt_url()
                        } else {
                            ui.get_llm_url()
                        };
                        if current.as_str() == url {
                            ui.set_settings_status(match result {
                                Ok(()) => "Endpoint ответил на тестовый запрос".into(),
                                Err(error) => format!("Ошибка endpoint: {error}").into(),
                            });
                        }
                    }
                });
            });
        }
    });

    let recording::Bindings {
        start: start_recording,
        stop: stop_recording,
        cancel: cancel_recording,
        rewind: run_rewind,
        started: recording_start_time,
        status_timer: _wake_status_timer,
    } = recording::connect(
        recording::Services {
            history_store: history_store.clone(),
            settings_state: settings_state.clone(),
            capture: capture.clone(),
            local_engine: local_engine.clone(),
            target_history: target_history.clone(),
            rewind_service: rewind_service.clone(),
            wake_service: wake_service.clone(),
            wake_rx,
        },
        sessions.clone(),
        window_weak.clone(),
        preview_weak.clone(),
        settings_weak.clone(),
    );

    let launch_hud = hud::connect(
        &hud_window,
        settings_state.clone(),
        history_store.clone(),
        sessions.clone(),
    );

    // 8. Bind Island UI Callbacks
    {
        let start_fn = Arc::clone(&start_recording);
        let stop_fn = Arc::clone(&stop_recording);
        let cancel_fn = Arc::clone(&cancel_recording);
        let open_settings_fn = Arc::clone(&open_settings);
        let store = Arc::clone(&history_store);
        let window_weak = window_weak.clone();
        let sessions = sessions.clone();

        // Primary Action Button (Mic in idle, Checkmark in listening)
        window.on_toggle_recording({
            let start_fn = Arc::clone(&start_fn);
            let stop_fn = Arc::clone(&stop_fn);
            move || {
                if sessions.is_capturing() {
                    stop_fn();
                } else {
                    start_fn("RU");
                }
            }
        });

        // Cancel recording (Dismiss button)
        window.on_cancel_recording(move || {
            cancel_fn();
        });

        // Settings gear
        window.on_open_settings(move || {
            open_settings_fn();
        });

        // Pin toggle
        window.on_toggle_pin({
            let store = Arc::clone(&store);
            let window_weak = window_weak.clone();
            let settings_state = Arc::clone(&settings_state);
            let settings_weak = settings_weak.clone();
            move || {
                let Some(w) = window_weak.upgrade() else {
                    return;
                };
                let new_pinned = !w.get_is_pinned();
                let saved = {
                    let mut settings = settings_state.lock().unwrap();
                    settings.pin_island = new_pinned;
                    settings.save(&store)
                };
                w.set_is_pinned(new_pinned);
                if let Some(sw) = settings_weak.upgrade() {
                    sw.set_pin_island(new_pinned);
                    if let Err(err) = saved {
                        tracing::warn!("Failed to persist pin_island: {err}");
                        sw.set_settings_status(
                            format!("Изменение закрепления действует только в этом сеансе — {err}")
                                .into(),
                        );
                    }
                }
                tracing::info!("Island pinned: {}", new_pinned);
            }
        });

        processing_setup::connect(
            &window,
            &processing_setup,
            &settings_window,
            settings_state.clone(),
            history_store.clone(),
            target_history.clone(),
        );

        // Live island drag: replaces the old system move-loop, so the capsule
        // follows the pointer and rotates 90° around the microphone while being
        // dragged, then clamps to the work area / docks to an edge on release.
        window.on_start_drag({
            let store = Arc::clone(&store);
            let window_weak = window_weak.clone();
            let island_controller = Rc::clone(&island_controller);
            move |dx, dy| {
                island_controller
                    .borrow_mut()
                    .start_drag(&window_weak, &store, dx, dy);
            }
        });

        // Docked tab click: slide the island back out.
        window.on_expand_dock({
            let window_weak = window_weak.clone();
            let island_controller = Rc::clone(&island_controller);
            move || {
                island_controller.borrow_mut().expand_dock(&window_weak);
            }
        });
    }

    // 9. Global Win32 Hotkeys Manager (started earlier from typed settings)
    tokio::spawn({
        let start_recording = Arc::clone(&start_recording);
        let stop_recording = Arc::clone(&stop_recording);
        let cancel_recording = Arc::clone(&cancel_recording);
        let mic_test = mic_test.clone();
        let open_history = Arc::clone(&open_history);
        let launch_hud = Arc::clone(&launch_hud);
        let run_rewind = run_rewind.clone();
        let wizard_weak = wizard_weak.clone();
        let repeat_settings = settings_state.clone();
        let repeat_island = window_weak.clone();
        let repeat_preview = preview_weak.clone();
        let hotkey_state = Arc::new(Mutex::new(hotkey::HotkeyState::new(hotkey_config)));
        let sessions = sessions.clone();

        async move {
            while let Some(event) = hotkey_rx.recv().await {
                let start_fn = Arc::clone(&start_recording);
                let stop_fn = Arc::clone(&stop_recording);
                let cancel_fn = Arc::clone(&cancel_recording);
                let mic_test = mic_test.clone();
                let history_fn = Arc::clone(&open_history);
                let hud_fn = Arc::clone(&launch_hud);
                let rewind_fn = run_rewind.clone();
                let wizard_weak = wizard_weak.clone();
                let hotkey_state = hotkey_state.clone();
                let repeat_settings = repeat_settings.clone();
                let repeat_island = repeat_island.clone();
                let repeat_preview = repeat_preview.clone();
                let repeat_target = if matches!(
                    event,
                    hotkey::HotkeyEvent::Action(HotkeyAction::RepeatPaste)
                ) {
                    TargetWindow::current()
                } else {
                    TargetWindow::default()
                };
                let sessions = sessions.clone();

                let _ = slint::invoke_from_event_loop(move || {
                    let wizard = wizard_weak.upgrade();
                    let capturing_trial = wizard.as_ref().is_some_and(|w| {
                        w.get_quick_setup() && w.get_quick_step() == 2 && w.get_is_testing_mic()
                    });
                    let capturing = sessions.is_capturing();
                    let Some(action) = hotkey_state
                        .lock()
                        .unwrap()
                        .handle(event, capturing || capturing_trial)
                    else {
                        return;
                    };
                    match action {
                        HotkeyAction::DictationStart => {
                            if let Some(wizard) =
                                wizard.as_ref().filter(|w| wizard::quick_wizard_focused(w))
                            {
                                if wizard.get_quick_step() == 2
                                    && !wizard.get_examples_open()
                                    && !wizard.get_model_busy()
                                    && !wizard.get_is_testing_mic()
                                {
                                    wizard.invoke_toggle_trial();
                                }
                            } else {
                                start_fn("RU");
                            }
                        }
                        HotkeyAction::DictationStop => {
                            if capturing_trial && !capturing {
                                if let Some(wizard) = wizard.as_ref() {
                                    wizard.invoke_toggle_trial();
                                }
                            } else {
                                stop_fn();
                            }
                        }
                        HotkeyAction::CancelRecording => {
                            if !sessions.is_busy()
                                && wizard.as_ref().is_some_and(|w| {
                                    w.window().is_visible()
                                        && (w.get_is_testing_mic() || w.get_trial_busy())
                                })
                            {
                                mic_test.cancel();
                            } else {
                                cancel_fn();
                            }
                        }
                        HotkeyAction::TranslateStart => {
                            start_fn("EN");
                        }
                        HotkeyAction::TranslateStop => {
                            stop_fn();
                        }
                        HotkeyAction::AskAiStart => {
                            start_fn("AI");
                        }
                        HotkeyAction::AskAiStop => {
                            stop_fn();
                        }
                        HotkeyAction::EditSelection => {
                            // Alt+U: open the HUD toolbar for the current selection.
                            hud_fn(None);
                        }
                        HotkeyAction::TranslateSelection => {
                            // Alt+Q: open the HUD and translate the selection.
                            hud_fn(Some(HudAction::Translate));
                        }
                        HotkeyAction::PolishSelection => {
                            // Alt+W: open the HUD and fix/polish the selection.
                            hud_fn(Some(HudAction::FixAndPolish));
                        }
                        HotkeyAction::AudioRewind => {
                            rewind_fn();
                        }
                        HotkeyAction::RepeatPaste => {
                            let keep = repeat_settings.lock().unwrap().keep_clipboard;
                            recovery::paste(
                                &sessions,
                                repeat_target,
                                keep,
                                repeat_island,
                                repeat_preview,
                            );
                        }
                        HotkeyAction::HistoryOpen => {
                            history_fn();
                        }
                    }
                });
            }
        }
    });

    // 10. Settings, wizard and elapsed recording time
    let ui_timer = slint::Timer::default();
    ui_timer.start(
        slint::TimerMode::Repeated,
        std::time::Duration::from_millis(33),
        {
            let window_weak = window_weak.clone();
            let wizard_weak = wizard_weak.clone();
            let settings_meter = settings_weak.clone();
            let level_state = level_state.clone();
            let mic_test = mic_test.clone();
            #[cfg(not(target_os = "windows"))]
            let preview = preview_weak.clone();
            let mut last_second = None;
            let recording_start_time = Arc::clone(&recording_start_time);

            move || {
                let lvl = level_state.get();
                let scaled = microphone_test::display_level(lvl);
                if let Some(ui) = settings_meter.upgrade() {
                    if ui.get_home_capturing() {
                        ui.set_home_level(scaled);
                    }
                }

                if let Some(w) = window_weak.upgrade() {
                    if w.get_is_listening() {
                        #[cfg(not(target_os = "windows"))]
                        w.set_audio_level(scaled);

                        if let Some(start) = *recording_start_time.lock().unwrap() {
                            let elapsed = start.elapsed().as_secs();
                            if last_second != Some((start, elapsed)) {
                                last_second = Some((start, elapsed));
                                w.set_duration_text(
                                    format!("{:02}:{:02}", elapsed / 60, elapsed % 60).into(),
                                );
                            }
                        }
                    }
                    #[cfg(not(target_os = "windows"))]
                    if let Some(p) = preview.upgrade() {
                        island::sync_preview_level(&w, &p);
                    }
                }

                if let Some(ww) = wizard_weak.upgrade() {
                    if ww.get_is_testing_mic() {
                        ww.set_mic_level(scaled);
                        mic_test.tick(&ww);
                    }
                }
            }
        },
    );

    // 11. System Tray & Island Window Setup
    #[cfg(target_os = "windows")]
    let _tray_keepalive = {
        let store = Arc::clone(&history_store);
        let tray = SystemTray::new();
        let window_weak = window_weak.clone();
        let island_controller = Rc::clone(&island_controller);

        // Tray menu: the island can be hidden from Settings, so the tray is the
        // way back (plus quick Settings/History/Quit access).
        {
            let window_weak_tray = window_weak.clone();
            let settings_state_tray = Arc::clone(&settings_state);
            let store_tray = Arc::clone(&history_store);
            let settings_weak_tray = settings_weak.clone();
            let open_settings_fn: Arc<dyn Fn()> = open_settings.clone();
            let open_history_fn: Arc<dyn Fn()> = open_history.clone();
            let set_idle = move |requested: Option<bool>| {
                let (show, saved) = {
                    let mut settings = settings_state_tray.lock().unwrap();
                    let show = requested.unwrap_or(!(settings.show_island || settings.pin_island));
                    settings.show_island = show;
                    // Explicit hide via tray/right click also releases the pin.
                    if !show {
                        settings.pin_island = false;
                    }
                    (show, settings.save(&store_tray))
                };
                if let Some(sw) = settings_weak_tray.upgrade() {
                    sw.set_show_island(show);
                    if !show {
                        sw.set_pin_island(false);
                    }
                    if let Err(e) = saved {
                        sw.set_settings_status(
                            format!("Не удалось сохранить видимость островка — {e}").into(),
                        );
                    }
                }
                if let Some(w) = window_weak_tray.upgrade() {
                    if !show {
                        w.set_is_pinned(false);
                    }
                    island::set_visible(&w, show);
                }
            };
            window.on_hide_idle({
                let set_idle = set_idle.clone();
                move || set_idle(Some(false))
            });
            window.window().on_close_requested({
                let set_idle = set_idle.clone();
                let weak = window.as_weak();
                move || {
                    if weak.upgrade().is_some_and(|w| !w.get_is_pinned()) {
                        set_idle(Some(false));
                    }
                    slint::CloseRequestResponse::KeepWindowShown
                }
            });
            tray.set_callbacks(tray::TrayCallbacks {
                toggle_island: Arc::new(move || set_idle(None)),
                open_settings: open_settings_fn,
                open_history: open_history_fn,
                quit: Arc::new(|| {
                    let _ = slint::quit_event_loop();
                }),
            });
        }
        tray.install();

        slint::Timer::single_shot(std::time::Duration::from_millis(80), move || {
            island_controller.borrow_mut().boot(&window_weak, &store);
            let hwnd = island::island_hwnd();
            log_startup(&format!(
                "Island booted (pivot drag + docking): hwnd={}",
                hwnd
            ));
        });
        tray
    };

    // 11.2 Island interaction timer: live drag, 90° rotation around the mic,
    // work-area clamping and the docked-tab slide-out.
    #[cfg(target_os = "windows")]
    let _island_timer = {
        let timer = slint::Timer::default();
        let store = Arc::clone(&history_store);
        let window_weak = window_weak.clone();
        let island_controller = Rc::clone(&island_controller);
        let settings = settings_state.clone();
        let preview = preview_weak.clone();
        let level = level_state.clone();
        timer.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_millis(16),
            move || {
                if let Some(w) = window_weak.upgrade() {
                    island::set_visible(&w, settings.lock().unwrap().show_island);
                    if w.get_is_listening() {
                        w.set_audio_level(microphone_test::display_level(level.get()));
                    }
                    if let Some(p) = preview.upgrade() {
                        island::sync_preview_level(&w, &p);
                    }
                }
                island_controller.borrow_mut().tick(&window_weak, &store);
                if preview.upgrade().is_some_and(|p| p.window().is_visible()) {
                    position_preview_above_island(PREVIEW_TITLE, ISLAND_TITLE);
                }
            },
        );
        timer
    };

    // First setup shares the same event loop as the tray.
    if is_first_run(&history_store) {
        log_startup("First run detected: showing the setup wizard...");
        tracing::info!("First run detected: running Onboarding Wizard");

        slint::Timer::single_shot(std::time::Duration::from_millis(100), move || {
            #[cfg(target_os = "windows")]
            center_window_on_active_monitor_keep_size(WIZARD_TITLE);
        });

        wizard_window.show()?;
    }

    // 12. Keep the tray active even when all windows are hidden.
    log_startup("Starting background event loop...");
    tracing::info!("Starting Slint event loop...");
    let run_res = slint::run_event_loop_until_quit();
    // Window callbacks may keep the manager alive until thread-local teardown.
    // Join the hook while Windows still runs its message thread.
    hotkey_manager.shutdown();
    log_startup(&format!("Slint event loop exited: {:?}", run_res));
    tracing::info!("Slint event loop exited with: {:?}", run_res);
    Ok(())
}

/// Populate the settings window from the current typed profile.
fn apply_settings_to_ui(ui: &SettingsWindow, settings: &Settings) {
    ui.set_hotkey_activation(if settings.hotkey_hold_or_toggle {
        2
    } else if settings.is_ptt_mode {
        0
    } else {
        1
    });
    ui.set_selected_hotkey(settings.selected_hotkey.clone().into());
    ui.set_double_tap_toggle(settings.double_tap_toggle);
    ui.set_output_mode(match settings.output_mode {
        OutputMode::Paste => 0,
        OutputMode::ClipboardOnly => 1,
    });
    ui.set_keep_clipboard(settings.keep_clipboard);
    ui.set_rewind_enabled(settings.rewind_enabled);
    ui.set_rewind_seconds(settings.rewind_seconds as i32);
    ui.set_wake_word_enabled(settings.wake_word_enabled);
    ui.set_wake_word_keyword(settings.wake_word_keyword.clone().into());
    ui.set_use_local_engine(settings.use_local_engine);
    ui.set_local_asr_model(settings.local_asr_model.index() as i32);
    ui.set_local_asr_languages(ModelRc::new(VecModel::from(
        LOCAL_ASR_LANGUAGES
            .iter()
            .map(|(_, name)| slint::SharedString::from(*name))
            .collect::<Vec<_>>(),
    )));
    ui.set_local_asr_language(local_asr_language_index(&settings.local_asr_language) as i32);
    ui.set_local_device(match settings.local_device {
        LocalDevice::Auto => 0,
        LocalDevice::DirectMl => 1,
        LocalDevice::Cpu => 2,
    });
    ui.set_stt_model(settings.stt_model.clone().into());
    ui.set_stt_lang(settings.stt_lang.clone().into());
    ui.set_translate_enabled(settings.translate_enabled);
    text_models::load(ui, settings);
    ui.set_translation_source(settings.translation_source.clone().into());
    ui.set_translation_target(settings.translation_target.clone().into());
    ui.set_ai_polish_enabled(settings.ai_polish_enabled);
    ui.set_pipeline_order(i32::from(settings.pipeline_order));
    ui.set_remove_fillers(settings.remove_fillers);
    ui.set_fix_quotes(settings.fix_quotes);
    ui.set_ai_prompt(settings.ai_prompt.clone().into());
    styles::load(ui, settings);
    ui.set_selected_text_hotkey(settings.selected_text_hotkey.clone().into());
    ui.set_vocabulary_text(settings.vocabulary_text.clone().into());
    ui.set_fix_terms_by_rules(settings.fix_terms_by_rules);
    ui.set_pass_vocab_to_llm(settings.pass_vocab_to_llm);
    ui.set_capture_edges(settings.capture_edges);
    ui.set_ctc_beam(settings.ctc_beam);
    ui.set_kenlm_enabled(settings.kenlm_enabled);
    ui.set_kenlm_path(settings.kenlm_path.clone().into());
    ui.set_rnnoise_enabled(settings.rnnoise_enabled);
    ui.set_smart_formatting(settings.smart_formatting);
    ui.set_windows_commands_enabled(settings.windows_commands_enabled);
    ui.set_auto_update_enabled(settings.auto_update_enabled);
    ui.set_update_channel(settings.update_channel.clone().into());
    ui.set_update_public_key(settings.update_public_key.clone().into());
    ui.set_voice_commands_enabled(settings.voice_commands_enabled);
    ui.set_hud_anchor(settings.hud_anchor as i32);
    ui.set_hud_opacity(settings.hud_opacity as i32);
    ui.set_autostart(settings.autostart);
    ui.set_show_island(settings.show_island);
    ui.set_pin_island(settings.pin_island);
    ui.set_collapse_island(settings.collapse_island);
    ui.set_compact_island(settings.compact_island);
    ui.set_theme_index(i32::from(island::island_is_light(settings.island_theme)));
    ui.set_island_scale(i32::from(settings.island_scale));
    ui.set_island_opacity(i32::from(settings.island_opacity));
    ui.set_live_preview(settings.live_preview);
    ui.set_preview_timeout(settings.preview_timeout);
    ui.set_stt_url(settings.stt_url.clone().into());
    ui.set_microphone_enabled(settings.microphone_enabled);
    ui.set_hud_enabled(settings.hud_enabled);
    ui.set_protect_code(settings.protect_code);
    ui.set_history_enabled(settings.history_enabled);
    ui.set_history_hover(settings.history_hover);
    ui.set_retention_days(settings.retention_days.to_string().into());
    ui.set_use_system_proxy(settings.use_system_proxy);
}

fn show_error(
    window_weak: &slint::Weak<IslandWindow>,
    preview_weak: &slint::Weak<PreviewWindow>,
    msg: &str,
) {
    let _ = slint::invoke_from_event_loop({
        let w_weak = window_weak.clone();
        let p_weak = preview_weak.clone();
        let err = msg.to_string();
        move || {
            if let Some(w) = w_weak.upgrade() {
                w.set_is_preparing(false);
                w.set_is_processing(false);
            }
            if let Some(pw) = p_weak.upgrade() {
                pw.set_tone(PreviewTone::Error);
                pw.set_status("".into());
                pw.invoke_show_text(err.clone().into());
                let _ = pw.show();
                #[cfg(target_os = "windows")]
                position_preview_above_island(PREVIEW_TITLE, ISLAND_TITLE);
                let p_weak_final = p_weak.clone();
                slint::Timer::single_shot(std::time::Duration::from_millis(3000), move || {
                    if let Some(pw) = p_weak_final.upgrade() {
                        if pw.get_preview_text().as_str() == err {
                            let _ = pw.hide();
                        }
                    }
                });
            }
        }
    });
}

#[cfg(target_os = "windows")]
fn position_hud_near_cursor(title: &str) {
    position_hud_with_anchor(title, 0);
}

#[cfg(target_os = "windows")]
fn position_hud_with_anchor(title: &str, anchor: u8) {
    use windows_sys::Win32::Foundation::{POINT, RECT};
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    let hwnd = find_hwnd_by_title(title);
    if hwnd.is_null() {
        return;
    }
    unsafe {
        let mut cursor: POINT = std::mem::zeroed();
        if GetCursorPos(&mut cursor) == 0 {
            return;
        }
        // Let Slint own the window size (it animates between toolbar/loading/result
        // states); only position the window above the cursor.
        let mut rect: RECT = std::mem::zeroed();
        if GetWindowRect(hwnd, &mut rect) == 0 {
            return;
        }
        let width = (rect.right - rect.left).max(1);
        let height = (rect.bottom - rect.top).max(1);
        use windows_sys::Win32::Graphics::Gdi::{
            GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
        };
        let mut monitor: MONITORINFO = std::mem::zeroed();
        monitor.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(
            MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST),
            &mut monitor,
        ) == 0
        {
            return;
        }
        let work = monitor.rcWork;
        let x = if anchor == 0 {
            cursor.x - width / 2
        } else {
            work.left + (work.right - work.left - width) / 2
        };
        let y = match anchor {
            1 => work.top + 24,
            2 => work.bottom - height - 24,
            _ => cursor.y - height - 18,
        };
        let x = x.clamp(work.left, (work.right - width).max(work.left));
        let y = y.clamp(work.top, (work.bottom - height).max(work.top));
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            x,
            y,
            0,
            0,
            SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
}

fn dirs_next() -> std::path::PathBuf {
    std::env::var("USERPROFILE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::path::PathBuf::from("."))
}

#[cfg(all(test, target_os = "windows"))]
mod window_lookup_tests;

#[cfg(target_os = "windows")]
fn find_hwnd_by_title(title: &str) -> windows_sys::Win32::Foundation::HWND {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetWindowThreadProcessId};

    let wide_title: Vec<u16> = OsStr::new(title).encode_wide().chain(Some(0)).collect();
    unsafe {
        // Titles are not identities: an installed copy or an overlay demo may
        // be running too. Moving its HWND makes two controllers fight every tick.
        let process_id = GetCurrentProcessId();
        let mut after = std::ptr::null_mut();
        loop {
            let hwnd = FindWindowExW(
                std::ptr::null_mut(),
                after,
                std::ptr::null(),
                wide_title.as_ptr(),
            );
            if hwnd.is_null() {
                return hwnd;
            }
            let mut owner = 0;
            GetWindowThreadProcessId(hwnd, &mut owner);
            if owner == process_id {
                return hwnd;
            }
            after = hwnd;
        }
    }
}

#[cfg(target_os = "windows")]
fn make_overlay_nonactivating(hwnd: windows_sys::Win32::Foundation::HWND, extra_style: u32) {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    if !hwnd.is_null() {
        unsafe {
            let old = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            let new = (old | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | extra_style) & !WS_EX_APPWINDOW;
            if old == new {
                return;
            }
            // The shell removes an existing taskbar button when the old-style window hides.
            let visible = IsWindowVisible(hwnd) != 0;
            if visible {
                ShowWindow(hwnd, SW_HIDE);
            }
            SetWindowLongW(hwnd, GWL_EXSTYLE, new as i32);
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
            if visible {
                ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
        }
    }
}

#[cfg(target_os = "windows")]
fn position_preview_above_island(preview_title: &str, island_title: &str) {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    let island_hwnd = find_hwnd_by_title(island_title);
    let preview_hwnd = find_hwnd_by_title(preview_title);
    if island_hwnd.is_null() || preview_hwnd.is_null() {
        return;
    }
    unsafe {
        // The tracking timer must not resurrect a timed-out/disabled bubble.
        if IsWindowVisible(preview_hwnd) == 0 {
            return;
        }
        make_overlay_nonactivating(preview_hwnd, WS_EX_TOPMOST | WS_EX_TRANSPARENT);
        let mut anchor: RECT = std::mem::zeroed();
        let mut bubble: RECT = std::mem::zeroed();
        let mut monitor: MONITORINFO = std::mem::zeroed();
        monitor.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetWindowRect(island_hwnd, &mut anchor) == 0
            || GetWindowRect(preview_hwnd, &mut bubble) == 0
            || GetMonitorInfoW(
                MonitorFromWindow(island_hwnd, MONITOR_DEFAULTTONEAREST),
                &mut monitor,
            ) == 0
        {
            return;
        }
        let rect = |r: RECT| island::RectI {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        };
        // Slint owns the size (including DPI); Win32 only owns placement.
        let width = bubble.right - bubble.left;
        let height = bubble.bottom - bubble.top;
        let gap = ((width as f32 / 400.0) * 6.0).round().max(1.0) as i32;
        let position =
            island::preview_position(rect(anchor), rect(monitor.rcWork), (width, height), gap);
        if bubble.left != position.x || bubble.top != position.y {
            SetWindowPos(
                preview_hwnd,
                HWND_TOPMOST,
                position.x,
                position.y,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOSIZE,
            );
        }
    }
}

#[cfg(target_os = "windows")]
fn bring_window_forward(title: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    let hwnd = find_hwnd_by_title(title);
    if !hwnd.is_null() {
        unsafe {
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            }
            BringWindowToTop(hwnd);
            SetForegroundWindow(hwnd);
            if GetForegroundWindow() != hwnd
                && GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST == 0
            {
                // A click on the non-activating island may leave keyboard focus
                // with the editor. Raise the window without taking focus, then
                // immediately return it to the ordinary window band.
                let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
                if SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, flags) != 0 {
                    SetWindowPos(hwnd, HWND_NOTOPMOST, 0, 0, 0, 0, flags);
                }
            }
        }
    }
}

/// Centres an already laid-out window on the monitor under the cursor without
/// touching its size — the Slint window keeps the size its own layout needs.
#[cfg(target_os = "windows")]
fn center_window_on_active_monitor_keep_size(title: &str) {
    use windows_sys::Win32::Foundation::{POINT, RECT};
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    let hwnd = find_hwnd_by_title(title);
    if hwnd.is_null() {
        log_startup(&format!("center_window_keep_size: '{}' not found", title));
        return;
    }

    unsafe {
        let mut rect: RECT = std::mem::zeroed();
        if GetWindowRect(hwnd, &mut rect) == 0 {
            return;
        }
        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;

        let mut pt: POINT = std::mem::zeroed();
        GetCursorPos(&mut pt);
        let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;

        let (x, y) = if GetMonitorInfoW(hmon, &mut mi) != 0 {
            let mon_w = mi.rcWork.right - mi.rcWork.left;
            let mon_h = mi.rcWork.bottom - mi.rcWork.top;
            (
                mi.rcWork.left + ((mon_w - width) / 2).max(0),
                mi.rcWork.top + ((mon_h - height) / 2).max(0),
            )
        } else {
            (100, 100)
        };

        SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            x,
            y,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        log_startup(&format!(
            "Centered '{}' (keep size {}x{}) at ({}, {})",
            title, width, height, x, y
        ));
    }
}

/// All completion/error callbacks and their timers carry the generation that created them.
fn session_message(
    ticket: SessionTicket,
    window: slint::Weak<IslandWindow>,
    preview: slint::Weak<PreviewWindow>,
    message: String,
    success: bool,
) {
    if let Some(timings) = ticket.latencies().filter(|t| t.final_ms.is_some()) {
        recovery::update_timings(timings);
    }
    let _ = slint::invoke_from_event_loop(move || {
        if !ticket.is_current() {
            return;
        }
        if let Some(w) = window.upgrade() {
            w.set_is_preparing(false);
            w.set_is_listening(false);
            w.set_is_processing(false);
            w.set_is_done(success);
        }
        if let Some(p) = preview.upgrade() {
            if let Some(w) = window.upgrade() {
                p.set_ui_scale(w.get_ui_scale());
                p.set_ui_light(w.get_ui_light());
            }
            let (status, body) = if success {
                ("", message.as_str())
            } else {
                message.split_once('\n').unwrap_or(("", message.as_str()))
            };
            p.set_tone(if success {
                PreviewTone::Normal
            } else {
                PreviewTone::Error
            });
            p.set_status(status.into());
            p.invoke_show_text(body.into());
            // A folded draft stays out of the way through successful delivery.
            // Delivery errors always remain visible.
            if !success || !window.upgrade().is_some_and(|w| w.get_preview_folded()) {
                let _ = p.show();
                #[cfg(target_os = "windows")]
                position_preview_above_island(PREVIEW_TITLE, ISLAND_TITLE);
            }
        }
        let timeout = if success {
            ticket.settings.preview_timeout
        } else {
            5
        };
        if timeout < 0 {
            return;
        }
        slint::Timer::single_shot(std::time::Duration::from_secs(timeout as u64), move || {
            if !ticket.is_current() {
                return;
            }
            if let Some(w) = window.upgrade() {
                w.set_is_done(false);
            }
            if let Some(p) = preview.upgrade() {
                let _ = p.hide();
            }
        });
    });
}
