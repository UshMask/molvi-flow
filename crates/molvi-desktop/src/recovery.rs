//! Explicit recovery and repeat paste. No disk, clipboard reads or automatic retry.
use crate::{IslandWindow, PreviewWindow, SettingsWindow};
use molvi_core::{
    output::OutputResult, session::SessionCoordinator, target::TargetWindow, ClipboardInjector,
    HistoryStore, HudAction, OutputMode, Refiner, Settings,
};
use slint::{ComponentHandle, Weak};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum Delivery {
    #[default]
    Complete,
    Failed,
    Partial,
}

const PARTIAL_WARNING: &str =
    "Часть текста могла попасть в поле. Проверьте его и скопируйте нужный фрагмент на главной.";

#[derive(Default)]
struct Buffer {
    revision: u64,
    text: String,
    original: Option<String>,
    status: String,
    delivery: Delivery,
    process: String,
    force_local: bool,
    planned: Option<(String, Instant)>,
}
static BUFFER: Mutex<Buffer> = Mutex::new(Buffer {
    revision: 0,
    text: String::new(),
    original: None,
    status: String::new(),
    delivery: Delivery::Complete,
    process: String::new(),
    force_local: false,
    planned: None,
});

impl Buffer {
    fn invalidate(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        if self.planned.is_some() {
            // A stale request must never silently paste a different dictation.
            self.planned = Some((String::new(), Instant::now()));
        }
    }

    fn replace(&mut self, text: &str, status: &str, delivery: Delivery) {
        self.invalidate();
        self.text = text.to_owned();
        self.original = None;
        self.status = status.to_owned();
        self.delivery = delivery;
        self.process.clear();
        self.force_local = false;
    }

    fn polish(&mut self, text: String) {
        self.invalidate();
        let previous = std::mem::replace(&mut self.text, text);
        // Keep the first input, even after several consecutive refinements.
        // App restrictions and the partial-delivery warning stay in effect.
        self.original.get_or_insert(previous);
        self.status = "После обработки".into();
    }

    fn restore(&mut self) -> bool {
        let Some(original) = self.original.take() else {
            return false;
        };
        self.invalidate();
        self.text = original;
        self.status = "Исходный текст".into();
        true
    }

    fn forget_if_matches(&mut self, text: &str) {
        if self.text == text || self.original.as_deref() == Some(text) {
            self.replace("", "", Delivery::Complete);
        } else if self.planned.as_ref().is_some_and(|(t, _)| t == text) {
            self.planned = Some((String::new(), Instant::now()));
        }
    }

    fn partial(&mut self) {
        self.invalidate();
        self.status = "Частичная вставка".into();
        self.delivery = Delivery::Partial;
    }

    fn needs_confirmation(&self, text: &str) -> bool {
        self.delivery == Delivery::Partial
            && (self.text == text || self.original.as_deref() == Some(text))
    }

    fn take_for_paste(&mut self, now: Instant) -> Result<String, &'static str> {
        if let Some((text, until)) = self.planned.take() {
            if now >= until {
                return Err("Время вставки истекло. Выберите текст ещё раз.");
            }
            return Ok(text);
        }
        if self.text.is_empty() {
            return Err("Пока нет текста для повторной вставки");
        }
        if self.delivery == Delivery::Partial {
            return Err(PARTIAL_WARNING);
        }
        Ok(self.text.clone())
    }
}

pub fn remember(text: &str, status: &str, delivery: Delivery, process: &str, force_local: bool) {
    if !text.trim().is_empty() {
        let mut b = BUFFER.lock().unwrap();
        b.replace(text, status, delivery);
        b.process = process.to_owned();
        b.force_local = force_local;
    }
}
pub fn clear() {
    BUFFER.lock().unwrap().replace("", "", Delivery::Complete);
}
pub fn forget_if_matches(text: &str) {
    BUFFER.lock().unwrap().forget_if_matches(text);
}
pub fn prepare_paste(text: String) -> String {
    if text.trim().is_empty() {
        return "Выберите непустой текст".into();
    }
    let (revision, confirm) = {
        let b = BUFFER.lock().unwrap();
        (b.revision, b.needs_confirmation(&text))
    };
    if confirm && !crate::retention::confirm(
        "В поле уже может быть часть текста. Повтор вставит весь текст и может создать дубликат. Вы проверили поле и хотите вставить всё?",
    ) {
        return "Повторная вставка отменена".into();
    }
    let mut b = BUFFER.lock().unwrap();
    if b.revision != revision {
        return "Результат изменился. Выберите текст ещё раз.".into();
    }
    b.planned = Some((text, Instant::now() + Duration::from_secs(30)));
    "Перейдите в нужное поле и нажмите Alt + Shift + V в течение 30 секунд".into()
}

