//! In-memory recovery and repeat paste. Only linked edits may update an existing history row.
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
    history_id: Option<i64>,
    revision: u64,
    time: String,
    text: String,
    // The automatic transcript and the undo point for manual edits are distinct.
    raw: Option<String>,
    showing_raw: bool,
    original: Option<String>,
    status: String,
    delivery: Delivery,
    process: String,
    force_local: bool,
    planned: Option<(String, Instant)>,
}
static BUFFER: Mutex<Buffer> = Mutex::new(Buffer {
    history_id: None,
    revision: 0,
    time: String::new(),
    text: String::new(),
    raw: None,
    showing_raw: false,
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

    fn replace(&mut self, text: &str, raw: &str, status: &str, delivery: Delivery) {
        self.invalidate();
        self.text = text.to_owned();
        self.raw = (text != raw && !raw.trim().is_empty()).then(|| raw.to_owned());
        self.showing_raw = false;
        self.history_id = None;
        self.time.clear();
        #[cfg(windows)]
        if !text.is_empty() {
            let mut now: windows_sys::Win32::Foundation::SYSTEMTIME = unsafe { std::mem::zeroed() };
            unsafe { windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut now) };
            self.time = format!("{:02}:{:02}", now.wHour, now.wMinute);
        }
        self.original = None;
        self.status = status.to_owned();
        self.delivery = delivery;
        self.process.clear();
        self.force_local = false;
    }

    fn displayed(&self) -> &str {
        if self.showing_raw {
            self.raw.as_deref().unwrap_or(&self.text)
        } else {
            &self.text
        }
    }

    fn has_alternative(&self) -> bool {
        self.raw.as_ref().is_some_and(|raw| raw != &self.text)
    }

    fn switch_version(&mut self) {
        if self.has_alternative() {
            self.invalidate();
            self.showing_raw = !self.showing_raw;
        }
    }

    fn polish(&mut self, text: String) {
        self.invalidate();
        self.showing_raw = false;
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
        self.showing_raw = false;
        self.text = original;
        self.status = "Исходный текст".into();
        true
    }

    fn history_changed(&mut self, id: i64, old: &str, updated: &str) {
        if self.history_id == Some(id) && self.text == old {
            self.polish(updated.to_owned());
            self.status = "Исправлено в истории".into();
        }
    }

    fn history_deleted(&mut self, id: i64, raw: &str, text: &str) {
        if self.history_id == Some(id) {
            self.replace("", "", "", Delivery::Complete);
        } else if self
            .planned
            .as_ref()
            .is_some_and(|(t, _)| t == text || t == raw)
        {
            self.planned = Some((String::new(), Instant::now()));
        }
    }

    fn partial(&mut self) {
        self.invalidate();
        self.status = "Частичная вставка".into();
        self.delivery = Delivery::Partial;
    }

    fn contains(&self, text: &str) -> bool {
        self.text == text
            || self.original.as_deref() == Some(text)
            || self.raw.as_deref() == Some(text)
    }

    fn needs_confirmation(&self, text: &str) -> bool {
        self.delivery == Delivery::Partial && self.contains(text)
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
        Ok(self.displayed().to_owned())
    }
}

pub fn remember(text: &str, status: &str, delivery: Delivery, process: &str, force_local: bool) {
    remember_linked(None, text, text, status, delivery, process, force_local)
}

pub fn remember_linked(
    id: Option<i64>,
    text: &str,
    raw: &str,
    status: &str,
    delivery: Delivery,
    process: &str,
    force_local: bool,
) {
    if !text.trim().is_empty() {
        let mut b = BUFFER.lock().unwrap();
        b.replace(text, raw, status, delivery);
        b.history_id = id;
        b.process = process.to_owned();
        b.force_local = force_local;
    }
}
pub fn clear() {
    BUFFER
        .lock()
        .unwrap()
        .replace("", "", "", Delivery::Complete);
}
pub fn history_changed(row: &crate::HistoryRecord, text: &str) {
    if let Ok(id) = row.id.parse() {
        BUFFER
            .lock()
            .unwrap()
            .history_changed(id, &row.final_text, text);
    }
}

