mod diff;

pub(crate) fn comparison_lines(
    before: &str,
    after: &str,
) -> (
    slint::ModelRc<crate::DiffLine>,
    slint::ModelRc<crate::DiffLine>,
) {
    let runs = diff::compare(before, after);
    (
        diff::lines(&runs, diff::DiffKind::Removed),
        diff::lines(&runs, diff::DiffKind::Added),
    )
}
mod restyle;

use crate::{IslandWindow, QuickHistoryWindow, QuickItem};
use molvi_core::{ClipboardInjector, HistoryStore};
use slint::{ComponentHandle, Timer, TimerMode};
use std::{
    cell::Cell,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

fn fragment(text: &str, a: i32, b: i32) -> Option<&str> {
    if a == b {
        return Some(text);
    }
    text.get(a.min(b) as usize..a.max(b) as usize)
}

fn hide(w: &IslandWindow, p: &QuickHistoryWindow) {
    w.set_history_open(false);
    let _ = p.hide();
    p.invoke_clear_result();
    p.set_current(-1);
    p.set_records(Default::default());
    p.set_status("".into());
}

fn allowed(w: &IslandWindow) -> bool {
    w.window().is_visible()
        && w.get_history_enabled()
        && !w.get_is_preparing()
        && !w.get_is_listening()
        && !w.get_is_processing()
}

fn populate(p: &QuickHistoryWindow, result: anyhow::Result<Vec<molvi_core::storage::QuickEntry>>) {
    p.set_empty_text(
        if result.is_ok() {
            "Здесь появятся ваши диктовки"
        } else {
            "Не удалось загрузить историю"
        }
        .into(),
    );
    let icons = p.get_options();
    let rows: Vec<_> = result
        .unwrap_or_default()
        .into_iter()
        .map(|r| {
            let preview = r
                .text
                .chars()
                .take(160)
                .collect::<String>()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            QuickItem {
                id: r.id.to_string().into(),
                time: r.time.into(),
                preview: preview.into(),
                body: r.text.into(),
                icon: crate::styles::icon(&icons, &r.icon),
                badge: r.badge.into(),
            }
        })
        .collect();
    p.set_records(slint::ModelRc::from(rows.as_slice()));
}

pub fn connect(
    w: &IslandWindow,
    store: Arc<HistoryStore>,
    full: Arc<dyn Fn()>,
    settings: Arc<std::sync::Mutex<molvi_core::Settings>>,
    preview: slint::Weak<crate::PreviewWindow>,
) -> anyhow::Result<QuickHistoryWindow> {
    let p = QuickHistoryWindow::new()?;
    restyle::connect(&p, w, store.clone(), settings);
    let weak = p.as_weak();
    p.on_copy_text(move |text, a, b| {
        let Some(p) = weak.upgrade() else { return };
        let status = match fragment(&text, a, b) {
            Some(s) if ClipboardInjector::copy_text(s).is_ok() => {
                if !p.get_result().is_empty() && s == p.get_result().as_str() {
                    p.set_problem("".into());
                }
                if a == b {
                    "Текст скопирован"
                } else {
                    "Фрагмент скопирован"
                }
            }
            _ => "Не удалось скопировать",
        };
        p.set_status(status.into());
    });
    let island = w.as_weak();
    let weak = p.as_weak();
    p.on_dismiss(move || {
        if let (Some(w), Some(p)) = (island.upgrade(), weak.upgrade()) {
            hide(&w, &p)
        }
    });
    let weak = p.as_weak();
    let pending = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let generation = pending.clone();
    w.on_open_history(move || {
        pending.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if let Some(p) = weak.upgrade() {
            p.invoke_dismiss();
        }
        full();
    });
    let island = w.as_weak();
    p.on_open_full(move || {
        if let Some(w) = island.upgrade() {
            w.invoke_open_history()
        }
    });

    // No idle polling or SQL. A new hover invalidates any pending result.
    let track = Rc::new(Timer::default());
    let island = w.as_weak();
    let weak = p.as_weak();
    w.on_request_history(move |open, clicked| {
        use std::sync::atomic::Ordering::Relaxed;
        let token = generation.fetch_add(1, Relaxed).wrapping_add(1);
        let Some(w) = island.upgrade() else { return };
        if !open || !allowed(&w) || (!clicked && !w.get_open_on_hover()) {
            return;
        }
        if w.get_history_open() {
            if clicked {
                if let Some(p) = weak.upgrade() {
                    hide(&w, &p);
                }
            }
            return;
        }
        #[cfg(windows)]
        if !clicked && crate::island::win::left_button_down() {
            return;
        }
        let (query_island, query_weak, store, generation) = (
            island.clone(),
            weak.clone(),
            store.clone(),
            generation.clone(),
        );
        let preview = preview.clone();
        let requested = Instant::now();
        tokio::task::spawn_blocking(move || {
            if generation.load(Relaxed) != token {
                return;
            }
            let rows = store.quick_history();
            let _ = slint::invoke_from_event_loop(move || {
                if generation.load(Relaxed) != token || requested.elapsed() > Duration::from_secs(3)
                {
                    return;
                }
                let (Some(w), Some(p)) = (query_island.upgrade(), query_weak.upgrade()) else {
                    return;
                };
                if !allowed(&w)
                    || (!clicked && (!w.get_open_on_hover() || !w.get_history_hovered()))
                {
                    return;
                }
                populate(&p, rows);
                p.set_styles(w.get_style_buttons());
                p.set_light(w.get_ui_light());
                if show(&p) {
                    w.set_history_open(true);
                    if w.get_is_done() {
                        if let Some(preview) = preview.upgrade() {
                            let _ = preview.hide();
                        }
                    }
                } else {
                    hide(&w, &p);
                }
            });
        });
        let (island, weak) = (island.clone(), weak.clone());
        let last_inside = Cell::new(None::<Instant>);
        let timer = Rc::downgrade(&track);
        track.start(TimerMode::Repeated, Duration::from_millis(40), move || {
            let (Some(w), Some(p)) = (island.upgrade(), weak.upgrade()) else {
                return;
            };
            if !w.get_history_open() {
                if !w.get_history_hovered()
                    && (!clicked || requested.elapsed() > Duration::from_secs(3))
                {
                    if let Some(timer) = timer.upgrade() {
                        timer.stop();
                    }
                }
                return;
            }
            if !allowed(&w) {
                hide(&w, &p);
                return;
            }
            if p.get_busy() || w.get_history_hovered() || inside() {
                last_inside.set(None);
            } else {
                let left = last_inside.get().unwrap_or_else(Instant::now);
                last_inside.set(Some(left));
                let timeout = if !p.get_problem().is_empty() {
                    3000
                } else if !p.get_result().is_empty() {
                    1200
                } else {
                    350
                };
                if left.elapsed() >= Duration::from_millis(timeout) {
                    hide(&w, &p);
                }
            }
        });
    });
    Ok(p)
}

#[cfg(windows)]
const TITLE: &str = "Molvi Quick History";

#[cfg(windows)]
fn show(p: &QuickHistoryWindow) -> bool {
    use crate::island::{island_hwnd, preview_position, win};
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    // Block activation on the initial synchronous ShowWindow as well as future clicks.
    unsafe extern "system" fn no_activate(code: i32, wp: usize, lp: isize) -> isize {
        if code == HCBT_ACTIVATE as i32 {
            return 1;
        }
        unsafe { CallNextHookEx(std::ptr::null_mut(), code, wp, lp) }
    }
    let Some(anchor) = win::window_rect(island_hwnd()) else {
        return false;
    };
    let Some(work) = win::work_area_at(win::cursor()) else {
        return false;
    };
    unsafe {
        let hook = SetWindowsHookExW(
            WH_CBT,
            Some(no_activate),
            std::ptr::null_mut(),
            windows_sys::Win32::System::Threading::GetCurrentThreadId(),
        );
        if hook.is_null() {
            return false;
        }
        let shown = p.show().is_ok();
        UnhookWindowsHookEx(hook);
        if !shown {
            return false;
        }
        let hwnd = crate::find_hwnd_by_title(TITLE);
        let Some(rect) = win::window_rect(hwnd as _) else {
            return false;
        };
        crate::make_overlay_nonactivating(hwnd, WS_EX_TOPMOST);
        let pos = preview_position(anchor, work, (rect.width(), rect.height()), 5);
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            pos.x,
            pos.y,
            0,
            0,
            SWP_NOSIZE | SWP_NOACTIVATE,
        ) != 0
    }
}
#[cfg(windows)]
fn inside() -> bool {
    use crate::island::win;
    if win::left_button_down() {
        return true;
    }
    let c = win::cursor();
    win::window_rect(win::find_island_hwnd(TITLE)).is_some_and(|r| {
        c.x >= r.left - 6 && c.x <= r.right + 6 && c.y >= r.top - 6 && c.y <= r.bottom + 6
    })
}
#[cfg(not(windows))]
fn show(p: &QuickHistoryWindow) -> bool {
    p.show().is_ok()
}
#[cfg(not(windows))]
fn inside() -> bool {
    false
}

