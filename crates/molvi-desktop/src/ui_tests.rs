//! Render the main workflows without touching the native desktop, user's settings,
//! microphone, provider credentials or Windows clipboard.
use super::*;
use slint::platform::{
    software_renderer::MinimalSoftwareWindow, Platform, PlatformError, WindowAdapter,
};
use slint::{Model, ModelRc, PhysicalSize, VecModel};

struct Headless;
impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(MinimalSoftwareWindow::new(Default::default()))
    }
}

pub(crate) fn snapshot<'a, T: ComponentHandle + 'static>(ui: &'a T, name: &str, w: u32, h: u32)
where
    SettingsColors<'a>: slint::Global<'a, T>,
{
    ui.window().set_size(PhysicalSize::new(w, h));
    ui.show().unwrap();
    let snap = ui.window().take_snapshot().unwrap();
    assert_eq!(snap.width(), w);
    assert_eq!(snap.height(), h);
    if name.starts_with("visor-") {
        let alpha = |x: u32, y: u32| snap.as_bytes()[((y * w + x) * 4 + 3) as usize];
        let (long, depth) = (w.max(h), w.min(h));
        let sample = |x, y| match name.as_bytes().last().unwrap() {
            b'1' => alpha(y, x),
            b'2' => alpha(w - 1 - y, x),
            b'3' => alpha(x, y),
            _ => alpha(x, h - 1 - y),
        };
        for x in [long / 12, long - 1 - long / 12] {
            assert!(sample(x, 0) > 160, "{name}: detached shoulder");
            assert_eq!(sample(x, depth - 1), 0, "{name}: square corner");
        }
        assert!(sample(long / 2, depth - 1) > 160, "{name}: empty visor");
    }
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
        let idle = name.contains("-idle") || name.contains("-upright");
        let delta = if idle && !name.starts_with("compact-") {
            (32. * (w.max(h) as f32
                / if name.starts_with("visor-") {
                    232.
                } else {
                    208.
                }))
            .round() as u32
        } else {
            0
        };
        assert!(
            (left + right + 1).abs_diff(w + if w > h { delta } else { 0 }) <= 2,
            "{name}: centre x"
        );
        assert!(
            (top + bottom + 1).abs_diff(h + if h > w { delta } else { 0 }) <= 2,
            "{name}: centre y"
        );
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
    // Optional paired captures use the same content and geometry in both themes.
    if let Some(dir) = std::env::var_os("MOLVI_THEME_AUDIT") {
        let colors = ui.global::<SettingsColors>();
        let original = colors.get_light();
        let any = ui as &dyn std::any::Any;
        let island = any.downcast_ref::<IslandWindow>();
        let preview = any.downcast_ref::<PreviewWindow>();
        let settings = any.downcast_ref::<SettingsWindow>();
        let old_index = settings.map(|w| w.get_theme_index());
        let old_light = island
            .map(|w| w.get_ui_light())
            .or_else(|| preview.map(|w| w.get_ui_light()));
        for (theme, light) in [("dark", false), ("light", true)] {
            colors.invoke_apply_theme(light);
            if let Some(w) = island {
                w.set_ui_light(light);
            }
            if let Some(w) = preview {
                w.set_ui_light(light);
            }
            if let Some(w) = settings {
                w.set_theme_index(i32::from(light));
            }
            // Fluent checkboxes interpolate their label colour for 200 ms.
            // Compare settled controls, retaining the first frame for flicker checks.
            let initial = ui.window().take_snapshot().unwrap();
            if island.is_none() && preview.is_none() {
                let first = std::path::Path::new(&dir).join(format!("{theme}-first"));
                std::fs::create_dir_all(&first).unwrap();
                std::fs::write(
                    first.join(format!("{name}-{w}x{h}.rgba")),
                    initial.as_bytes(),
                )
                .unwrap();
                std::thread::sleep(std::time::Duration::from_millis(300));
                slint::platform::update_timers_and_animations();
            }
            let image = ui.window().take_snapshot().unwrap();
            let folder = std::path::Path::new(&dir).join(theme);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(
                folder.join(format!("{name}-{w}x{h}.rgba")),
                image.as_bytes(),
            )
            .unwrap();
        }
        colors.invoke_apply_theme(original);
        if let Some(w) = island {
            w.set_ui_light(old_light.unwrap());
        }
        if let Some(w) = preview {
            w.set_ui_light(old_light.unwrap());
        }
        if let Some(w) = settings {
            w.set_theme_index(old_index.unwrap());
        }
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
    watch!(on_open_history, "full");
    let requested = response.clone();
    ui.on_request_history(move |show, clicked| {
        if show {
            requested.set(if clicked { "history" } else { "hover" });
        }
    });
    ui.invoke_activate_history();
    assert_eq!(response.replace(""), "history");
    ui.set_open_on_hover(true);
    ui.invoke_activate_history();
    assert_eq!(response.replace(""), "full");
    ui.set_open_on_hover(false);
    ui.set_history_enabled(false);
    ui.invoke_activate_history();
    assert_eq!(response.replace(""), "full");
    ui.set_history_enabled(true);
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
            ui.set_compact_island(true);
            let axes = |a, b| if vertical { (b, a) } else { (a, b) };
            let (w, h) = axes(176., 38.);
            ui.window().set_size(PhysicalSize::new(
                (w * scale).round() as u32,
                (h * scale).round() as u32,
            ));
            ui.show().unwrap();
            let tap = |along: f32| {
                ui.window().take_snapshot().unwrap();
                let (x, y) = axes(along, 19.);
                click(x * scale, y * scale, PointerEventButton::Left)
            };
            for (along, expected) in [
                (22., "settings"),
                (55., "history"),
                (88., "mic"),
                (121., "pin"),
            ] {
                assert_eq!(tap(along), expected);
            }
            assert_eq!(tap(154.), "");
            assert!(ui.get_tools_open());
            assert_eq!(tap(22.), "translate");
            assert_eq!(tap(55.), "edit");
            assert_eq!(tap(154.), "");
            assert!(!ui.get_tools_open());
            ui.hide().unwrap();
            ui.set_compact_island(false);
            let (w, h) = if vertical { (38., 208.) } else { (208., 38.) };
            ui.window().set_size(PhysicalSize::new(
                (w * scale).round() as u32,
                (h * scale).round() as u32,
            ));
            ui.show().unwrap();
            ui.window().take_snapshot().unwrap();
            for (along, expected) in [
                (22., "settings"),
                (54., "history"),
                (87., "pin"),
                (120., "mic"),
                (153., "translate"),
                (186., "edit"),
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
    let slot = Rc::new(Cell::new(-1));
    let selected = slot.clone();
    ui.on_toggle_style(move |index| selected.set(index));
    let options = ui.get_style_options();
    assert_eq!(options.row_count(), 20);
    assert!(options.iter().all(|i| i.glyph.size().width > 0));
    let buttons: Vec<_> = ["briefcase", "mail", "list", "code", "heart"]
        .iter()
        .map(|key| StyleButton {
            name: (*key).into(),
            badge: "А".into(),
            icon: styles::icon(&options, key),
        })
        .collect();
    ui.set_compact_island(true);
    ui.set_style_buttons(ModelRc::from(buttons.as_slice()));
    ui.set_is_ai_polish_active(true);
    ui.set_style_slot(2);
    for vertical in [false, true] {
        ui.set_is_vertical(vertical);
        if vertical {
            snapshot(&ui, "styles-vertical", 38, 336);
        } else {
            snapshot(&ui, "styles-horizontal", 336, 38);
        }
        ui.show().unwrap();
        for i in 0..5 {
            let along = 186. + 32. * i as f32;
            let (x, y) = if vertical { (19., along) } else { (along, 19.) };
            click(x, y, PointerEventButton::Left);
            assert_eq!(slot.replace(-1), i);
        }
        ui.hide().unwrap();
    }
    // At maximum width the settings and last style buttons still need
    // a solid backdrop, including the corners of their hover highlight.
    ui.set_style_slot(4);
    ui.set_dock_expanded(true);
    for edge in 1..=4 {
        ui.set_dock_edge(edge);
        for scale in [0.75_f32, 1., 1.25, 1.5, 2.] {
            ui.set_ui_scale(scale);
            let px = |n: f32| (n * scale).round() as u32;
            let (span, depth) = (px(360.), px(42.));
            let axes = |a, b| if edge <= 2 { (b, a) } else { (a, b) };
            let (w, h) = axes(span, depth);
            snapshot(&ui, &format!("styles-dock-{edge}"), w, h);
            ui.show().unwrap();
            let snap = ui.window().take_snapshot().unwrap();
            for along in [px(22.), span - 1 - px(22.)] {
                for across in px(10.)..depth - px(10.) {
                    let (x, y) = axes(along, across);
                    let alpha = snap.as_bytes()[((y * w + x) * 4 + 3) as usize];
                    assert!(alpha > 240, "edge={edge} scale={scale} gap at {x},{y}");
                }
            }
            let (x, y) = axes(px(34.), px(21.));
            assert_eq!(
                click(x as f32, y as f32, PointerEventButton::Left),
                "settings"
            );
            let (x, y) = axes(span - px(34.), px(21.));
            click(x as f32, y as f32, PointerEventButton::Left);
            assert_eq!(slot.replace(-1), 4);
            ui.hide().unwrap();
        }
    }
    ui.set_ui_scale(1.);
    ui.set_compact_island(false);
    ui.set_style_buttons(Default::default());
    ui.set_is_ai_polish_active(false);
    watch!(on_expand_dock, "expand");
    for edge in 1..=4 {
        ui.set_dock_edge(edge);
        let point = |along, depth| {
            if edge <= 2 {
                (depth, along)
            } else {
                (along, depth)
            }
        };
        for expanded in [false, true] {
            ui.set_dock_expanded(expanded);
            ui.set_is_pinned(expanded);
            let (w, h) = if expanded {
                point(232, 42)
            } else {
                point(64, 14)
            };
            ui.window().set_size(PhysicalSize::new(w, h));
            ui.show().unwrap();
            ui.window().take_snapshot().unwrap();
            let (x, y) = if expanded {
                let (x, y) = point(132, 21);
                (x as f32, y as f32)
            } else {
                (w as f32 / 2., h as f32 / 2.)
            };
            assert_eq!(gesture(x, y, 9., 7.), "drag");
            assert_eq!(
                click(x, y, PointerEventButton::Left),
                if expanded { "mic" } else { "expand" }
            );
            if expanded {
                let (x, y) = point(99, 21);
                assert_eq!(click(x as f32, y as f32, PointerEventButton::Left), "pin");
            }
            ui.hide().unwrap();
        }
    }
    ui.set_dock_edge(0);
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
    quick_history::check_panel();
    check_island_clicks();
    processing_setup::check_prompts();
    let editor = SettingsWindow::new().unwrap();
    styles::connect(&editor);
    editor.invoke_navigate(3);
    editor.invoke_add_style();
    editor.set_style_name("Деловой".into());
    editor.set_style_badge("Д".into());
    editor.set_style_icon(styles::icon(&editor.get_style_options(), "briefcase"));
    editor.set_style_prompt("Сохрани смысл и используй деловой тон.".into());
    editor.invoke_add_style();
    editor.set_style_name("Кратко".into());
    editor.set_style_badge("К".into());
    editor.set_style_prompt("Убери повторы.".into());
    editor.set_style_icon(styles::icon(&editor.get_style_options(), "briefcase"));
    assert!(styles::read(&editor).is_err());
    editor.set_style_icon(styles::icon(&editor.get_style_options(), "arrows-minimize"));
    assert_eq!(styles::read(&editor).unwrap()[1].icon, "arrows-minimize");
    snapshot(&editor, "styles-editor", 936, 840);
    editor.set_style_gguf("broken.txt".into());
    assert!(styles::read(&editor).is_err());
    editor.set_style_gguf("C:/models/edit.gguf".into());
    editor.invoke_raise_style();
    let mut config = Settings {
        dictation_styles: styles::read(&editor).unwrap(),
        translate_enabled: true,
        ..Default::default()
    };
    styles::apply(&mut config, 0);
    assert_eq!(config.ai_prompt, "Убери повторы.");
    assert!(config.local_llm_enabled && config.translate_enabled);
    assert_eq!(config.local_llm_path, "C:/models/edit.gguf");
    editor.invoke_remove_style();
    assert_eq!(editor.get_style_name(), "Деловой");
    assert_eq!(editor.get_style_icon().key, "briefcase");
    editor.invoke_remove_style();
    assert!(styles::read(&editor).unwrap().is_empty());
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
    snapshot(&speech, "speech-sample", 700, 520);
    speech.set_show_voice_options(true);
    speech.set_piper(true);
    speech.set_executable(r"C:\Piper\piper.exe".into());
    speech.set_model(r"C:\Piper\voice.onnx".into());
    assert_eq!(speech.get_voice_model(), speech.get_model());
    snapshot(&speech, "speech-options", 700, 520);
    speech.set_piper(false);
    assert!(speech.get_voice_model().is_empty() && speech.get_voice_exe().is_empty());
    assert!(!speech.get_model().is_empty());
    speech.set_sample_index(0);
    assert_eq!(speech.get_speech_input(), "Черновик");
    let capsule = IslandWindow::new().unwrap();
    capsule.set_motion(false);
    for light in [false, true] {
        let theme = if light { "light" } else { "dark" };
        capsule.set_ui_light(light);
        capsule.set_compact_island(true);
        capsule.set_is_vertical(false);
        snapshot(&capsule, &format!("compact-{theme}-idle"), 176, 38);
        capsule.set_tools_open(true);
        snapshot(&capsule, &format!("compact-{theme}-tools-idle"), 176, 38);
        capsule.set_tools_open(false);
        for edge in 1..=4 {
            capsule.set_dock_edge(edge);
            capsule.set_dock_expanded(true);
            let (w, h) = if edge <= 2 { (42, 200) } else { (200, 42) };
            snapshot(&capsule, &format!("compact-{theme}-idle-{edge}"), w, h);
        }
        capsule.set_dock_edge(0);
        capsule.set_compact_island(false);
        for (scale, w, h) in [
            (0.75, 156, 29),
            (1.0, 208, 38),
            (1.5, 312, 57),
            (2.0, 416, 76),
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
            capsule.set_dock_expanded(false);
            snapshot(&capsule, &format!("visor-{theme}-tab-{edge}"), w, h);
            capsule.set_dock_expanded(true);
            let (w, h) = if edge <= 2 { (42, 232) } else { (232, 42) };
            snapshot(&capsule, &format!("visor-{theme}-idle-{edge}"), w, h);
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
    // With identical long prefixes, changing only the ending must change
    // pixels in the final row, even when the overlay is already full.
    for scale in [0.85_f32, 1.0, 1.5] {
        bubble.set_ui_scale(scale);
        let width = (400.0 * scale) as u32;
        bubble
            .window()
            .set_size(PhysicalSize::new(width, (140.0 * scale) as u32));
        bubble.show().unwrap();
        let capture = |ending: &str| {
            bubble.invoke_show_revision(
                "Длинная фраза для проверки диктовки. ".repeat(24).into(),
                ending.into(),
            );
            let lines = bubble.get_lines();
            assert_eq!(lines.row_count(), 4);
            assert!(lines.row_data(3).unwrap().suffix.ends_with(ending));
            slint::platform::update_timers_and_animations();
            bubble.window().take_snapshot().unwrap().as_bytes().to_vec()
        };
        let a = capture("ШШШ");
        let b = capture("iii");
        assert!(a != b, "last word invisible at scale {scale}");
        bubble.hide().unwrap();
    }
    bubble.set_ui_scale(1.0);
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
    ui.set_home_shortcut("Удерживайте".into());
    ui.set_home_key("Правый Alt".into());
    ui.set_home_location("Диктовка на ПК".into());
    ui.set_home_scenario("Личная диктовка".into());
    ui.set_home_route("GigaAM v4 CTC · локально → вставка".into());
    ui.set_last_text(text.into());
    ui.set_last_status("Ввод отправлен".into());
    assert_eq!(ui.get_active_tab(), 9);
    ui.set_last_time("14:32".into());
    ui.set_last_text("Завтра покажу друзьям, как работает Molvi Flow.".into());
    snapshot(&ui, "home", 936, 672);
    check_home_navigation(&ui);
    ui.set_last_text("".into());
    snapshot(&ui, "empty", 820, 620);
    ui.set_last_text([text; 14].join(" ").into());
    snapshot(&ui, "long", 820, 620);
    ui.set_last_text(text.into());
    ui.set_home_activity("Идёт запись".into());
    ui.set_home_capturing(true);
    ui.set_home_level(0.7);
    snapshot(&ui, "recording", 820, 620);
    ui.set_home_capturing(false);
    ui.set_home_activity("".into());
    ui.set_editing_result(true);
    ui.set_result_draft(text.into());
    snapshot(&ui, "edit-result", 820, 620);
    ui.set_editing_result(false);
    for (index, screen) in [
        (10, "tools"),
        (11, "preferences"),
        (12, "phone"),
        (13, "rewind"),
        (14, "processing"),
        (15, "application"),
        (4, "vocabulary"),
        (5, "appearance"),
        (7, "network"),
        (8, "about"),
    ] {
        ui.set_active_tab(index);
        snapshot(&ui, screen, 936, 672);
    }
    let theme_ui = SettingsWindow::new().unwrap();
    for (theme, name) in [(2, "light"), (1, "dark")] {
        let custom = Settings {
            collapse_island: false,
            island_theme: theme,
            ..Settings::default()
        };
        apply_settings_to_ui(&theme_ui, &custom);
        assert!(!theme_ui.get_collapse_island());
        assert_eq!(theme_ui.get_theme_index(), i32::from(theme - 1));
        theme_ui
            .global::<SettingsColors>()
            .invoke_apply_theme(theme == 2);
        let colors = theme_ui.global::<SettingsColors>();
        assert_eq!(
            colors.get_page().red() > colors.get_text().red(),
            theme == 2
        );
        for (tab, screen) in [(5, "appearance"), (0, "home"), (11, "preferences")] {
            theme_ui.set_active_tab(tab);
            snapshot(&theme_ui, &format!("{screen}-{name}"), 936, 672);
        }
    }
    ui.set_active_tab(10);
    snapshot(&ui, "tools-small", 820, 620);
    ui.set_active_tab(11);
    ui.set_use_local_engine(true);
    ui.set_local_asr_model(1);
    ui.set_ai_polish_enabled(false);
    snapshot(&ui, "preferences-local", 820, 620);
    ui.set_ai_polish_enabled(true);
    ui.set_translate_enabled(true);
    ui.set_local_model_ready(true);
    ui.set_local_asr_model(3);
    ui.set_selected_hotkey("Ctrl + Shift + Space".into());
    ui.set_pipeline_order(1);
    snapshot(&ui, "simple-both", 820, 620);
    ui.set_local_model_ready(false);
    apply_settings_to_ui(&ui, &Settings::default());
    ui.set_active_tab(12);
    ui.set_phone_address("192.168.1.10".into());
    ui.set_phone_kind(6);
    snapshot(&ui, "phone-mic", 936, 672);
    ui.set_phone_running(true);
    ui.set_phone_code("192.168.1.10:54321/0123456789abcdef0123456789abcdef".into());
    ui.set_phone_status("Введите код на телефоне. Доступ на один обмен, до 5 минут.".into());
    snapshot(&ui, "phone-code", 820, 620);
    ui.set_phone_running(false);
    ui.set_phone_code("".into());
    ui.set_phone_status("".into());
    ui.set_phone_kind(4);
    snapshot(&ui, "phone-files", 820, 620);
    ui.set_phone_kind(0);
    ui.set_phone_received(text.into());
    snapshot(&ui, "phone-note", 820, 620);
    ui.set_phone_received("".into());
    check_dictionary_and_scenarios(&ui);
    check_linked_corrections();
    check_daily_editing();
    ui.set_active_tab(1);
    ui.set_local_asr_model(1);
    ui.set_use_local_engine(true);
    snapshot(&ui, "recognition-local", 936, 672);
    ui.set_use_local_engine(false);
    snapshot(&ui, "recognition-service", 820, 620);
    ui.set_use_local_engine(true);
    ui.set_advanced_asr(true);
    ui.set_ctc_beam(true);
    ui.set_kenlm_enabled(true);
    ui.set_rnnoise_enabled(true);
    snapshot(&ui, "recognition-kenlm", 820, 620);
    ui.set_kenlm_enabled(false);
    ui.set_rnnoise_enabled(false);
    ui.set_ctc_beam(false);
    ui.set_active_tab(2);
    ui.set_edit_backend(1);
    ui.set_edit_server_url("http://127.0.0.1:8086/v1".into());
    ui.set_edit_server_model("local-editor".into());
    ui.set_edit_server_key("editor-only".into());
    ui.set_translation_server_key("previous-endpoint".into());
    ui.set_translate_enabled(false);
    ui.set_translate_options(false);
    snapshot(&ui, "translation-reuse", 820, 620);
    ui.invoke_use_editor_for_translation();
    assert!(ui.get_translate_options() && !ui.get_translate_enabled());
    assert!(text_models::translation_key(&ui).is_empty());
    let mut local = Settings::default();
    text_models::read_translation(&ui, &mut local).unwrap();
    assert_eq!(local.translation_backend, TranslationBackend::Local);
    assert_eq!(local.translate_model, "local-editor");
    assert_eq!(local.translation_url, "http://127.0.0.1:8086/v1");
    ui.set_edit_server_model("another-model".into());
    assert_eq!(ui.get_translation_server_model(), "local-editor");
    ui.set_edit_backend(2);
    ui.set_local_llm_path(r"C:\Models\local.gguf".into());
    ui.invoke_use_editor_for_translation();
    assert_eq!(ui.get_translation_backend(), 2);
    assert_eq!(ui.get_translation_gguf_path(), ui.get_local_llm_path());
    ui.set_edit_backend(0);
    ui.set_translation_backend(0);
    ui.invoke_use_editor_for_translation();
    assert_eq!(ui.get_translation_backend(), 0);
    ui.set_translate_options(true);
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
    ui.set_ai_polish_enabled(false);
    snapshot(&ui, "editing-simple", 820, 620);
    ui.set_edit_options(true);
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
        app_label: "Редактор".into(),
        ..Default::default()
    };
    let mut list = vec![row.clone()];
    for (time, app, message) in [
        ("10:15", "Заметки", "Заказать бумагу для принтера"),
        ("09:58", "Telegram", "Я буду через десять минут."),
        ("09:34", "Браузер", "Как синхронизировать заметки?"),
        ("08:53", "Редактор", "Список задач на следующую неделю"),
    ] {
        list.push(HistoryRecord {
            id: (list.len() + 1).to_string().into(),
            timestamp: format!("12 декабря · {time}").into(),
            target_app: app.into(),
            app_label: app.into(),
            raw_text: message.into(),
            final_text: message.into(),
            favorite: time == "09:58",
            ..row.clone()
        });
    }
    history.set_records(ModelRc::new(VecModel::from(list)));
    history.invoke_select_record(row);
    snapshot(&history, "history-main", 940, 592);
    history.set_history_enabled(false);
    snapshot(&history, "history-disabled", 940, 592);
    history.set_history_enabled(true);
    history.set_learn_from("молви флоу".into());
    history.set_learn_to("MolviFlow".into());
    history.set_learn_app("notepad.exe".into());
    history.set_scope_name("Блокнот".into());
    snapshot(&history, "history", 940, 592);
    let captions = CaptionsWindow::new().unwrap();
    captions.set_transcript(text.into());
    captions.set_running(true);
    captions.set_status("Локальное распознавание".into());
    captions.invoke_select_mode(true);
    assert!(!captions.get_meeting());
    assert_eq!(captions.get_transcript(), text);
    snapshot(&captions, "captions-live", 740, 322);
    captions.set_running(false);
    captions.invoke_select_mode(true);
    assert!(captions.get_meeting() && captions.get_transcript().is_empty());
    captions.set_auto_speakers(true);
    snapshot(&captions, "speakers", 740, 600);
    captions.set_selected_voice(1);
    captions.set_marks(ModelRc::new(VecModel::from(vec![
        "Реплика".into(),
        "В конспект".into(),
        "Решение".into(),
        "Задача".into(),
    ])));
    captions.set_lines(ModelRc::new(VecModel::from(vec![
        format!("00:04   Голос 1   {text}").into(),
        "00:18   Мария   Пришлю список вопросов до обеда.".into(),
        "00:36   Голос 1   Договорились. Начинаем в десять.".into(),
    ])));
    captions.set_selected(0);
    captions.set_quote(text.into());
    captions.set_speaker("Антон".into());
    captions.set_mark(2);
    snapshot(&captions, "meeting", 740, 600);
    captions.set_exporting(true);
    captions.invoke_select_mode(false);
    assert!(captions.get_meeting());
    captions.set_exporting(false);
    captions.invoke_select_mode(false);
    assert!(!captions.get_meeting());
    assert_eq!(slint::Model::row_count(&captions.get_lines()), 3);
    snapshot(&captions, "captions", 740, 322);
    let hud = HudWindow::new().unwrap();
    hud.set_motion(false);
    snapshot(&hud, "hud-toolbar", 396, 44);
    hud.set_is_loading(true);
    hud.set_speculative_draft("Готовлю черновик сообщения".into());
    snapshot(&hud, "hud-draft", 430, 86);
    hud.set_is_loading(false);
    hud.set_has_result(true);
    hud.set_current_mode("Проверьте поле перед повторной вставкой".into());
    hud.set_delivery_error("Проверьте результат. Полный текст скопирован.".into());
    hud.set_final_result(text.into());
    snapshot(&hud, "hud", 430, 214);
    hud.set_can_apply(true);
    hud.set_delivery_error("".into());
    snapshot(&hud, "hud-ready", 430, 154);
    let context = ContextWindow::new().unwrap();
    context.set_collect_app(true);
    context.set_profiles(ModelRc::new(VecModel::from(vec!["Новый профиль".into()])));
    snapshot(&context, "context", 660, 650);
    context.set_advanced(true);
    snapshot(&context, "context-advanced", 660, 650);
    snapshot(&DiagnosticsWindow::new().unwrap(), "diagnostics", 640, 360);
}

fn check_home_navigation(ui: &SettingsWindow) {
    use slint::platform::{PointerEventButton, WindowEvent};
    let clicked = Rc::new(std::cell::Cell::new(false));
    let seen = clicked.clone();
    ui.on_home_toggle(move || seen.set(true));
    ui.show().unwrap();
    let click = |x, y| {
        let w = ui.window();
        let position = slint::LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        w.take_snapshot().unwrap();
        w.dispatch_event(WindowEvent::PointerMoved { position });
        w.dispatch_event(WindowEvent::PointerPressed { position, button });
        w.dispatch_event(WindowEvent::PointerReleased { position, button });
    };
    click(640., 347.);
    assert_eq!(ui.get_active_tab(), 0);
    assert!(!clicked.get());
    click(812., 42.);
    assert_eq!(ui.get_active_tab(), 9);
    click(580., 220.);
    assert!(clicked.replace(false));
    ui.set_home_working(true);
    click(580., 220.);
    assert!(!clicked.get());
    ui.set_home_working(false);
    click(90., 280.);
    assert_eq!(ui.get_active_tab(), 10);
    click(400., 112.);
    assert_eq!(ui.get_active_tab(), 12);
    assert_eq!(ui.get_phone_kind(), 6);
    click(800., 100.);
    assert_eq!(ui.get_phone_kind(), 2);
    click(755., 153.);
    assert_eq!(ui.get_phone_kind(), 4);
    click(755., 200.);
    assert_eq!(ui.get_phone_kind(), 5);
    ui.set_phone_running(true);
    click(580., 100.);
    assert_eq!(ui.get_phone_kind(), 5);
    ui.set_phone_running(false);
    click(580., 100.);
    assert_eq!(ui.get_phone_kind(), 0);
    click(755., 153.);
    assert_eq!(ui.get_phone_kind(), 1);
    click(370., 100.);
    assert_eq!(ui.get_phone_kind(), 6);
    ui.on_allow_leave(|| false);
    click(90., 118.);
    assert_eq!(ui.get_active_tab(), 12);
    ui.on_allow_leave(|| true);
    click(90., 630.);
    assert_eq!(ui.get_active_tab(), 11);
    let saved = (
        ui.get_selected_hotkey(),
        ui.get_translate_enabled(),
        ui.get_ai_polish_enabled(),
        ui.get_theme_index(),
    );
    for (i, tab) in [0, 1, 2, 3, 14, 5, 6, 15].iter().enumerate() {
        let x = if i % 2 == 0 { 395. } else { 715. };
        let y = 132. + (i / 2) as f32 * 112.;
        click(x, y);
        assert_eq!(ui.get_active_tab(), *tab, "settings tile {i}");
        if *tab == 15 {
            for (row_y, subpage) in [(140., 8), (210., 7)] {
                click(400., row_y);
                assert_eq!(ui.get_active_tab(), subpage);
                click(812., 42.);
                assert_eq!(ui.get_active_tab(), 15);
            }
        }
        click(812., 42.);
        assert_eq!(ui.get_active_tab(), 11);
    }
    assert_eq!(
        saved,
        (
            ui.get_selected_hotkey(),
            ui.get_translate_enabled(),
            ui.get_ai_polish_enabled(),
            ui.get_theme_index()
        )
    );
    ui.on_allow_leave(|| false);
    click(395., 244.);
    assert_eq!(ui.get_active_tab(), 11);
    ui.on_allow_leave(|| true);
    click(90., 118.);
    assert_eq!(ui.get_active_tab(), 9);
    ui.hide().unwrap();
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
    dict.set_query("".into());
    dict.invoke_query_changed();
    dict.set_page(1);
    dict.set_sample("Проект Fanbaza, Fanbaza".into());
    dict.invoke_collect_terms(false);
    assert_eq!(
        dict.get_suggestions().row_data(0).unwrap().spelling,
        "Fanbaza"
    );
    assert_eq!(store.dictionary_entries().unwrap().len(), 1);
    snapshot(&dict, "dictionary-sample", 900, 610);
    dict.invoke_add_terms();
    assert_eq!(store.dictionary_entries().unwrap().len(), 2);
    for text in [
        "GitLab OrcaSlicer DirectML",
        "OrcaSlicer GitLab DirectML",
        "GitLab GitLab",
    ] {
        store
            .insert_entry(text, text, "RU", "editor.exe", 1.)
            .unwrap();
    }
    dict.invoke_collect_terms(true);
    assert_eq!(dict.get_suggestions().row_count(), 3);
    assert_eq!(dict.get_chosen_count(), 0);
    dict.invoke_choose_term(0, true);
    dict.invoke_choose_term(2, true);
    assert_eq!(dict.get_chosen_count(), 2);
    let list = dict.get_suggestions();
    let mut entry = list.row_data(0).unwrap();
    assert_eq!(entry.occurrences, 3);
    entry.heard = "гит лаб".into();
    list.set_row_data(0, entry);
    snapshot(&dict, "dictionary-suggestions", 900, 610);
    dict.invoke_select_all_terms(false);
    assert_eq!(dict.get_chosen_count(), 0);
    dict.set_page(0);
    dict.set_bulk("гит хаб => GitHub".into());
    dict.invoke_query_changed();
    assert_eq!(dict.get_names().row_count(), 3);
    dict.set_query("FLOW".into());
    dict.invoke_query_changed();
    assert_eq!(dict.get_names().row_count(), 1);
    dict.set_application("editor.exe".into());
    dict.set_language("ru".into());
    dict.invoke_save_entry();
    dict.set_language_filter("RU".into());
    dict.set_app_filter("Editor".into());
    dict.invoke_query_changed();
    assert_eq!(dict.get_names().row_count(), 1);
    assert_eq!(dict.get_replacement(), "Molvi Flow");
    dict.invoke_clear_filters();
    dict.invoke_query_changed();
    snapshot(&dict, "dictionary", 900, 610);
    dict.set_query("github".into());
    dict.invoke_query_changed();
    assert_eq!(dict.get_kind(), "bulk");
    dict.invoke_delete_entry();
    assert_eq!(store.dictionary_entries().unwrap().len(), 2);
    // A query must never leave the old row in the editor when there are no results.
    dict.set_query("нет совпадений".into());
    dict.invoke_query_changed();
    assert_eq!(dict.get_selected(), -1);
    assert_eq!(dict.get_source(), "");
    assert!(!dict.get_dirty());
    dict.invoke_clear_filters();
    dict.invoke_query_changed();
    dict.invoke_new_entry();
    dict.set_kind("word".into());
    dict.set_source("Slint".into());
    dict.invoke_save_entry();
    assert_eq!(dict.get_replacement(), "Slint");
    assert!(!dict.get_dirty());
    dict.invoke_delete_entry();
    assert_eq!(store.dictionary_entries().unwrap().len(), 2);
    dict.invoke_choose_term(0, true);
    dict.invoke_add_terms();
    assert_eq!(dict.get_suggestions().row_count(), 2);
    assert!(store
        .dictionary_vocabulary("browser", "ru")
        .unwrap()
        .contains("гит лаб => GitLab"));
    dict.invoke_choose_term(0, true);
    store.delete_all().unwrap();
    dict.invoke_add_terms();
    assert_eq!(store.dictionary_entries().unwrap().len(), 3);
    // The sample above added Fanbaza globally. Check it before testing a
    // profile with ONLY an app-specific spelling.
    dict.set_page(3);
    dict.invoke_prepare_test();
    dict.set_test_scope(0);
    dict.set_test_input("проект фан база".into());
    dict.invoke_test_phrase();
    assert_eq!(dict.get_personalized(), "проект Fanbaza");
    {
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let owner = SettingsWindow::new().unwrap();
        let dict = DictionaryWindow::new().unwrap();
        dictionary::connect(&dict, &owner, store.clone());
        let rows = store.history_count().unwrap();
        let local_rule = history::remember(
            &store,
            "фан база".into(),
            "Fanbaza".into(),
            "Code.exe".into(),
        )
        .unwrap();
        dict.set_page(3);
        dict.invoke_prepare_test();
        let idx = dict
            .get_test_keys()
            .iter()
            .position(|k| k == "Code.exe")
            .unwrap();
        dict.set_test_scope(idx as i32);
        dict.set_test_input("Перенеси проект фан база в архив до 15:00.".into());
        dict.invoke_test_phrase();
        assert_eq!(
            dict.get_personalized(),
            "Перенеси проект Fanbaza в архив до 15:00."
        );
        assert!(dict.get_baseline().contains("фан база"));
        snapshot(&dict, "dictionary-check", 900, 610);
        dict.set_test_scope(0);
        dict.invoke_test_phrase();
        assert_eq!(dict.get_baseline(), dict.get_personalized());
        dict.set_test_scope(idx as i32);
        store.undo_dictionary_addition(&local_rule).unwrap();
        dict.invoke_test_phrase();
        assert_eq!(dict.get_baseline(), dict.get_personalized());
        dict.set_test_input(" ".into());
        dict.invoke_test_phrase();
        assert!(dict.get_personalized().is_empty());
        assert_eq!(store.history_count().unwrap(), rows);
    }
    let trials = HistoryWindow::new().unwrap();
    history::connect(
        &trials,
        store.clone(),
        Arc::new(Mutex::new(Settings {
            history_enabled: true,
            use_local_engine: true,
            ..Default::default()
        })),
    );
    trials.invoke_start_trial(true);
    assert!(trials.get_collecting());
    trials.invoke_start_trial(false);
    assert!(!trials.get_collecting());

    let scenarios = ScenariosWindow::new().unwrap();
    let state = Arc::new(Mutex::new(Settings::default()));
    scenarios::connect(&scenarios, ui, store.clone(), state, None);
    ui.invoke_open_scenarios();
    let builtins = scenarios.get_names().row_count();
    assert!(builtins > 0);
    scenarios.invoke_choose(2);
    assert!(scenarios.get_builtin() && scenarios.get_polish());
    snapshot(&scenarios, "scenarios", 850, 558);
    scenarios.set_scenario_name("Тест офлайн".into());
    scenarios.invoke_save(true);
    assert_eq!(scenarios.get_names().row_count(), builtins + 1);
    assert!(!scenarios.get_builtin());
    scenarios.invoke_apply();
    assert!(Settings::load(&store).active_scenario.starts_with("user-"));
    assert_eq!(
        scenarios.get_active_id(),
        Settings::load(&store).active_scenario
    );
    scenarios.invoke_delete();
    assert_eq!(store.scenarios().unwrap().len(), builtins + 1);
    scenarios.invoke_use_settings();
    assert!(Settings::load(&store).active_scenario.is_empty());
}

fn check_linked_corrections() {
    let store = Arc::new(HistoryStore::open_in_memory().unwrap());
    let state = Arc::new(Mutex::new(Settings::default()));
    let ui = SettingsWindow::new().unwrap();
    let history = HistoryWindow::new().unwrap();
    history::connect(&history, store.clone(), state.clone());
    recovery::connect_editor(&ui, &history, state.clone(), store.clone());
    ui.set_active_tab(9);
    ui.set_home_location("Диктовка на ПК".into());
    ui.set_home_key("Правый Alt".into());
    ui.set_home_shortcut("Удерживайте".into());
    let original = "Открой программу Малвифлоу и начни диктовку.";
    let edited = "Открой программу Molvi Flow и начни диктовку.";
    let add = || {
        store
            .insert_entry(original, original, "RU", "editor.exe", 2.)
            .unwrap()
    };
    let older = add();
    let current = add();
    let begin = |id| {
        recovery::remember_linked(
            id,
            original,
            original,
            "Готово",
            recovery::Delivery::Complete,
            "editor.exe",
            false,
        );
        ui.set_last_text(original.into());
        ui.invoke_edit_result();
        ui.set_result_draft(edited.into());
    };
    begin(Some(current));
    assert!(ui.get_update_history());
    snapshot(&ui, "correct-home", 936, 672);
    ui.invoke_save_result();
    assert_eq!(
        store.history_entry(older).unwrap().unwrap().final_text,
        original
    );
    let saved = store.history_entry(current).unwrap().unwrap();
    assert_eq!(saved.final_text, edited);
    assert_eq!(saved.raw_text, original);
    assert_eq!(ui.get_learn_from(), "Малвифлоу");
    assert_eq!(ui.get_learn_to(), "Molvi Flow");
    assert!(store.dictionary_entries().unwrap().is_empty());
    ui.set_last_can_restore(true);
    snapshot(&ui, "remember-home", 936, 672);
    ui.invoke_learn("editor.exe".into());
    assert_eq!(
        store.dictionary_vocabulary("editor.exe", "ru").unwrap(),
        "Малвифлоу => Molvi Flow"
    );
    assert!(store
        .dictionary_vocabulary("other.exe", "ru")
        .unwrap()
        .is_empty());
    assert!(!ui.get_learned_rule().is_empty());
    snapshot(&ui, "undo-home", 936, 672);
    ui.invoke_undo_rule();
    assert!(ui.get_learned_rule().is_empty());
    assert!(store.dictionary_entries().unwrap().is_empty());
    assert_eq!(
        store.history_entry(current).unwrap().unwrap().final_text,
        edited
    );
    history.invoke_select_record(history::record(saved));
    history.set_draft(original.into());
    history.invoke_save_edit();
    assert!(!history.get_learn_from().is_empty());
    history.invoke_learn("".into());
    assert!(!history.get_learned_rule().is_empty());
    assert!(store
        .dictionary_vocabulary("other.exe", "ru")
        .unwrap()
        .contains("Малвифлоу"));
    snapshot(&history, "undo-history", 940, 592);
    history.invoke_undo_rule();
    assert!(store.dictionary_entries().unwrap().is_empty());
    assert_eq!(
        store.history_entry(current).unwrap().unwrap().final_text,
        original
    );
    ui.invoke_edit_result();
    assert!(!ui.get_editing_result()); // stale on-screen text cannot be edited
    ui.set_last_text(original.into());
    ui.invoke_edit_result();
    assert!(ui.get_editing_result() && ui.get_can_update_history());
    ui.set_update_history(false);
    ui.set_result_draft(edited.into());
    ui.invoke_save_result();
    assert_eq!(
        store.history_entry(current).unwrap().unwrap().final_text,
        original
    );
    assert!(ui.get_learn_from().is_empty());
    begin(Some(current));
    store.delete_entry(current).unwrap();
    ui.invoke_save_result();
    assert!(ui.get_editing_result() && !ui.get_can_update_history());
    ui.invoke_save_result();
    assert_eq!(ui.get_last_text(), edited);
    begin(Some(older));
    recovery::remember("Новая фраза", "", recovery::Delivery::Complete, "", false);
    ui.invoke_save_result();
    assert!(ui.get_editing_result());
    assert_eq!(
        store.history_entry(older).unwrap().unwrap().final_text,
        original
    );
    state.lock().unwrap().history_enabled = false;
    begin(None);
    assert!(!ui.get_can_update_history());
    ui.invoke_save_result();
    assert_eq!(store.history_count().unwrap(), 1);
    assert!(ui.get_learn_from().is_empty());
    recovery::remember_linked(
        None,
        edited,
        original,
        "Ошибка вывода",
        recovery::Delivery::Failed,
        "editor.exe",
        true,
    );
    ui.set_last_text(edited.into());
    ui.set_last_has_raw(true);
    ui.invoke_last_switch_version();
    assert!(ui.get_last_showing_raw());
    assert_eq!(ui.get_last_text(), original);
    snapshot(&ui, "recover-raw-disabled-history", 820, 620);
    ui.invoke_last_switch_version();
    assert!(!ui.get_last_showing_raw());
    assert_eq!(ui.get_last_text(), edited);
    snapshot(&ui, "recover-final-disabled-history", 820, 620);
    assert_eq!(store.history_count().unwrap(), 1);
    recovery::clear();
}

fn check_daily_editing() {
    use slint::platform::{Key, WindowEvent};
    let tap = |window: &slint::Window, text: slint::SharedString| {
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
        slint::platform::update_timers_and_animations();
        window.take_snapshot().unwrap();
    };
    let submit = |window: &slint::Window| {
        window.dispatch_event(WindowEvent::KeyPressed {
            text: Key::Control.into(),
        });
        tap(window, Key::Return.into());
        window.dispatch_event(WindowEvent::KeyReleased {
            text: Key::Control.into(),
        });
    };
    let store = Arc::new(HistoryStore::open_in_memory().unwrap());
    let state = Arc::new(Mutex::new(Settings::default()));
    let ui = HistoryWindow::new().unwrap();
    history::connect(&ui, store.clone(), state.clone());
    let phrase = "Перенести встречу на пятницу.";
    let changed = "Перенести встречу на субботу.";
    let first = store
        .insert_entry(phrase, phrase, "Диктовка", "notepad.exe", 2.)
        .unwrap();
    let next = store
        .insert_entry(phrase, phrase, "Диктовка", "notepad.exe", 2.)
        .unwrap();
    let id = first.to_string();
    ui.set_search_query("нет совпадений".into());
    ui.set_favorites_only(true);
    ui.invoke_search_changed();
    assert!(history::prepare_quick_edit(&ui, &store, &id, "устарело").is_err());
    assert!(ui.get_favorites_only());
    history::prepare_quick_edit(&ui, &store, &id, phrase).unwrap();
    assert!(ui.get_editing() && ui.get_search_query().is_empty() && !ui.get_favorites_only());
    assert_eq!(ui.get_selected_record().id.as_str(), id);
    ui.window().set_size(PhysicalSize::new(940, 592));
    ui.show().unwrap();
    ui.invoke_focus_search();
    ui.window().take_snapshot().unwrap();
    tap(ui.window(), Key::Return.into());
    assert!(ui.get_draft().contains('\n'), "Enter should add a newline");
    assert!(history::prepare_quick_edit(&ui, &store, &next.to_string(), phrase).is_err());
    assert!(ui.get_draft().contains('\n'));
    tap(ui.window(), Key::Escape.into());
    assert!(!ui.get_editing());
    assert_eq!(ui.get_draft(), phrase);
    ui.invoke_focus_search();
    tap(ui.window(), "встречу".into());
    assert_eq!(ui.get_search_query(), "встречу");
    tap(ui.window(), Key::Return.into());
    assert!(ui.get_editing());
    ui.set_draft(changed.into());
    submit(ui.window());
    assert!(!ui.get_editing());
    assert_eq!(
        store.history_entry(first).unwrap().unwrap().final_text,
        changed
    );
    assert_eq!(
        store.history_entry(next).unwrap().unwrap().final_text,
        phrase
    );
    assert!(history::prepare_quick_edit(&ui, &store, &id, phrase).is_err());
    store.delete_entry(first).unwrap();
    assert!(history::prepare_quick_edit(&ui, &store, &id, changed).is_err());
    assert_eq!(ui.get_search_query(), "встречу");
    history::prepare_quick_edit(&ui, &store, &next.to_string(), phrase).unwrap();
    assert_eq!(ui.get_search_query(), "встречу");
    ui.set_draft(changed.into());
    snapshot(&ui, "daily-edit", 940, 592);
    store
        .insert_entry(phrase, phrase, "Диктовка", "notepad.exe", 2.)
        .unwrap();
    ui.invoke_save_edit();
    // Search for a corrected word absent from the raw transcript, beyond page one.
    for _ in 0..65 {
        store
            .insert_entry(phrase, phrase, "Диктовка", "notepad.exe", 2.)
            .unwrap();
    }
    ui.set_search_query("субботу".into());
    ui.invoke_search_changed();
    assert_eq!(ui.get_selected_record().id, next.to_string());
    ui.invoke_begin_edit();
    ui.set_draft("Перенести встречу на среду.".into());
    ui.invoke_save_edit();
    assert!(ui.get_search_query().is_empty());
    assert_eq!(ui.get_selected_record().id, next.to_string());
    assert_eq!(ui.get_draft(), "Перенести встречу на среду.");

    let home = SettingsWindow::new().unwrap();
    recovery::connect_editor(&home, &ui, state, store);
    home.set_active_tab(9);
    recovery::remember(phrase, "", recovery::Delivery::Complete, "", false);
    home.set_last_text(phrase.into());
    home.window().set_size(PhysicalSize::new(936, 672));
    home.show().unwrap();
    home.invoke_edit_result();
    home.window().take_snapshot().unwrap();
    tap(home.window(), Key::Escape.into());
    assert!(!home.get_editing_result());
    assert_eq!(home.get_last_text(), phrase);
    home.invoke_edit_result();
    home.window().take_snapshot().unwrap();
    home.set_result_draft(changed.into());
    submit(home.window());
    assert!(!home.get_editing_result());
    assert_eq!(home.get_last_text(), changed);
    home.hide().unwrap();
    recovery::clear();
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
    assert_eq!(ui.get_quick_step(), 1);
    assert!(!ui.get_options_open() && !ui.get_denoise());
    assert_eq!(ui.get_shortcut(), "Right Alt");
    snapshot(&ui, "quick-model", 850, 600);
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
    assert_eq!(ui.get_quick_step(), 1);
    let weak = ui.as_weak();
    ui.on_choose_shortcut(move |key| weak.unwrap().set_shortcut(key));
    click(740., 257.);
    assert!(ui.get_options_open());
    click(748., 310.);
    click(282., 307.);
    click(401., 307.);
    snapshot(&ui, "quick-custom", 850, 600);
    click(708., 351.);
    assert_eq!(ui.get_shortcut(), "Ctrl+Shift+F9");
    click(485., 310.);
    assert_eq!(ui.get_shortcut(), "F8");
    click(698., 355.);
    click(709., 398.);
    assert_eq!(ui.get_activation(), 1);
    assert!(ui.get_clipboard_only());
    click(281., 436.);
    assert!(ui.get_denoise());
    click(266., 511.);
    assert!(!ui.get_keep_history());
    // Render settled controls for the user guide, after switching the two checkboxes.
    std::thread::sleep(std::time::Duration::from_millis(250));
    slint::platform::update_timers_and_animations();
    snapshot(&ui, "quick-mic", 850, 600);
    ui.set_options_open(false);
    ui.set_model_retry(true);
    ui.set_local_model_status("Загрузка не удалась. Проверьте подключение и свободное место или выберите файлы на компьютере.".into());
    snapshot(&ui, "quick-retry", 850, 600);
    ui.set_options_open(true);
    snapshot(&ui, "quick-retry-options", 850, 600);
    ui.set_model_retry(false);
    ui.set_model_busy(true);
    ui.set_options_open(true);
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
    assert!(panel.get_rnnoise_enabled());
    assert_eq!(panel.get_selected_hotkey(), "F8");
    assert_eq!(panel.get_hotkey_activation(), 1);
    assert_eq!(panel.get_output_mode(), 1);
    assert_eq!(
        hotkey::HotkeyConfig::settings(&Settings::load(&store)).mode,
        hotkey::DictationMode::Toggle
    );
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
    assert!(ui.get_denoise() && !ui.get_options_open());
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
    ui.invoke_start_quick_setup();
    assert_eq!(ui.get_quick_step(), 2);
    assert!(!ui.get_is_testing_mic() && !ui.get_options_open());
    snapshot(&ui, "quick-trial", 850, 600);
    click(336., 553.);
    assert_eq!(ui.get_quick_step(), 1);
    assert!(ui.get_options_open());
    click(752., 550.);
    assert_eq!(ui.get_quick_step(), 2);
    ui.set_trial_status("Нет сигнала. Проверьте микрофон и повторите запись.".into());
    ui.set_mic_device("USB Microphone".into());
    snapshot(&ui, "quick-quiet", 850, 600);
    ui.set_trial_busy(true);
    wizard::finish_quick(&ui, &panel, &store, false, unexpected, &open);
    assert_eq!(ui.get_quick_step(), 2);
    ui.set_trial_busy(false);
    let trial = crate::microphone_test::TRIAL_PHRASE;
    assert_eq!(ui.get_trial_reference(), trial);
    ui.set_trial_status(crate::microphone_test::trial_feedback(trial).into());
    ui.set_trial_text(format!("{trial}.").into());
    snapshot(&ui, "quick-success", 850, 600);
    let activation = ui.get_activation();
    ui.set_shortcut("Right Alt".into());
    ui.set_activation(onboarding::QuickOptions::from_settings(&Settings::default()).activation);
    ui.set_clipboard_only(false);
    ui.set_keep_history(true);
    ui.set_quick_step(1);
    ui.set_options_open(true);
    ui.set_denoise(false);
    snapshot(&ui, "first-defaults", 850, 600);
    ui.set_quick_step(2);
    snapshot(&ui, "first-result", 850, 600);
    let intent = Rc::new(std::cell::Cell::new(None));
    let observed = intent.clone();
    ui.on_finish_quick_setup(move |defer, notepad| observed.set(Some((defer, notepad))));
    click(752., 550.);
    assert_eq!(intent.take(), Some((false, true)));
    click(635., 550.);
    assert_eq!(intent.take(), Some((false, false)));
    ui.set_shortcut("F8".into());
    ui.set_activation(activation);
    ui.set_denoise(true);
    ui.set_clipboard_only(true);
    ui.set_keep_history(false);
    let fresh = HistoryStore::open_in_memory().unwrap();
    wizard::finish_quick(
        &ui,
        &panel,
        &fresh,
        false,
        |saved| {
            assert_eq!(saved.selected_hotkey, "F8");
            assert!(!saved.is_ptt_mode && !saved.hotkey_hold_or_toggle);
            assert_eq!(saved.output_mode, molvi_core::OutputMode::ClipboardOnly);
            assert!(!saved.history_enabled && saved.rnnoise_enabled);
        },
        &open,
    );
    assert!(!onboarding::is_first_run(&fresh));
    assert_eq!(fresh.history_count().unwrap(), 0);
    ui.set_first_setup(false);
    ui.show().unwrap();
    wizard::finish_quick(&ui, &panel, &store, false, unexpected, &open);
    assert!(!ui.window().is_visible() && !opened.get());
    assert_eq!(Settings::load(&store), settings);
    ui.set_quick_setup(false);
    ui.set_use_local_engine(true);
    ui.set_current_step(1);
    snapshot(&ui, "advanced-presets", 850, 600);
    assert!(!ui.get_comp_history());
    assert!(!ui.get_comp_rewind());
    click(300., 382.);
    assert_eq!(ui.get_selected_preset(), 2);
    assert!(ui.get_comp_code_protect());
    assert!(!ui.get_comp_history() && !ui.get_comp_rewind());
    ui.set_comp_rewind(true);
    click(300., 227.);
    assert_eq!(ui.get_selected_preset(), 0);
    assert!(ui.get_comp_rewind() && !ui.get_comp_history());
    ui.set_comp_rewind(false);
    ui.set_advanced_setup(true);
    snapshot(&ui, "advanced-options", 850, 600);
    ui.set_advanced_setup(false);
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
    onboarding::apply_quick_setup(&store, model, "F8", false, false, Default::default())?;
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
    // The main-window button must bypass clipboard and injection even in paste mode.
    let home = application::ApplicationCoordinator {
        history: Arc::new(HistoryStore::open_in_memory()?),
        local: Arc::new(Some(engine.clone())),
    };
    let home_session = SessionCoordinator::default();
    let home_ticket = home_session
        .begin(Settings {
            history_enabled: true,
            ..prefs.clone()
        })
        .unwrap();
    assert!(home_ticket.transition(SessionState::Stopping));
    let context = context::ActiveAppContext {
        process_name: "Molvi Flow".into(),
        category: context::AppCategory::General,
        snapshot: None,
    };
    let result = home
        .complete_audio(&home_ticket, samples.clone(), "RU", &context, None)
        .await
        .unwrap();
    assert!(result.success);
    assert_eq!(result.message, dictation.text);
    let timings = home_ticket.latencies().unwrap();
    assert!(timings.recognition_ms.is_some() && timings.model_wait_ms.is_some());
    assert!(timings.processing_ms.is_some() && timings.output_ms.is_none());
    println!("Local dictation timings: {timings:?}");
    let list = home.history.get_recent(2)?;
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].output_outcome, "В Molvi Flow");
    store.trial_start(true);
    let g = store.trial_generation().unwrap();
    let id = store.insert_entry(&trial, &trial, "RU", "test", 1.)?;
    store.trial_store(g, id, Arc::from(samples.as_slice()));
    assert_eq!(store.trial_mark(id), Some(true));
    let mut trial_settings = prefs.clone();
    trial_settings.history_enabled = true;
    if let Ok(path) = std::env::var("MOLVI_KENLM") {
        trial_settings.kenlm_path = path;
        trial_settings.kenlm_enabled = true;
        trial_settings.ctc_beam = true;
        trial_settings.rnnoise_enabled = true;
        let result =
            coordinator::local_transcribe(Some(engine.clone()), samples.clone(), &trial_settings)
                .await?;
        assert!(!result.trim().is_empty());
    }
    let report = history::compare_trials(&store, &trial_settings, g)?;
    assert!(report.contains("INT8 0/") && report.contains("INT8 + поиск"));
    if trial_settings.kenlm_enabled {
        assert!(report.contains("KenLM") && report.contains("RNNoise"));
        println!("{report}");
    }
    store.trial_start(false);
    store.delete_entry(id)?;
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