pub fn history_deleted(row: &crate::HistoryRecord) {
    if let Ok(id) = row.id.parse() {
        BUFFER
            .lock()
            .unwrap()
            .history_deleted(id, &row.raw_text, &row.final_text);
    }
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
                if b.contains(&text) {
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
        "Микрофон отключён"
    } else if settings.hotkey_hold_or_toggle {
        "Нажмите или удерживайте"
    } else if settings.is_ptt_mode {
        "Удерживайте"
    } else {
        "Для старта и остановки нажмите"
    };
    ui.set_home_shortcut(shortcut.into());
    ui.set_home_key(if settings.microphone_enabled {
        settings
            .selected_hotkey
            .replace("Right Alt", "Правый Alt")
            .into()
    } else {
        "".into()
    });
    ui.set_home_mic_enabled(settings.microphone_enabled);
    let home =
        crate::recording::resolve_scenario(settings, store, "Molvi Flow").and_then(|scene| {
            crate::coordinator::home_location(
                settings,
                scene.as_ref(),
                crate::recording::island_mode(island),
            )
        });
    ui.set_home_location(home.unwrap_or("Проверьте настройки").into());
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
    let mut details = Vec::new();
    if let Some(ms) = t.stop_ms {
        details.push(format!("Остановка {ms} мс"));
    }
    if let Some(ms) = t.recognition_ms {
        let mut label = format!("Распознавание {ms} мс");
        if let Some(wait) = t.model_wait_ms {
            label.push_str(&format!(" (из них ожидание модели {wait} мс)"));
        }
        details.push(label);
    }
    if let Some(ms) = t.processing_ms {
        details.push(format!("Обработка {ms} мс"));
    }
    if let Some(ms) = t.output_ms {
        details.push(format!("Вывод {ms} мс"));
    }
    *TIMINGS.lock().unwrap() = [labels.join("   ·   "), details.join("   ·   ")].join("\n");
}

fn linked_row(b: &Buffer, store: &HistoryStore) -> Option<crate::HistoryRecord> {
    let entry = store.history_entry(b.history_id?).ok()??;
    (entry.final_text == b.text).then(|| crate::history::record(entry))
}

fn display_version(ui: &SettingsWindow, b: &Buffer) {
    ui.set_last_text(b.displayed().into());
    ui.set_last_has_raw(b.has_alternative());
    ui.set_last_showing_raw(b.showing_raw);
    ui.set_last_can_restore(!b.showing_raw && b.original.is_some());
}