/// Native smoke test. Never touches the user's database, hotkeys or clipboard.
#[cfg(all(windows, debug_assertions))]
pub fn native_check() -> anyhow::Result<()> {
    use slint::{platform::WindowEvent, LogicalPosition};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
    let store = Arc::new(HistoryStore::open_in_memory()?);
    store.insert_entry("пример", "Пример текста", "RU", "Demo", 1.)?;
    let w = IslandWindow::new()?;
    w.set_motion(false);
    let p = connect(
        &w,
        store,
        Arc::new(|| {}),
        Default::default(),
        Default::default(),
    )?;
    let result = Rc::new(Cell::new(false));
    let success = result.clone();
    w.show()?;
    let island = w.as_weak();
    let popup = p.as_weak();
    Timer::single_shot(Duration::from_millis(450), move || {
        let w = island.unwrap();
        let initial = unsafe { GetActiveWindow() };
        let click_time = Rc::new(Cell::new(None::<Instant>));
        let started = click_time.clone();
        let probe = Timer::default();
        let observed = popup.clone();
        let measured = Cell::new(false);
        probe.start(TimerMode::Repeated, Duration::from_millis(5), move || {
            if !measured.get() && observed.unwrap().window().is_visible() {
                measured.set(true);
                println!(
                    "click to visible: {} ms",
                    started
                        .get()
                        .expect("history before click")
                        .elapsed()
                        .as_millis()
                );
            }
        });
        w.window().dispatch_event(WindowEvent::PointerMoved {
            position: LogicalPosition::new(54., 19.),
        });
        assert!(!w.get_open_on_hover());
        Timer::single_shot(Duration::from_millis(100), {
            let island = island.clone();
            move || {
                let w = island.unwrap();
                assert!(!w.get_history_open(), "hover must not expose history");
                assert!(w.get_history_hovered());
                println!("hover kept history private");
                click_time.set(Some(Instant::now()));
                w.invoke_activate_history();
            }
        });
        Timer::single_shot(Duration::from_millis(400), move || {
            probe.stop();
            let w = island.unwrap();
            let p = popup.unwrap();
            let active = unsafe { GetActiveWindow() };
            let visible = p.window().is_visible() && w.get_history_open();
            let same = active == initial && active != crate::find_hwnd_by_title(TITLE);
            println!(
                "history visible={visible} active window unchanged={same} hover={}",
                w.get_history_hovered()
            );
            w.window().dispatch_event(WindowEvent::PointerExited);
            Timer::single_shot(Duration::from_millis(650), move || {
                let closed = !p.window().is_visible() && !w.get_history_open();
                println!("closed after leaving={closed}");
                success.set(visible && same && closed);
                let _ = slint::quit_event_loop();
            });
        });
    });
    slint::run_event_loop()?;
    anyhow::ensure!(result.get(), "Quick history smoke check failed");
    Ok(())
}

