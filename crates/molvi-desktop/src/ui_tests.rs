//! Render the main workflows without touching the native desktop, user's settings,
//! microphone, provider credentials or Windows clipboard.
use super::*;
use slint::platform::{
    software_renderer::MinimalSoftwareWindow, Platform, PlatformError, WindowAdapter,
};
use slint::{ModelRc, PhysicalSize, VecModel};

struct Headless;
impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(MinimalSoftwareWindow::new(Default::default()))
    }
}

pub(crate) fn snapshot(ui: &impl ComponentHandle, name: &str, w: u32, h: u32) {
    ui.window().set_size(PhysicalSize::new(w, h));
    ui.show().unwrap();
    let snap = ui.window().take_snapshot().unwrap();
    assert_eq!(snap.width(), w);
    assert_eq!(snap.height(), h);
    if name.contains("-idle")
        || name.contains("-upright")
        || name.starts_with("voice-record")
        || matches!(name, "voice-island" | "voice-folded")
    {
        // Check the actual rendered microphone/checkmark disc on both axes.
        // A fractional scale may round either rim to the next physical pixel.
        let (mut left, mut top, mut right, mut bottom) = (w, h, 0, 0);
        for (i, pixel) in snap.as_bytes().chunks_exact(4).enumerate() {
            if pixel == [134, 223, 200, 255] {
                let (x, y) = (i as u32 % w, i as u32 / w);
                left = left.min(x);
                right = right.max(x);
                top = top.min(y);
                bottom = bottom.max(y);
            }
        }
        assert!(
            right > left && bottom > top,
            "{name}: missing central button"
        );
        assert!((left + right + 1).abs_diff(w) <= 2, "{name}: centre x");
        assert!((top + bottom + 1).abs_diff(h) <= 2, "{name}: centre y");
    }
    if name.starts_with("voice-") || name.starts_with("capsule-") || name == "hud" {
        let alpha = |x: u32, y: u32| snap.as_bytes()[((y * w + x) * 4 + 3) as usize];
        for (x, y) in [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1)] {
            assert_eq!(alpha(x, y), 0, "{name}: painted corner at {x},{y}");
        }
        assert!(alpha(w / 2, h / 2) > 0, "{name}: empty surface");
    }
    assert!(
        snap.as_bytes()
            .chunks_exact(4)
            .any(|p| p[1] > 180 && p[3] > 160),
        "{name} has no foreground"
    );
    if let Some(path) = std::env::var_os("MOLVI_TEST_SNAPSHOTS") {
        std::fs::write(
            std::path::PathBuf::from(path).join(format!("{name}-{w}x{h}.rgba")),
            snap.as_bytes(),
        )
        .unwrap();
    }
    ui.hide().unwrap();
}