pub(crate) fn connect_editor(
    ui: &SettingsWindow,
    history: &crate::HistoryWindow,
    state: Arc<Mutex<Settings>>,
    store: Arc<HistoryStore>,
) {
    let weak = ui.as_weak();
    ui.on_last_switch_version(move || {
        let Some(ui) = weak.upgrade() else { return };
        let mut b = BUFFER.lock().unwrap();
        if ui.get_last_busy()
            || ui.get_editing_result()
            || b.displayed() != ui.get_last_text().as_str()
            || !b.has_alternative()
        {
            return;
        }
        b.switch_version();
        ui.set_learn_from("".into());
        display_version(&ui, &b);
        ui.set_settings_status(
            "Для копирования и повтора вставки выбрана показанная версия".into(),
        );
    });
    let revision = std::rc::Rc::new(std::cell::Cell::new(0));
    let editing = revision.clone();
    let weak = ui.as_weak();
    let db = store.clone();
    let prefs = state.clone();
    ui.on_edit_result(move || {
        let Some(ui) = weak.upgrade() else { return };
        let enabled = prefs.lock().unwrap().history_enabled;
        let b = BUFFER.lock().unwrap();
        if ui.get_last_busy() || b.text.is_empty() || b.text != ui.get_last_text().as_str() {
            return;
        }
        let linked = enabled && linked_row(&b, &db).is_some();
        editing.set(b.revision);
        ui.set_can_update_history(linked);
        ui.set_update_history(linked);
        ui.set_learn_from("".into());
        ui.set_result_draft(b.text.as_str().into());
        ui.set_editing_result(true);
    });
    let weak = ui.as_weak();
    let history = history.as_weak();
    let edit_store = store.clone();
    let edit_state = state.clone();
    let saving = revision.clone();
    ui.on_save_result(move || {
        let Some(ui) = weak.upgrade().filter(|ui| ui.get_editing_result()) else {
            return;
        };
        let draft = ui.get_result_draft().to_string();
        if draft.trim().is_empty() {
            ui.set_settings_status("Введите текст или отмените правку".into());
            return;
        }
        let prefs = edit_state.lock().unwrap().clone();
        let mut b = BUFFER.lock().unwrap();
        if b.revision != saving.get() {
            ui.set_settings_status(
                "Текст изменился. Скопируйте правку и откройте результат заново.".into(),
            );
            return;
        }
        let update = ui.get_update_history() && ui.get_can_update_history();
        let mut suggestion = None;
        if b.text != draft {
            if update {
                let Some(row) = linked_row(&b, &edit_store).filter(|_| prefs.history_enabled)
                else {
                    ui.set_can_update_history(false);
                    ui.set_update_history(false);
                    ui.set_settings_status(
                        "Запись недоступна. Можно сохранить только копию на главной.".into(),
                    );
                    return;
                };
                match crate::history::save_correction(&edit_store, &prefs, &row, &draft, false) {
                    Ok(pair) => suggestion = pair,
                    Err(error) => {
                        ui.set_settings_status(error.to_string().into());
                        return;
                    }
                }
            }
            b.polish(draft.clone());
            b.status = "Исправлено вручную".into();
        }
        saving.set(b.revision);
        let app = b.process.clone();
        display_version(&ui, &b);
        drop(b);
        ui.set_result_draft("".into());
        ui.set_editing_result(false);
        ui.set_settings_status(
            if update {
                "Текст обновлён на главной и в истории"
            } else {
                "Изменена только копия на главной"
            }
            .into(),
        );
        if let Some(pair) = suggestion {
            ui.set_learn_from(pair.from.into());
            ui.set_learn_to(pair.to.into());
            ui.set_scope_name(crate::history::scope_label(&app).into());
            ui.set_learn_app(app.into());
            ui.set_learn_count(pair.count as i32);
        }
        if update {
            if let Some(h) = history.upgrade().filter(|h| {
                h.window().is_visible() && !h.get_locked() && h.get_learn_from().is_empty()
            }) {
                crate::history::refresh(&h, &edit_store);
            }
        }
    });
    let saved_rule = std::rc::Rc::new(std::cell::Cell::new(None));
    ui.on_undo_rule({
        let weak = ui.as_weak();
        let db = store.clone();
        let saved = saved_rule.clone();
        move || {
            if let Some(ui) = weak.upgrade().filter(|w| !w.get_learned_rule().is_empty()) {
                ui.set_learned_rule("".into());
                ui.set_settings_status(crate::history::undo_rule(&db, saved.take()).into());
            }
        }
    });
    let weak = ui.as_weak();
    ui.on_learn(move |app| {
        let Some(ui) = weak.upgrade() else { return };
        let prefs = state.lock().unwrap().clone();
        let b = BUFFER.lock().unwrap();
        let Some(id) = b
            .history_id
            .filter(|_| b.revision == revision.get() && !ui.get_learn_from().is_empty())
        else {
            ui.set_learn_from("".into());
            return;
        };
        match crate::history::accept_correction(
            &store,
            &prefs,
            id,
            &b.text,
            ui.get_learn_from().to_string(),
            ui.get_learn_to().to_string(),
            app.to_string(),
        ) {
            Ok((entry, msg)) => {
                ui.set_learned_rule(crate::history::learned_label(&entry).into());
                saved_rule.set(Some(entry));
                ui.set_learn_from("".into());
                ui.set_settings_status(msg.into());
            }
            Err(error) => ui.set_settings_status(error.to_string().into()),
        }
    });
}