#[cfg(test)]
pub fn check_panel() {
    use slint::{
        platform::{PointerEventButton, WindowEvent},
        Model, PhysicalSize,
    };
    let p = QuickHistoryWindow::new().unwrap();
    let example="Добрый день! Давайте перенесём встречу на пятницу, 15:00. Пришлите, пожалуйста, обновлённый план до четверга.";
    let rows = [
        ("mail", example),
        (
            "list",
            "Проверить макеты, заказать материалы и согласовать сроки",
        ),
        ("", "Собрание начнётся в десять утра"),
        ("briefcase", "Отправил документы на согласование"),
        ("code", "Обновить описание проекта"),
    ];
    populate(
        &p,
        Ok(rows
            .iter()
            .enumerate()
            .map(|(i, (key, text))| molvi_core::storage::QuickEntry {
                id: i as i64,
                time: format!("18.12 14:2{}", 8 - i),
                text: text.to_string(),
                icon: key.to_string(),
                badge: String::new(),
            })
            .collect()),
    );
    assert_eq!(p.get_records().row_count(), 5);
    let buttons: Vec<_> = [
        ("Чистая речь", "pencil"),
        ("Деловой", "briefcase"),
        ("Технический", "code"),
        ("Кратко", "arrows-minimize"),
        ("Список", "list"),
    ]
    .into_iter()
    .map(|(name, key)| crate::StyleButton {
        name: name.into(),
        icon: crate::styles::icon(&p.get_options(), key),
        badge: "".into(),
    })
    .collect();
    p.set_styles(slint::ModelRc::from(buttons.as_slice()));
    let tapped = Rc::new(Cell::new(-1));
    let tap = tapped.clone();
    p.on_apply_style(move |i| tap.set(i));
    let copied = Rc::new(std::cell::RefCell::new(String::new()));
    let output = copied.clone();
    p.on_copy_text(move |s, a, b| *output.borrow_mut() = fragment(&s, a, b).unwrap().to_string());
    crate::ui_tests::snapshot(&p, "quick-list", 356, 336);
    p.window().set_size(PhysicalSize::new(356, 336));
    p.show().unwrap();
    p.window().take_snapshot().unwrap();
    let gesture = |x, y, end| {
        let position = slint::LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        p.window()
            .dispatch_event(WindowEvent::PointerMoved { position });
        p.window()
            .dispatch_event(WindowEvent::PointerPressed { position, button });
        let position = slint::LogicalPosition::new(end, y);
        p.window()
            .dispatch_event(WindowEvent::PointerMoved { position });
        p.window()
            .dispatch_event(WindowEvent::PointerReleased { position, button });
    };
    gesture(315., 75., 315.);
    assert_eq!(copied.take(), example);
    gesture(235., 118., 235.);
    assert_eq!(tapped.get(), 3, "row={}", p.get_current());
    assert_eq!(p.get_current(), 0);
    p.set_busy(true);
    p.set_active_style(3);
    restyle::check_delivery(&p);
    crate::ui_tests::snapshot(&p, "quick-styled", 356, 336);
    p.show().unwrap();
    p.window().take_snapshot().unwrap();
    gesture(170., 276., 170.);
    assert_eq!(copied.take(), p.get_result().as_str());
    gesture(81., 25., 81.);
    assert_eq!(p.get_view(), 0);
    p.window().take_snapshot().unwrap();
    gesture(293., 276., 293.);
    assert_eq!(copied.take(), example);
    gesture(261., 25., 261.);
    assert_eq!(p.get_view(), 2);
    p.window().take_snapshot().unwrap();
    gesture(293., 276., 293.);
    assert_eq!(copied.take(), p.get_result().as_str());
    gesture(178., 25., 178.);
    assert_eq!(p.get_view(), 1);
    p.set_light(true);
    crate::ui_tests::snapshot(&p, "quick-changes-light", 356, 336);
    p.set_light(false);
    let long = (1..=35)
        .map(|n| format!("Пункт {n}. Согласовать макеты. "))
        .collect::<String>();
    diff::show(&p, &diff::compare(&long, &format!("{long}\nГотово!")));
    p.show().unwrap();
    let scroll = |y| {
        let position = slint::LogicalPosition::new(120., y);
        p.window()
            .dispatch_event(WindowEvent::PointerMoved { position });
        p.window().dispatch_event(WindowEvent::PointerScrolled {
            position,
            delta_x: 0.,
            delta_y: -5000.,
        });
        p.window().take_snapshot().unwrap()
    };
    p.window().take_snapshot().unwrap();
    let start = p.window().take_snapshot().unwrap();
    let first = scroll(90.);
    let second = scroll(178.);
    if let Some(dir) = std::env::var_os("MOLVI_TEST_SNAPSHOTS") {
        for (name, image) in [("start", &start), ("top", &first), ("both", &second)] {
            std::fs::write(
                std::path::PathBuf::from(&dir).join(format!("quick-scroll-{name}-356x336.rgba")),
                image.as_bytes(),
            )
            .unwrap();
        }
    }
    // Compare just the text. Hovering can change scrollbar visibility.
    let text_area = |bytes: &[u8], y: usize| {
        bytes
            .chunks_exact(356 * 4)
            .skip(y)
            .take(52)
            .flat_map(|row| row[16 * 4..326 * 4].iter().copied())
            .collect::<Vec<_>>()
    };
    for (y, moved_first) in [(68, true), (154, false)] {
        let initial = text_area(start.as_bytes(), y);
        let one = text_area(first.as_bytes(), y);
        let both = text_area(second.as_bytes(), y);
        assert_eq!(initial != one, moved_first, "first scroll, y={y}");
        assert_eq!(one != both, !moved_first, "second scroll, y={y}");
    }
    p.invoke_clear_result();
    assert_eq!(p.get_before_changes().row_count(), 0);
    assert_eq!(p.get_after_changes().row_count(), 0);
    p.set_current(-1);
    p.show().unwrap();
    p.window().take_snapshot().unwrap();
    gesture(80., 75., 80.);
    assert_eq!(p.get_current(), 0);
    p.window().take_snapshot().unwrap();
    let edited = Rc::new(Cell::new(None));
    let event = edited.clone();
    p.on_edit_record(move |id, text| event.set(Some((id, text))));
    gesture(256., 24., 256.);
    assert_eq!(edited.take(), Some(("0".into(), example.into())));
    gesture(18., 63., 114.);
    crate::ui_tests::snapshot(&p, "quick-detail", 356, 336);
    p.show().unwrap();
    p.window().take_snapshot().unwrap();
    gesture(18., 63., 114.);
    gesture(115., 276., 115.);
    let part = copied.take();
    assert!(
        !part.is_empty() && part.len() < example.len() && example.contains(&part),
        "{part:?}"
    );
    p.hide().unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selection_is_byte_based_and_reversible() {
        let text = "А🗓б";
        assert_eq!(fragment(text, 6, 2), Some("🗓"));
        assert_eq!(fragment(text, 0, 0), Some(text));
        assert_eq!(fragment(text, 1, 7), None);
    }

    #[test]
    fn latest_ten_skip_errors_and_use_final_text() {
        let db = HistoryStore::open_in_memory().unwrap();
        assert!(db.quick_history().unwrap().is_empty());
        for i in 1..=12 {
            db.insert_entry("raw", &i.to_string(), "RU", "app", 1.)
                .unwrap();
        }
        db.insert_entry("", "", "RU", "app", 1.).unwrap();
        let data = db.quick_history().unwrap();
        assert_eq!(data.len(), 10);
        assert_eq!(data[0].text, "12");
        assert_eq!(data[9].text, "3");
    }
}