fn check_island_clicks() {
    use slint::platform::{PointerEventButton, WindowEvent};
    use std::cell::Cell;
    let ui = IslandWindow::new().unwrap();
    ui.set_motion(false);
    let response = Rc::new(Cell::new(""));
    macro_rules! watch {
        ($callback:ident, $tag:literal) => {{
            let seen = response.clone();
            ui.$callback(move || seen.set($tag));
        }};
    }
    watch!(on_open_settings, "settings");
    watch!(on_toggle_pin, "pin");
    watch!(on_toggle_recording, "mic");
    watch!(on_toggle_translation, "translate");
    watch!(on_toggle_ai_polish, "edit");
    watch!(on_hide_idle, "hide");
    watch!(on_cancel_recording, "cancel");
    watch!(on_toggle_preview, "fold");
    let seen = response.clone();
    ui.on_start_drag(move |dx, dy| {
        assert!(dx.abs().max(dy.abs()) >= 5.0);
        assert_eq!(seen.replace("drag"), "", "multiple actions during a drag");
    });
    let gesture = |x: f32, y: f32, dx: f32, dy: f32| {
        let position = slint::LogicalPosition::new(x, y);
        let win = ui.window();
        let button = PointerEventButton::Left;
        win.dispatch_event(WindowEvent::PointerMoved { position });
        win.dispatch_event(WindowEvent::PointerPressed { position, button });
        for distance in [1.0, 2.0, 0.0] {
            win.dispatch_event(WindowEvent::PointerMoved {
                position: slint::LogicalPosition::new(x + distance * dx, y + distance * dy),
            });
        }
        // The window moves with the mouse, so release over the pressed control.
        win.dispatch_event(WindowEvent::PointerReleased { position, button });
        response.replace("")
    };
    let click = |x: f32, y: f32, button| {
        let position = slint::LogicalPosition::new(x, y);
        let win = ui.window();
        win.dispatch_event(WindowEvent::PointerMoved { position });
        win.dispatch_event(WindowEvent::PointerPressed { position, button });
        win.dispatch_event(WindowEvent::PointerReleased { position, button });
        response.replace("")
    };
    for vertical in [false, true] {
        ui.set_is_vertical(vertical);
        for scale in [0.75_f32, 1., 1.5, 2.] {
            ui.set_ui_scale(scale);
            let (w, h) = if vertical { (38., 176.) } else { (176., 38.) };
            ui.window().set_size(PhysicalSize::new(
                (w * scale).round() as u32,
                (h * scale).round() as u32,
            ));
            ui.show().unwrap();
            ui.window().take_snapshot().unwrap();
            for (along, expected) in [
                (22., "settings"),
                (55., "pin"),
                (88., "mic"),
                (121., "translate"),
                (154., "edit"),
            ] {
                let (x, y) = if vertical { (19., along) } else { (along, 19.) };
                for pinned in [false, true] {
                    ui.set_is_pinned(pinned);
                    assert_eq!(gesture(x * scale, y * scale, 8., -3.), "drag");
                    assert_eq!(gesture(x * scale, y * scale, -2., 9.), "drag");
                    assert_eq!(gesture(x * scale, y * scale, 1., 1.), expected);
                }
                assert_eq!(
                    click(x * scale, y * scale, PointerEventButton::Left),
                    expected,
                    "vertical={vertical}, scale={scale}"
                );
                assert_eq!(
                    click(x * scale, y * scale, PointerEventButton::Right),
                    "hide"
                );
            }
            ui.hide().unwrap();
        }
    }
    ui.set_ui_scale(1.);
    ui.set_is_vertical(false);
    ui.set_is_listening(true);
    ui.window().set_size(PhysicalSize::new(236, 38));
    ui.show().unwrap();
    ui.window().take_snapshot().unwrap();
    assert_eq!(click(118., 19., PointerEventButton::Right), "");
    assert_eq!(gesture(118., 19., 10., 0.), "drag");
    assert_eq!(gesture(214., 19., 10., 0.), "drag");
    assert_eq!(gesture(86., 19., 10., 0.), "drag");
    assert_eq!(click(214., 19., PointerEventButton::Left), "cancel");
    ui.hide().unwrap();
}