pub fn connect(
    ui: &SettingsWindow,
    history: &crate::HistoryWindow,
    island: &IslandWindow,
    state: Arc<Mutex<Settings>>,
    store: Arc<HistoryStore>,
    targets: Arc<Mutex<molvi_core::target::TargetHistory>>,
    sessions: SessionCoordinator,
) -> slint::Timer {
    connect_editor(ui, history, state.clone(), store.clone());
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
            ui.set_learn_from("".into());
            ui.set_last_text("".into());
            ui.set_last_has_raw(false);
            ui.set_last_showing_raw(false);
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
            ui.set_learn_from("".into());
            display_version(&ui, &b);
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
                        display_version(&ui, &b);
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
                    if ui.get_last_text().as_str() != b.displayed() || b.text.is_empty() {
                        ui.set_learn_from("".into());
                    }
                    display_version(&ui, &b);
                    ui.set_last_status(b.status.as_str().into());
                    ui.set_last_time(b.time.as_str().into());
                    ui.set_last_error(b.delivery != Delivery::Complete);
                    ui.set_last_partial(b.delivery == Delivery::Partial);
                    last_revision = Some(b.revision);
                }
            }
            let timings = TIMINGS.lock().unwrap().clone();
            if ui.get_home_timings().as_str() != timings {
                ui.set_home_timings(timings.into());
            }
            if let Some(island) = island.upgrade() {
                let settings = state.lock().unwrap();
                // Only trust model status when the displayed model matches the saved one.
                ui.set_home_model_missing(
                    settings.use_local_engine
                        && !ui.get_local_model_ready()
                        && ui.get_local_asr_model() == settings.local_asr_model.index() as i32,
                );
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
                let revision = (island.get_plan_revision(), island.get_style_slot());
                if previous.as_ref().is_none_or(|(s, m, p, r)| {
                    s != &*settings || *m != mode || *p != pid || *r != revision
                }) {
                    let process = if pid == 0 {
                        String::new()
                    } else {
                        crate::context::ActiveAppContext::for_process(pid).process_name
                    };
                    let mut route = settings.clone();
                    crate::styles::apply(&mut route, island.get_style_slot());
                    refresh_route(&ui, &island, &route, &store, &process);
                    previous = Some((settings.clone(), mode, pid, revision));
                }
                ui.set_home_capturing(sessions.is_capturing());
                ui.set_home_working(!ui.get_home_capturing() && sessions.is_busy());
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
    fn raw_and_edited_versions_survive_output_failure_without_a_history_row() {
        let mut b = Buffer::default();
        let raw = "Пришли, пожалуйста, смету.";
        b.replace("Send the estimate.", raw, "Ошибка вывода", Delivery::Failed);
        b.process = "editor.exe".into();
        b.force_local = true;
        b.planned = Some((b.text.clone(), Instant::now() + Duration::from_secs(30)));
        b.switch_version();
        assert!(b.history_id.is_none());
        assert_eq!(b.displayed(), raw);
        assert!(b.take_for_paste(Instant::now()).is_err());
        assert_eq!(b.take_for_paste(Instant::now()).unwrap(), raw);
        b.switch_version();
        assert_eq!(b.displayed(), "Send the estimate.");
        b.polish("Please send the estimate.".into());
        b.switch_version();
        assert_eq!(b.displayed(), raw);
        b.switch_version();
        assert_eq!(b.displayed(), "Please send the estimate.");
        assert!(b.restore());
        assert_eq!(b.displayed(), "Send the estimate.");
        assert_eq!(b.process, "editor.exe");
        assert!(b.force_local);
        b.switch_version();
        b.replace("", "", "", Delivery::Complete);
        assert!(b.raw.is_none() && !b.showing_raw && !b.restore());
        assert!(b.take_for_paste(Instant::now()).is_err());
    }

    #[test]
    fn raw_only_available_for_a_distinct_transcript_and_cleared_on_replacement_or_deletion() {
        let mut b = Buffer::default();
        b.replace("Перевод", "Исходник", "", Delivery::Partial);
        b.switch_version();
        assert_eq!(b.displayed(), "Исходник");
        assert!(b.needs_confirmation("Исходник"));
        assert!(b.needs_confirmation("Перевод"));
        assert_eq!(b.take_for_paste(Instant::now()), Err(PARTIAL_WARNING));
        b.replace("Итог", "Итог", "", Delivery::Complete);
        assert!(!b.has_alternative() && !b.showing_raw);
        b.replace("Заметка", "  ", "", Delivery::Complete);
        assert!(b.raw.is_none());
        b.replace("Итог", "Исходник", "", Delivery::Complete);
        b.history_id = Some(8);
        b.switch_version();
        b.history_deleted(8, "Исходник", "Итог");
        assert!(b.raw.is_none() && b.displayed().is_empty());
    }

    #[test]
    fn same_text_different_history_ids_never_cross() {
        let mut b = Buffer::default();
        b.replace("Два", "", "", Delivery::Complete);
        b.history_id = Some(2);
        b.history_changed(1, "Два", "Три");
        b.history_deleted(1, "Два", "Два");
        assert_eq!(b.text, "Два");
        b.history_changed(2, "Два", "Три");
        assert_eq!(b.text, "Три");
        b.polish("Мой черновик".into());
        b.history_changed(2, "Три", "Четыре");
        assert_eq!(b.text, "Мой черновик");
        b.history_deleted(2, "Два", "Четыре");
        assert!(b.text.is_empty() && b.history_id.is_none());
    }

    #[test]
    fn planned_paste_expires_without_pasting_an_unrelated_result() {
        let mut b = Buffer::default();
        b.replace("Диктовка", "", "Готово", Delivery::Complete);
        b.planned = Some(("История".into(), Instant::now()));
        assert!(b.take_for_paste(Instant::now()).is_err());
        assert_eq!(b.take_for_paste(Instant::now()).unwrap(), "Диктовка");
        b.planned = Some(("История".into(), Instant::now() + Duration::from_secs(10)));
        assert_eq!(b.take_for_paste(Instant::now()).unwrap(), "История");
        assert_eq!(b.take_for_paste(Instant::now()).unwrap(), "Диктовка");
        b.planned = Some(("История".into(), Instant::now() + Duration::from_secs(10)));
        b.replace("Другая запись", "", "Готово", Delivery::Complete);
        assert!(b.take_for_paste(Instant::now()).is_err());
        b.replace("", "", "", Delivery::Complete);
        assert!(b.take_for_paste(Instant::now()).is_err());
    }

    #[test]
    fn manual_polish_can_restore_without_history_and_keeps_app_restrictions() {
        let mut b = Buffer::default();
        b.replace("Исходник", "Исходник", "Готово", Delivery::Complete);
        assert!(b.raw.is_none());
        b.process = "editor.exe".into();
        b.force_local = true;
        b.polish("Первая правка".into());
        b.polish("Вторая правка".into());
        b.polish("После ИИ".into());
        assert_eq!(b.take_for_paste(Instant::now()).unwrap(), "После ИИ");
        assert!(b.restore());
        assert_eq!(b.text, "Исходник");
        assert!(b.force_local);
        assert_eq!(b.process, "editor.exe");
        assert!(!b.restore());
        b.polish("Итог".into());
        b.history_id = Some(7);
        b.history_deleted(7, "Исходник", "Итог");
        assert!(b.text.is_empty() && !b.restore());
        b.replace("Один", "", "", Delivery::Complete);
        b.polish("Два".into());
        b.replace("Три", "", "", Delivery::Complete);
        assert!(!b.restore());
        assert_eq!(b.text, "Три");
    }

    #[test]
    fn partial_delivery_never_replays_full_text_without_an_explicit_plan() {
        let mut b = Buffer::default();
        b.replace(
            "Весь текст",
            "",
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
        b.replace("Свежая запись", "", "", Delivery::Complete);
        assert_eq!(b.take_for_paste(Instant::now()).unwrap(), "Свежая запись");
        b.partial();
        assert_eq!(b.take_for_paste(Instant::now()), Err(PARTIAL_WARNING));
    }
}