pub fn paste(
    sessions: &SessionCoordinator,
    target: TargetWindow,
    keep: bool,
    island: Weak<IslandWindow>,
    preview: Weak<PreviewWindow>,
) {
    let Some(lease) = sessions.begin_selection() else {
        return;
    };
    if !target.is_external() || !target.is_foreground() {
        return crate::show_error(
            &island,
            &preview,
            "Сначала выберите поле ввода в другом приложении",
        );
    }
    let next = BUFFER.lock().unwrap().take_for_paste(Instant::now());
    let text = match next {
        Ok(t) => t,
        Err(e) => return crate::show_error(&island, &preview, e),
    };
    tokio::spawn(async move {
        let _lease = lease;
        let msg = match molvi_core::output::deliver(&text, OutputMode::Paste, keep, target).await {
            Ok(OutputResult::InputSent | OutputResult::Copied) => return,
            Ok(OutputResult::CopiedFallback(reason)) => reason,
            Ok(OutputResult::PartiallyInserted { .. }) => {
                let mut b = BUFFER.lock().unwrap();
                if b.text == text || b.original.as_deref() == Some(text.as_str()) {
                    b.partial();
                }
                "Часть текста могла попасть в поле. Проверьте его перед повтором.".into()
            }
            Err(e) => format!("Проверьте поле перед повтором. {e}"),
        };
        crate::show_error(&island, &preview, &msg);
    });
}

fn refresh_route(
    ui: &SettingsWindow,
    island: &IslandWindow,
    settings: &Settings,
    store: &HistoryStore,
    process: &str,
) {
    let scenario = crate::recording::resolve_scenario(settings, store, process);
    let shortcut = if !settings.microphone_enabled {
        "Микрофон отключён".to_owned()
    } else if settings.hotkey_hold_or_toggle {
        format!("Нажмите или удерживайте {}", settings.selected_hotkey)
    } else if settings.is_ptt_mode {
        format!("Удерживайте {}", settings.selected_hotkey)
    } else {
        format!(
            "Нажмите {} для старта и остановки",
            settings.selected_hotkey
        )
    };
    ui.set_home_shortcut(shortcut.into());
    let scenario = match scenario {
        Ok(value) => value,
        Err(error) => {
            ui.set_home_scenario("Сценарий недоступен".into());
            ui.set_home_route(error.to_string().into());
            return;
        }
    };
    let name = scenario
        .as_ref()
        .map(|s| s.name.as_str())
        .unwrap_or("Общие настройки");
    let label = if process.is_empty() {
        name.to_string()
    } else {
        format!("{name}  ·  {process}")
    };
    ui.set_home_scenario(label.into());
    let route = crate::coordinator::route_label(
        settings,
        scenario.as_ref(),
        crate::recording::island_mode(island),
    );
    ui.set_home_route(route.into());
}

static TIMINGS: Mutex<String> = Mutex::new(String::new());

pub fn update_timings(t: molvi_core::session::Latencies) {
    let mut labels = vec![];
    if let Some(n) = t.ready_ms {
        labels.push(format!("Старт {n} мс"))
    }
    if let Some(n) = t.draft_ms {
        labels.push(format!("Первый черновик {n} мс"))
    }
    if let Some(n) = t.final_ms {
        labels.push(format!("После остановки {n} мс"))
    }
    *TIMINGS.lock().unwrap() = labels.join("   ·   ");
}