#[test]
fn headless_workflows() {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    check_island_clicks();
    processing_setup::check_prompts();
    check_wizard_workflow();
    let speech = SpeechWindow::new().unwrap();
    speech.set_text("Черновик".into());
    assert_eq!(speech.get_speech_input(), "Черновик");
    for i in 1..=3 {
        speech.set_sample_index(i);
        assert!(speech.get_speech_input().len() > 25);
        assert_ne!(speech.get_speech_input(), speech.get_text());
    }
    speech.set_sample_index(2);
    snapshot(&speech, "speech-sample", 660, 490);
    speech.set_show_voice_options(true);
    snapshot(&speech, "speech-options", 660, 490);
    speech.set_sample_index(0);
    assert_eq!(speech.get_speech_input(), "Черновик");
    let capsule = IslandWindow::new().unwrap();
    capsule.set_motion(false);
    for light in [false, true] {
        let theme = if light { "light" } else { "dark" };
        capsule.set_ui_light(light);
        for (scale, w, h) in [
            (0.75, 132, 29),
            (1.0, 176, 38),
            (1.5, 264, 57),
            (2.0, 352, 76),
        ] {
            capsule.set_ui_scale(scale);
            capsule.set_is_vertical(false);
            snapshot(&capsule, &format!("capsule-{theme}-idle"), w, h);
            capsule.set_is_vertical(true);
            snapshot(&capsule, &format!("capsule-{theme}-upright"), h, w);
            capsule.set_is_listening(true);
            capsule.set_audio_level(0.65);
            let length = (236.0 * scale).round() as u32;
            for enabled in [false, true] {
                capsule.set_preview_enabled(enabled);
                capsule.set_is_vertical(false);
                let name = format!("voice-record-{theme}-{enabled}");
                snapshot(&capsule, &name, length, h);
                capsule.set_is_vertical(true);
                snapshot(&capsule, &name, h, length);
            }
            capsule.set_is_listening(false);
        }
        capsule.set_ui_scale(1.0);
        for edge in 1..=4 {
            capsule.set_dock_edge(edge);
            let (w, h) = if edge <= 2 { (14, 64) } else { (64, 14) };
            snapshot(&capsule, &format!("capsule-{theme}-tab-{edge}"), w, h);
        }
        capsule.set_dock_edge(0);
    }
    let island_window = IslandWindow::new().unwrap();
    let bubble = PreviewWindow::new().unwrap();
    island_window.set_motion(false);
    island::connect_preview(&island_window, &bubble);
    island_window.set_preview_enabled(true);
    island_window.set_is_listening(true);
    island_window.set_audio_level(0.85);
    island::sync_preview_level(&island_window, &bubble);
    assert_eq!(bubble.get_level(), 0.85);
    bubble.invoke_show_revision("Обсудим ".into(), "планы на завтра".into());
    snapshot(&bubble, "voice-text", 400, 50);
    snapshot(&island_window, "voice-island", 236, 38);
    bubble.show().unwrap();
    island_window.invoke_toggle_preview();
    assert!(island_window.get_preview_folded() && !bubble.window().is_visible());
    assert!(island_window.get_is_listening());
    bubble.invoke_show_revision("Обсудим планы ".into(), "в четверг".into());
    assert!(!bubble.window().is_visible());
    snapshot(&island_window, "voice-folded", 236, 38);
    island_window.invoke_toggle_preview();
    assert!(!island_window.get_preview_folded() && bubble.window().is_visible());
    assert_eq!(bubble.get_full_text(), "Обсудим планы в четверг");
    island_window.set_is_listening(false);
    island_window.set_is_processing(true);
    island::sync_preview_level(&island_window, &bubble);
    assert!(!bubble.get_listening());
    bubble.set_tone(PreviewTone::Working);
    bubble.set_status("Распознаю…".into());
    snapshot(&bubble, "voice-working", 400, 72);
    island_window.set_is_vertical(true);
    snapshot(&island_window, "voice-vertical", 38, 252);
    island_window.set_preview_enabled(false);
    island_window.invoke_toggle_preview();
    assert!(!island_window.get_preview_folded());
    bubble.set_motion(true);
    bubble.set_tone(PreviewTone::Normal);
    bubble.set_status("".into());
    bubble.set_listening(true);
    bubble.invoke_show_revision("Обсудим ".into(), "планы на завтра".into());
    snapshot(&bubble, "voice-enter", 400, 50);
    if let Some(dir) = std::env::var_os("MOLVI_PREVIEW_FRAMES") {
        let dir = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&dir).unwrap();
        island_window.set_is_vertical(false);
        island_window.set_is_processing(false);
        island_window.set_is_listening(true);
        island_window.set_preview_enabled(true);
        island_window.set_duration_text("00:00".into());
        island_window.window().set_size(PhysicalSize::new(236, 38));
        island_window.show().unwrap();
        bubble.window().set_size(PhysicalSize::new(400, 50));
        bubble.show().unwrap();
        for i in 0..120 {
            match i {
                0 => bubble.invoke_show_revision("".into(), "Давайте".into()),
                17 => bubble.invoke_show_revision("Давайте ".into(), "обсудим".into()),
                35 => bubble.invoke_show_revision("Давайте обсудим ".into(), "планы".into()),
                53 | 81 => island_window.invoke_toggle_preview(),
                70 => {
                    bubble.invoke_show_revision("Давайте обсудим планы ".into(), "на завтра".into())
                }
                95 => bubble.invoke_show_revision(
                    "Давайте обсудим планы на завтра ".into(),
                    "утром.".into(),
                ),
                _ => {}
            }
            island_window.set_duration_text(format!("00:0{}", i / 25).into());
            island_window.set_audio_level((i as f32 * 0.21).sin().abs().powi(3));
            island::sync_preview_level(&island_window, &bubble);
            slint::platform::update_timers_and_animations();
            let text = if bubble.window().is_visible() {
                bubble.window().take_snapshot().unwrap().as_bytes().to_vec()
            } else {
                vec![0; 400 * 50 * 4]
            };
            std::fs::write(dir.join(format!("text-{i:03}.rgba")), text).unwrap();
            std::fs::write(
                dir.join(format!("bar-{i:03}.rgba")),
                island_window.window().take_snapshot().unwrap().as_bytes(),
            )
            .unwrap();
            std::thread::sleep(std::time::Duration::from_millis(40));
        }
        bubble.hide().unwrap();
        island_window.hide().unwrap();
    }
    let ui = SettingsWindow::new().unwrap();
    ui.set_app_version(env!("CARGO_PKG_VERSION").into());
    apply_settings_to_ui(&ui, &Settings::default());
    let text =
        "В четверг обсудим первую версию приложения и отправим коллегам заметки после встречи.";
    ui.set_home_shortcut("Удерживайте Right Alt".into());
    ui.set_home_scenario("Личная диктовка".into());
    ui.set_home_route("GigaAM v4 CTC · локально → вставка".into());
    ui.set_last_text(text.into());
    ui.set_last_status("Ввод отправлен".into());
    assert_eq!(ui.get_active_tab(), 9);
    snapshot(&ui, "home", 936, 672);
    for (index, screen) in [
        (4, "vocabulary"),
        (5, "appearance"),
        (7, "network"),
        (8, "about"),
    ] {
        ui.set_active_tab(index);
        snapshot(&ui, screen, 936, 672);
    }
    check_dictionary_and_scenarios(&ui);
    ui.set_active_tab(2);
    snapshot(&ui, "translation-cloud", 936, 672);
    ui.set_translation_backend(1);
    snapshot(&ui, "translation-server", 820, 620);
    ui.set_translation_backend(2);
    ui.set_translation_gguf_path(r"C:\Models\translate.gguf".into());
    snapshot(&ui, "translation-gguf", 936, 672);
    ui.set_active_tab(9);
    ui.set_last_error(true);
    ui.set_last_status("Частичная вставка".into());
    ui.set_last_partial(true);
    snapshot(&ui, "small", 820, 620);
    ui.set_last_partial(false);
    ui.set_last_error(false);
    ui.set_last_can_restore(true);
    ui.set_last_status("После обработки".into());
    snapshot(&ui, "restore", 820, 620);
    ui.set_active_tab(6);
    snapshot(&ui, "data", 936, 672);
    ui.set_active_tab(0);
    snapshot(&ui, "settings", 936, 672);
    ui.set_active_tab(3);
    snapshot(&ui, "edit-cloud", 936, 672);
    ui.set_edit_backend(1);
    snapshot(&ui, "edit-server", 820, 620);
    ui.set_edit_backend(2);
    ui.set_local_llm_path(r"C:\Models\editor.gguf".into());
    slint::platform::update_timers_and_animations();
    ui.set_local_llm_status("Ответ модели — Привет, как дела?".into());
    snapshot(&ui, "offline", 936, 672);
    let mut profile = Settings::default();
    text_models::read_translation(&ui, &mut profile).unwrap();
    text_models::read_editing(&ui, &mut profile).unwrap();
    assert!(profile.local_llm_enabled);
    assert_eq!(profile.translation_backend, TranslationBackend::Gguf);
    assert_ne!(profile.local_llm_path, profile.translation_gguf_path);
    ui.set_router_key("cloud-key".into());
    ui.set_translation_backend(1);
    assert!(text_models::translation_key(&ui).is_empty());
    ui.set_translation_server_key("server-key".into());
    assert_eq!(text_models::translation_key(&ui).as_str(), "server-key");
    ui.set_translation_server_url("https://example.com/v1".into());
    assert!(text_models::read_translation(&ui, &mut profile).is_err());
    ui.set_edit_backend(1);
    ui.set_edit_server_url("https://example.com/v1".into());
    assert!(text_models::read_editing(&ui, &mut profile).is_err());
    ui.set_active_tab(8);
    ui.set_update_channel("https://example.com/updates".into());
    ui.set_update_available(true);
    ui.set_update_status("Доступна версия 0.1.2".into());
    snapshot(&ui, "updates", 936, 672);
    let history = HistoryWindow::new().unwrap();
    let row = HistoryRecord {
        id: "1".into(),
        timestamp: "12 декабря · 10:32".into(),
        mode: "Диктовка".into(),
        raw_text: text.into(),
        final_text: text.into(),
        duration: "12 с".into(),
        output_outcome: "Ввод отправлен".into(),
        target_app: "Редактор".into(),
        ..Default::default()
    };
    history.set_records(ModelRc::new(VecModel::from(vec![row.clone()])));
    history.invoke_select_record(row);
    history.set_learn_from("молви флоу".into());
    history.set_learn_to("MolviFlow".into());
    history.set_learn_app("Редактор".into());
    snapshot(&history, "history", 940, 592);
    let captions = CaptionsWindow::new().unwrap();
    captions.set_transcript(text.into());
    captions.set_meeting(true);
    captions.set_auto_speakers(true);
    snapshot(&captions, "speakers", 740, 600);
    captions.set_selected_voice(1);
    captions.set_marks(ModelRc::new(VecModel::from(vec![
        "Реплика".into(),
        "В конспект".into(),
        "Решение".into(),
        "Задача".into(),
    ])));
    captions.set_lines(ModelRc::new(VecModel::from(vec![format!(
        "00:04   Голос 1   {text}"
    )
    .into()])));
    snapshot(&captions, "meeting", 740, 600);
    let hud = HudWindow::new().unwrap();
    hud.set_motion(false);
    hud.set_has_result(true);
    hud.set_current_mode("Проверьте поле перед повторной вставкой".into());
    hud.set_delivery_error("Проверьте результат. Полный текст скопирован.".into());
    hud.set_final_result(text.into());
    snapshot(&hud, "hud", 430, 214);
    let context = ContextWindow::new().unwrap();
    context.set_collect_app(true);
    context.set_profiles(ModelRc::new(VecModel::from(vec!["Новый профиль".into()])));
    snapshot(&context, "context", 660, 650);
}

fn check_dictionary_and_scenarios(ui: &SettingsWindow) {
    use slint::Model;
    let store = Arc::new(HistoryStore::open_in_memory().unwrap());
    let dict = DictionaryWindow::new().unwrap();
    dictionary::connect(&dict, ui, store.clone());
    ui.invoke_open_dictionary();
    dict.invoke_new_entry();
    dict.set_source("молви флоу".into());
    dict.set_replacement("Molvi Flow".into());
    dict.invoke_save_entry();
    assert_eq!(store.dictionary_entries().unwrap().len(), 1);
    dict.set_query("пусто".into());
    dict.invoke_query_changed();
    assert_eq!(dict.get_names().row_count(), 0);
    dict.set_query("молви".into());
    dict.invoke_query_changed();
    assert_eq!(dict.get_names().row_count(), 1);
    dict.invoke_select_entry(0);
    assert_eq!(dict.get_replacement(), "Molvi Flow");
    snapshot(&dict, "dictionary", 640, 610);

    let scenarios = ScenariosWindow::new().unwrap();
    let state = Arc::new(Mutex::new(Settings::default()));
    scenarios::connect(&scenarios, ui, store.clone(), state, None);
    ui.invoke_open_scenarios();
    let builtins = scenarios.get_names().row_count();
    assert!(builtins > 0);
    snapshot(&scenarios, "scenarios", 640, 544);
    scenarios.set_scenario_name("Тест офлайн".into());
    scenarios.invoke_save(true);
    assert_eq!(scenarios.get_names().row_count(), builtins + 1);
    scenarios.invoke_apply();
    assert!(Settings::load(&store).active_scenario.starts_with("user-"));
    scenarios.invoke_use_settings();
    assert!(Settings::load(&store).active_scenario.is_empty());
}