pub fn connect(
    ui: &SettingsWindow,
    island: &IslandWindow,
    state: Arc<Mutex<Settings>>,
    store: Arc<HistoryStore>,
    targets: Arc<Mutex<molvi_core::target::TargetHistory>>,
) -> slint::Timer {
    let weak = ui.as_weak();
    ui.on_last_copy(move || {
        if let Some(ui) = weak.upgrade() {
            let text = ui.get_last_text();
            if text.trim().is_empty() {
                return;
            }
            ui.set_settings_status(match ClipboardInjector::copy_text(&text) {
                Ok(()) => "Скопировано".into(),
                Err(e) => e.to_string().into(),
            });
        }
    });
    let weak = ui.as_weak();
    ui.on_last_paste(move || {
        if let Some(ui) = weak.upgrade() {
            ui.set_settings_status(prepare_paste(ui.get_last_text().to_string()).into());
        }
    });
    let weak = ui.as_weak();
    ui.on_last_clear(move || {
        clear();
        if let Some(ui) = weak.upgrade() {
            ui.set_last_text("".into());
            ui.set_last_can_restore(false);
            ui.set_last_partial(false);
            ui.set_settings_status("Очищена только оперативная память".into());
        }
    });
    let weak = ui.as_weak();
    ui.on_last_restore(move || {
        let Some(ui) = weak.upgrade() else { return };
        let mut b = BUFFER.lock().unwrap();
        if !ui.get_last_busy() && b.text == ui.get_last_text().as_str() && b.restore() {
            ui.set_last_text(b.text.as_str().into());
            ui.set_last_can_restore(false);
            ui.set_settings_status("Исходный текст восстановлен".into());
        }
    });
    let weak = ui.as_weak();
    let refine_state = state.clone();
    let refine_store = store.clone();
    ui.on_last_polish(move || {
        let Some(ui) = weak.upgrade() else { return };
        if ui.get_last_busy() {
            return;
        }
        let text = ui.get_last_text().to_string();
        let (revision, process, force_local) = {
            let b = BUFFER.lock().unwrap();
            if b.text != text || text.trim().is_empty() {
                return;
            }
            (b.revision, b.process.clone(), b.force_local)
        };
        if !crate::retention::confirm(
            "Передать этот текст выбранной модели для улучшения? Модель может работать в облаке.",
        ) {
            return;
        }
        ui.set_last_busy(true);
        ui.set_settings_status("Обработка текста…".into());
        let weak = weak.clone();
        let refiner = crate::hud::KeyringRefiner {
            guidance: "Сохрани смысл и язык текста".into(),
            settings: refine_state.clone(),
            store: refine_store.clone(),
            process,
            force_local,
        };
        tokio::spawn(async move {
            let result = refiner.refine(HudAction::FixAndPolish, &text).await;
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = weak.upgrade() else { return };
                ui.set_last_busy(false);
                let mut b = BUFFER.lock().unwrap();
                if revision != b.revision {
                    ui.set_settings_status("Результат изменился, обработка отменена".into());
                    return;
                }
                ui.set_settings_status(match result {
                    Ok(t) if !t.trim().is_empty() => {
                        b.polish(t);
                        ui.set_last_text(b.text.as_str().into());
                        ui.set_last_can_restore(true);
                        "Готово. Исходный текст можно вернуть до замены, очистки или выхода.".into()
                    }
                    Ok(_) => "Модель вернула пустой ответ".into(),
                    Err(e) => e.to_string().into(),
                });
            });
        });
    });
    let weak = ui.as_weak();
    let island = island.as_weak();
    let timer = slint::Timer::default();
    let mut previous = None;
    let mut last_revision = None;
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(250),
        move || {
            {
                let mut buffer = BUFFER.lock().unwrap();
                if let Some((text, until)) = &mut buffer.planned {
                    if Instant::now() >= *until && !text.is_empty() {
                        *text = String::new();
                    }
                }
            }
            let Some(ui) = weak.upgrade() else { return };
            if !ui.window().is_visible() || ui.get_active_tab() != 9 {
                previous = None;
                if last_revision.take().is_some() {
                    ui.set_last_text("".into());
                }
                return;
            }
            {
                let b = BUFFER.lock().unwrap();
                if last_revision != Some(b.revision) {
                    ui.set_last_text(b.text.as_str().into());
                    ui.set_last_status(b.status.as_str().into());
                    ui.set_last_error(b.delivery != Delivery::Complete);
                    ui.set_last_partial(b.delivery == Delivery::Partial);
                    ui.set_last_can_restore(b.original.is_some());
                    last_revision = Some(b.revision);
                }
            }
            let timings = TIMINGS.lock().unwrap().clone();
            if ui.get_home_timings().as_str() != timings {
                ui.set_home_timings(timings.into());
            }
            if let Some(island) = island.upgrade() {
                let settings = state.lock().unwrap();
                let mode = crate::recording::island_mode(&island);
                let pid = if settings.context_app {
                    targets
                        .lock()
                        .unwrap()
                        .observe(TargetWindow::current())
                        .process_id()
                } else {
                    0
                };
                let revision = island.get_plan_revision();
                if previous.as_ref().is_none_or(|(s, m, p, r)| {
                    s != &*settings || *m != mode || *p != pid || *r != revision
                }) {
                    let process = if pid == 0 {
                        String::new()
                    } else {
                        crate::context::ActiveAppContext::for_process(pid).process_name
                    };
                    refresh_route(&ui, &island, &settings, &store, &process);
                    previous = Some((settings.clone(), mode, pid, revision));
                }
                ui.set_home_activity(
                    if island.get_is_listening() {
                        "Идёт запись"
                    } else if island.get_is_processing() {
                        "Обработка"
                    } else if island.get_is_preparing() {
                        "Подготовка"
                    } else {
                        ""
                    }
                    .into(),
                );
            }
        },
    );
    timer
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn planned_paste_expires_without_pasting_an_unrelated_result() {
        let mut b = Buffer::default();
        b.replace("Диктовка", "Готово", Delivery::Complete);
        b.planned = Some(("История".into(), Instant::now()));
        assert!(b.take_for_paste(Instant::now()).is_err());
        assert_eq!(b.take_for_paste(Instant::now()).unwrap(), "Диктовка");
        b.planned = Some(("История".into(), Instant::now() + Duration::from_secs(10)));
        assert_eq!(b.take_for_paste(Instant::now()).unwrap(), "История");
        assert_eq!(b.take_for_paste(Instant::now()).unwrap(), "Диктовка");
        b.planned = Some(("История".into(), Instant::now() + Duration::from_secs(10)));
        b.replace("Другая запись", "Готово", Delivery::Complete);
        assert!(b.take_for_paste(Instant::now()).is_err());
        b.replace("", "", Delivery::Complete);
        assert!(b.take_for_paste(Instant::now()).is_err());
    }

    #[test]
    fn manual_polish_can_restore_without_history_and_keeps_app_restrictions() {
        let mut b = Buffer::default();
        b.replace("Исходник", "Готово", Delivery::Complete);
        b.process = "editor.exe".into();
        b.force_local = true;
        b.polish("Первая версия".into());
        b.polish("Вторая версия".into());
        assert_eq!(b.take_for_paste(Instant::now()).unwrap(), "Вторая версия");
        assert!(b.restore());
        assert_eq!(b.text, "Исходник");
        assert!(b.force_local);
        assert_eq!(b.process, "editor.exe");
        assert!(!b.restore());
        b.polish("Итог".into());
        b.forget_if_matches("Исходник");
        assert!(b.text.is_empty() && !b.restore());
        b.replace("Один", "", Delivery::Complete);
        b.polish("Два".into());
        b.replace("Три", "", Delivery::Complete);
        assert!(!b.restore());
        assert_eq!(b.text, "Три");
    }

    #[test]
    fn partial_delivery_never_replays_full_text_without_an_explicit_plan() {
        let mut b = Buffer::default();
        b.replace(
            "Весь текст",
            "Перевод недоступен · Частичная вставка",
            Delivery::Partial,
        );
        assert_eq!(b.take_for_paste(Instant::now()), Err(PARTIAL_WARNING));
        b.polish("Новый итог".into());
        assert!(b.needs_confirmation("Весь текст"));
        assert!(b.needs_confirmation("Новый итог"));
        assert!(b.restore());
        assert!(b.take_for_paste(Instant::now()).is_err());
        b.planned = Some((b.text.clone(), Instant::now() + Duration::from_secs(30)));
        assert_eq!(b.take_for_paste(Instant::now()).unwrap(), "Весь текст");
        assert!(b.take_for_paste(Instant::now()).is_err());
        b.replace("Свежая запись", "", Delivery::Complete);
        assert_eq!(b.take_for_paste(Instant::now()).unwrap(), "Свежая запись");
        b.partial();
        assert_eq!(b.take_for_paste(Instant::now()), Err(PARTIAL_WARNING));
    }
}