fn check_wizard_workflow() {
    use slint::platform::{PointerEventButton, WindowEvent};

    let ui = WizardWindow::new().unwrap();
    ui.set_motion(false);
    let store = HistoryStore::open_in_memory().unwrap();
    wizard::prepare_quick_wizard(&ui, &Settings::default(), true, None);
    assert!(!ui.get_quick_available() && !ui.get_use_local_engine());
    assert_eq!(ui.get_model_size_mb(), 243);
    assert_eq!(ui.get_model_index(), LocalAsrModel::GigaAmV4.index() as i32);
    // Simulate availability without reading a model or starting any audio service.
    ui.set_quick_available(true);
    ui.set_quick_setup(true);
    wizard::connect_examples(&ui);
    // Click through the visible controls in the software window. Opening the
    // examples and continuing must never start a microphone test or a trial.
    ui.on_toggle_mic_test(|| panic!("unexpected microphone test"));
    ui.on_toggle_trial(|| panic!("unexpected trial"));
    let click = |x, y| {
        ui.show().unwrap();
        let win = ui.window();
        let _ = win.take_snapshot().unwrap();
        let position = slint::LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        win.dispatch_event(WindowEvent::PointerMoved { position });
        win.dispatch_event(WindowEvent::PointerPressed { position, button });
        win.dispatch_event(WindowEvent::PointerReleased { position, button });
    };
    snapshot(&ui, "quick-mic", 850, 600);
    click(752., 51.);
    assert!(ui.get_examples_open());
    for i in 0..=2 {
        ui.set_example_index(i);
        assert_ne!(ui.get_example_input(), ui.get_example_output());
        if i == 0 {
            assert!(ui.get_example_output().contains("Telegram"));
            snapshot(&ui, "examples", 850, 600);
        }
        if i == 1 {
            assert_eq!(
                ui.get_example_output(),
                "Проверь сборку на Rust и открой GitHub."
            );
        }
        if i == 2 {
            assert!(ui.get_example_output().contains("«встречаемся в пятницу»"));
        }
        ui.set_example_fillers(false);
        ui.set_example_terms(false);
        ui.set_example_quotes(false);
        assert_eq!(ui.get_example_output(), ui.get_example_input());
        ui.set_example_fillers(true);
        ui.set_example_terms(true);
        ui.set_example_quotes(true);
    }
    assert!(onboarding::is_first_run(&store));
    assert!(ui.get_trial_text().is_empty() && !ui.get_is_testing_mic());
    click(752., 51.);
    assert!(!ui.get_examples_open());
    assert_eq!(ui.get_quick_step(), 0);
    ui.set_mic_device("USB Microphone".into());
    ui.set_mic_status(
        "Нет сигнала. Проверьте кнопку отключения звука и устройство ввода в Windows.".into(),
    );
    ui.set_shortcut("F8".into());
    ui.set_keep_history(false);
    snapshot(&ui, "quick-quiet", 850, 600);
    click(752., 550.);
    assert_eq!(ui.get_quick_step(), 1);
    snapshot(&ui, "quick-model", 850, 600);
    ui.set_model_retry(true);
    ui.set_local_model_status("Загрузка не удалась. Проверьте подключение и свободное место или выберите файлы на компьютере.".into());
    snapshot(&ui, "quick-retry", 850, 600);
    ui.set_model_retry(false);
    ui.set_model_busy(true);
    ui.set_model_progress(0.5);
    ui.set_model_cancelable(true);
    ui.set_local_model_status("Загрузка модели…".into());
    snapshot(&ui, "quick-download", 850, 600);
    ui.set_model_busy(false);
    let panel = SettingsWindow::new().unwrap();
    let opened = std::cell::Cell::new(false);
    let open = || opened.set(true);
    let unexpected = |_| panic!("unexpected profile change");
    wizard::finish_quick(&ui, &panel, &store, false, unexpected, &open);
    ui.set_model_busy(true);
    wizard::finish_quick(&ui, &panel, &store, true, unexpected, &open);
    assert!(!opened.get() && onboarding::is_first_run(&store));
    ui.set_model_busy(false);
    wizard::finish_quick(
        &ui,
        &panel,
        &store,
        true,
        |saved| assert!(saved.use_local_engine),
        &open,
    );
    assert!(opened.get() && !onboarding::is_first_run(&store));
    assert_eq!(panel.get_active_tab(), 1);
    assert!(!panel.get_history_enabled());
    assert_eq!(panel.get_selected_hotkey(), "F8");
    assert_eq!(panel.get_local_asr_model(), ui.get_model_index());
    opened.set(false);
    let settings = Settings::load(&store);
    assert_eq!(
        settings.resolve_stt_engine(false, true),
        molvi_core::EngineResolution::LocalModelMissing
    );
    ui.set_trial_text("Тестовая фраза".into());
    ui.set_trial_status("Фраза распознана".into());
    wizard::prepare_quick_wizard(&ui, &settings, false, None);
    assert!(ui.get_trial_status().is_empty() && ui.get_trial_text().is_empty());
    assert_eq!(ui.get_quick_step(), 1);
    ui.set_quick_available(true);
    ui.set_quick_setup(true);
    ui.set_quick_step(2);
    wizard::finish_quick(&ui, &panel, &store, false, unexpected, &open);
    assert_eq!(ui.get_quick_step(), 1);
    ui.set_local_model_ready(true);
    ui.set_local_model_status("Модель установлена".into());
    snapshot(&ui, "quick-ready", 850, 600);
    click(752., 550.);
    assert_eq!(ui.get_quick_step(), 2);
    ui.set_first_setup(true);
    snapshot(&ui, "quick-trial", 850, 600);
    ui.set_trial_status("Фраза распознана".into());
    let trial = crate::microphone_test::TRIAL_PHRASE;
    assert_eq!(ui.get_trial_reference(), trial);
    ui.set_trial_status(crate::microphone_test::trial_feedback(trial).into());
    ui.set_trial_text(format!("{trial}.").into());
    snapshot(&ui, "quick-success", 850, 600);
    ui.set_first_setup(false);
    ui.show().unwrap();
    wizard::finish_quick(&ui, &panel, &store, false, unexpected, &open);
    assert!(!ui.window().is_visible() && !opened.get());
    assert_eq!(Settings::load(&store), settings);
    ui.set_quick_setup(false);
    ui.set_use_local_engine(true);
    ui.set_current_step(3);
    snapshot(&ui, "advanced-engine", 850, 600);
}

/// Run alone with a fresh APPDATA under target/qa, a pre-downloaded v4
/// directory, and synthetic mono signed 16-bit little-endian PCM at 16 kHz.
#[cfg(feature = "local-ai")]
#[tokio::test]
#[ignore = "requires isolated APPDATA, a GigaAM v4 source and a synthetic speech clip"]
async fn offline_first_dictation() -> anyhow::Result<()> {
    use molvi_core::session::SessionState;
    use std::{env, path::PathBuf};
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/qa")
        .canonicalize()?;
    let profile = PathBuf::from(env::var("APPDATA")?).canonicalize()?;
    assert!(profile.starts_with(&root) && !profile.join("Molviflow").exists());
    let source = PathBuf::from(env::var("MOLVI_TEST_IMPORT")?);
    let pcm = std::fs::read(env::var("MOLVI_TEST_PCM")?)?;
    assert!(pcm.len().is_multiple_of(2));
    let samples: Vec<_> = pcm
        .chunks_exact(2)
        .map(|pair| i16::from_le_bytes([pair[0], pair[1]]) as f32 / 32768.0)
        .collect();
    let store = HistoryStore::open_in_memory()?;
    let model = LocalAsrModel::GigaAmV4;
    let engine = LocalEngine::new()?.for_model(model);
    assert!(!engine.is_installed());
    onboarding::apply_quick_setup(&store, model, "F8", false)?;
    let prefs = Settings::load(&store);
    assert_eq!(
        prefs.resolve_stt_engine(false, true),
        molvi_core::EngineResolution::LocalModelMissing
    );
    assert!(engine.import_model(&profile, |_| true).is_err());
    engine.import_model(&source, |_| true)?;
    assert!(engine.is_installed());
    let trial =
        microphone_test::recognize_trial(Some(engine.clone()), samples.clone(), &prefs).await?;
    assert!(!trial.trim().is_empty());
    assert_eq!(store.history_count()?, 0);
    let sessions = SessionCoordinator::default();
    let ticket = sessions.begin(prefs.clone()).unwrap();
    for state in [
        SessionState::Recording,
        SessionState::Stopping,
        SessionState::Transcribing,
    ] {
        assert!(ticket.transition(state));
    }
    let dictation = coordinator::process(
        &ticket,
        samples.clone(),
        "RU",
        "",
        Arc::new(Some(engine.clone())),
        String::new(),
        Default::default(),
    )
    .await?;
    assert_eq!(dictation.raw, trial);
    assert_eq!(dictation.stt_provider, model.label());
    assert!(!dictation.text.trim().is_empty());
    println!("Trial: {trial}\nDictation: {}", dictation.text);
    // Exercise both initialization failure (no path) and a file lost between
    // enabling the button and actual inference. No desktop output in this test.
    for mode in ["TRANSLATE_ONLY", "POLISH_ONLY"] {
        let config = Settings {
            local_llm_enabled: true,
            local_llm_path: profile.join("missing.gguf").to_string_lossy().into(),
            translation_backend: TranslationBackend::Gguf,
            translation_gguf_path: String::new(),
            ..prefs.clone()
        };
        let sessions = SessionCoordinator::default();
        let ticket = sessions.begin(config).unwrap();
        assert!(ticket.transition(SessionState::Stopping));
        assert!(ticket.transition(SessionState::Transcribing));
        let result = coordinator::process(
            &ticket,
            samples.clone(),
            mode,
            "",
            Arc::new(Some(engine.clone())),
            String::new(),
            Default::default(),
        )
        .await?;
        assert!(result.fallback.is_some());
        assert_eq!(result.raw, trial);
        assert_eq!(result.text, trial);
        assert!(ticket.transition(SessionState::Outputting));
        println!("{mode}: original available for output");
    }
    Ok(())
}
