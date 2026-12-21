//! Dictation history. The visible row owns its immutable database ID. A new
//! dictation must never shift the meaning of the user's selection.
use crate::{HistoryRecord, HistoryWindow};
use anyhow::{ensure, Result};
use molvi_core::{
    dictionary::DictionaryEntry, storage::HistoryFilter, ClipboardInjector, HistoryEntry,
    HistoryStore, HudAction, Refiner, Settings,
};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::{
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

const PAGE_SIZE: i32 = 60;

fn filter(ui: &HistoryWindow) -> HistoryFilter {
    HistoryFilter {
        query: ui.get_search_query().to_string(),
        application: ui.get_application_filter().to_string(),
        date_prefix: ui.get_date_filter().to_string(),
        favorites_only: ui.get_favorites_only(),
    }
}

pub(crate) fn record(e: HistoryEntry) -> HistoryRecord {
    HistoryRecord {
        id: e.id.to_string().into(),
        timestamp: e.timestamp.into(),
        mode: e.mode.into(),
        app_label: scope_label(&e.target_app).into(),
        target_app: e.target_app.into(),
        output_outcome: e.output_outcome.into(),
        metadata: e.metadata.summary().into(),
        local_only: e.metadata.local_only,
        scene: e.metadata.scene.into(),
        raw_text: e.raw_text.into(),
        final_text: e.final_text.into(),
        duration: format!("{:.1} с", e.duration_seconds).into(),
        favorite: e.favorite,
    }
}

pub fn refresh(ui: &HistoryWindow, store: &HistoryStore) {
    load(ui, store, "");
}

/// Resolve an island snapshot by ID and text, never by its position in the list.
/// Leave the current editor and filters intact on failure.
pub(crate) fn prepare_quick_edit(
    ui: &HistoryWindow,
    store: &HistoryStore,
    id: &str,
    expected: &str,
) -> Result<()> {
    ensure!(!ui.get_locked(), "Сначала завершите действие в истории.");
    let id: i64 = id.parse()?;
    let count = ui.get_limit().max(PAGE_SIZE) as usize;
    let mut entries = store.local_history_page(&filter(ui), None, count + 1, false)?;
    let reset = !entries.iter().take(count).any(|e| e.id == id);
    if reset {
        entries = store.local_history_page(&HistoryFilter::default(), None, count + 1, false)?;
    }
    let entry = entries
        .iter()
        .take(count)
        .find(|e| e.id == id)
        .ok_or_else(|| anyhow::anyhow!("Запись недоступна. Обновите список."))?;
    ensure!(
        entry.final_text == expected,
        "Текст изменился. Откройте запись заново."
    );
    let selected = record(entry.clone());
    if reset {
        ui.set_search_query("".into());
        ui.set_application_filter("".into());
        ui.set_date_filter("".into());
        ui.set_favorites_only(false);
    }
    ui.set_more_available(entries.len() > count);
    ui.set_records(ModelRc::new(VecModel::from(
        entries
            .into_iter()
            .take(count)
            .map(record)
            .collect::<Vec<_>>(),
    )));
    ui.invoke_select_record(selected);
    ui.invoke_begin_edit();
    Ok(())
}

fn load(ui: &HistoryWindow, store: &HistoryStore, message: &str) {
    load_page(ui, store, message, false);
}

fn load_page(ui: &HistoryWindow, store: &HistoryStore, message: &str, after_edit: bool) {
    trial_status(ui, store);
    let count = ui.get_limit().max(PAGE_SIZE) as usize;
    let selected_id = ui.get_selected_record().id;
    let mut records = Vec::new();
    let mut status = message.to_owned();
    match store.local_history_page(&filter(ui), None, count + 1, false) {
        Ok(entries) => records.extend(entries.into_iter().map(record)),
        Err(error) => status = format!("Не удалось обновить историю. {error}"),
    }
    ui.set_more_available(records.len() > count);
    records.truncate(count);
    // An edited search hit can fall outside the newest page once we clear the query.
    // Keep that record visible without loading every intervening page.
    if after_edit && !records.iter().any(|r| r.id == selected_id) {
        if !ui.get_search_query().is_empty() {
            ui.set_search_query("".into());
            load_page(
                ui,
                store,
                "Правка сохранена. Поиск сброшен, чтобы показать исправленный текст.",
                true,
            );
            return;
        }
        if let Ok(id) = selected_id.parse::<i64>() {
            if let Ok(rows) = store.local_history_page(&filter(ui), id.checked_add(1), 1, false) {
                if let Some(entry) = rows.into_iter().find(|e| e.id == id) {
                    records.insert(0, record(entry));
                }
            }
        }
    }
    let selected = records.iter().find(|r| r.id == selected_id).or_else(|| {
        if after_edit {
            None
        } else {
            records.first()
        }
    });
    ui.invoke_select_record(selected.cloned().unwrap_or_default());
    ui.set_records(ModelRc::new(VecModel::from(records)));
    ui.set_status_message(status.into());
}

// Stream the entire matching result in bounded batches. Never replace existing
// files, including repeated exports in the same second.
fn export(store: &HistoryStore, filter: &HistoryFilter, dir: &Path) -> Result<(PathBuf, usize)> {
    let mut page = store.local_history_page(filter, None, 100, true)?;
    ensure!(!page.is_empty(), "Нет записей для экспорта");
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_millis();
    let path = dir.join(format!("Molviflow_History_{timestamp}.txt"));
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    let mut writer = BufWriter::new(file);
    let mut count = 0;
    loop {
        for entry in &page {
            write!(
                writer,
                "[{} UTC] {} ({} | {:.1} с)\r\n{}\r\n\r\n",
                entry.timestamp,
                entry.target_app,
                entry.mode,
                entry.duration_seconds,
                entry.final_text
            )?;
            count += 1;
        }
        if page.len() < 100 {
            break;
        }
        page = store.local_history_page(filter, page.last().map(|e| e.id), 100, true)?;
    }
    writer.flush()?;
    Ok((path, count))
}

/// Suggest one small, unambiguous change only. No global keyboard hooks,
/// clipboard monitoring or automatic harvesting of full sentences.
pub(crate) fn correction(before: &str, after: &str) -> Option<(String, String)> {
    if before.contains(['@', '/', '\\', '`']) || after.contains(['@', '/', '\\', '`']) {
        return None;
    }
    fn words(text: &str) -> Vec<&str> {
        text.split_whitespace()
            .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()))
            .filter(|w| !w.is_empty())
            .collect()
    }
    let old = words(before);
    let new = words(after);
    let prefix = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let (old, new) = (&old[prefix..], &new[prefix..]);
    let suffix = old
        .iter()
        .rev()
        .zip(new.iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let (from, to) = (&old[..old.len() - suffix], &new[..new.len() - suffix]);
    let safe = |words: &[&str]| {
        (1..=2).contains(&words.len())
            && words.iter().all(|word| {
                word.chars().count() <= 48 && word.chars().all(|c| c.is_alphabetic() || c == '-')
            })
    };
    if !safe(from) || !safe(to) || (from.len() == 2 && to.len() == 2) {
        return None;
    }
    Some((from.join(" "), to.join(" ")))
}

pub(crate) fn private_record(
    store: &HistoryStore,
    settings: &Settings,
    row: &HistoryRecord,
) -> Result<bool> {
    if row.local_only
        || crate::recording::resolve_scenario(settings, store, &row.target_app)?
            .is_some_and(|s| s.local_only)
    {
        return Ok(true);
    }
    // Older rows recorded only the display name. A deleted / renamed scenario
    // cannot establish outbound permission; preserve the local restriction.
    if row.scene.is_empty() || row.scene == "Legacy" {
        return Ok(false);
    }
    let scenes = store.scenarios()?;
    let mut matched = scenes
        .iter()
        .filter(|s| s.name == row.scene.as_str())
        .peekable();
    Ok(matched.peek().is_none() || matched.any(|s| s.local_only))
}

pub(crate) fn may_suggest(
    store: &HistoryStore,
    settings: &Settings,
    row: &HistoryRecord,
    automatic: bool,
) -> bool {
    if automatic
        || !settings.history_enabled
        || molvi_core::context::excluded(settings, &row.target_app)
    {
        return false;
    }
    !settings.pass_vocab_to_llm || !private_record(store, settings, row).unwrap_or(true)
}

pub(crate) struct Suggestion {
    pub from: String,
    pub to: String,
    pub count: usize,
}

/// Both editors use the same privacy gate, comparison and optimistic write.
pub(crate) fn save_correction(
    store: &HistoryStore,
    settings: &Settings,
    row: &HistoryRecord,
    text: &str,
    automatic: bool,
) -> Result<Option<Suggestion>> {
    let pair = may_suggest(store, settings, row, automatic)
        .then(|| correction(&row.final_text, text))
        .flatten();
    let count = store.update_history_correction(
        row.id.parse()?,
        &row.final_text,
        text,
        pair.as_ref().map(|(from, to)| (from.as_str(), to.as_str())),
    )?;
    Ok(pair.map(|(from, to)| Suggestion { from, to, count }))
}

pub(crate) fn scope_label(app: &str) -> String {
    match app.trim().to_ascii_lowercase().as_str() {
        "" | "unknown.exe" | "unknown" | "default" => "",
        "notepad.exe" => "Блокнот",
        "winword.exe" => "Microsoft Word",
        "excel.exe" => "Microsoft Excel",
        "outlook.exe" | "olk.exe" => "Outlook",
        "code.exe" => "VS Code",
        "msedge.exe" => "Microsoft Edge",
        "chrome.exe" => "Google Chrome",
        "firefox.exe" => "Firefox",
        "telegram.exe" => "Telegram",
        "codex.exe" => "Codex",
        "cursor.exe" => "Cursor",
        "chatgpt.exe" => "ChatGPT",
        _ => app.trim(),
    }
    .to_owned()
}

pub(crate) fn learned_label(entry: &DictionaryEntry) -> String {
    let scope = if entry.application.is_empty() {
        "Все приложения".to_owned()
    } else {
        scope_label(&entry.application)
    };
    format!("{} → {}  ·  {scope}", entry.source, entry.replacement)
}

pub(crate) fn undo_rule(store: &HistoryStore, entry: Option<DictionaryEntry>) -> String {
    match entry {
        Some(rule) => match store.undo_dictionary_addition(&rule) {
            Ok(()) => "Замена удалена из словаря. Правка текста сохранена.".into(),
            Err(err) => err.to_string(),
        },
        None => "Откройте словарь для изменения правила.".into(),
    }
}

pub(crate) fn accept_correction(
    store: &HistoryStore,
    settings: &Settings,
    id: i64,
    expected: &str,
    from: String,
    to: String,
    app: String,
) -> Result<(DictionaryEntry, &'static str)> {
    let row = record(
        store
            .history_entry(id)?
            .ok_or_else(|| anyhow::anyhow!("Запись удалена"))?,
    );
    ensure!(
        row.final_text == expected && (app.is_empty() || row.target_app == app.as_str()),
        "Запись изменилась. Откройте её заново."
    );
    ensure!(
        may_suggest(store, settings, &row, false),
        "Настройки приватности изменились. Замена не добавлена."
    );
    ensure!(
        app.is_empty() || !scope_label(&app).is_empty(),
        "Приложение не определено."
    );
    let entry = remember(store, from, to, app)?;
    let message = if settings.fix_terms_by_rules {
        "Замена добавлена в словарь"
    } else {
        "Замена сохранена. Для применения включите автозамену по словарю."
    };
    Ok((entry, message))
}

pub(crate) fn remember(
    store: &HistoryStore,
    source: String,
    replacement: String,
    application: String,
) -> Result<DictionaryEntry> {
    let mut entry = DictionaryEntry {
        id: 0,
        kind: "correction".into(),
        source,
        replacement,
        application,
        language: String::new(),
        enabled: true,
    };
    entry.validate()?;
    ensure!(
        !store.dictionary_entries()?.iter().any(|e| {
            e.source.to_lowercase() == entry.source.to_lowercase()
                && e.application.eq_ignore_ascii_case(&entry.application)
                && e.language.is_empty()
        }),
        "Для этого слова уже есть запись. Измените её в словаре."
    );
    entry.id = store.save_dictionary_entry(&entry)?;
    Ok(entry)
}

fn process(ui: &HistoryWindow, store: Arc<HistoryStore>, settings: Settings, translate: bool) {
    let selected = ui.get_selected_record();
    let force_local = match private_record(&store, &settings, &selected) {
        Ok(local) => local,
        Err(_) => {
            ui.set_status_message(
                "Не удалось проверить ограничения сценария. Обработка отменена.".into(),
            );
            return;
        }
    };
    let action = if translate {
        HudAction::Translate
    } else {
        HudAction::FixAndPolish
    };
    let text = if translate {
        selected.final_text
    } else {
        selected.raw_text
    };
    let refiner = crate::hud::KeyringRefiner {
        process: selected.target_app.to_string(),
        force_local,
        guidance: settings.ai_prompt.clone(),
        settings: Arc::new(Mutex::new(settings)),
        store,
    };
    let weak = ui.as_weak();
    ui.set_processing(true);
    ui.set_status_message("Обработка текста…".into());
    let generation = ui.get_generation();
    tokio::spawn(async move {
        let result = refiner.refine(action, &text).await;
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            if generation != ui.get_generation() || !ui.get_processing() {
                return;
            }
            ui.set_processing(false);
            match result {
                Ok(updated) if !updated.trim().is_empty() => {
                    ui.set_draft(updated.into());
                    ui.set_editing(true);
                    ui.set_automatic(true);
                    ui.set_status_message(
                        "Проверьте новый текст. Исходная диктовка сохранится.".into(),
                    );
                }
                Ok(_) => ui.set_status_message("Модель вернула пустой текст".into()),
                Err(error) => ui.set_status_message(error.to_string().into()),
            }
        });
    });
}

pub fn connect(ui: &HistoryWindow, store: Arc<HistoryStore>, settings: Arc<Mutex<Settings>>) {
    connect_trials(ui, store.clone(), settings.clone());
    ui.on_search_changed({
        let weak = ui.as_weak();
        let store = store.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_limit(PAGE_SIZE);
                refresh(&ui, &store);
            }
        }
    });
    ui.on_refresh_history({
        let weak = ui.as_weak();
        let store = store.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                refresh(&ui, &store);
            }
        }
    });
    ui.on_copy_record({
        let weak = ui.as_weak();
        move |text| {
            if let Some(ui) = weak.upgrade() {
                ui.set_status_message(match ClipboardInjector::copy_text(&text) {
                    Ok(_) => "Текст скопирован".into(),
                    Err(error) => format!("Не удалось скопировать. {error}").into(),
                });
            }
        }
    });
    ui.on_prepare_paste({
        let weak = ui.as_weak();
        move |text| {
            if let Some(ui) = weak.upgrade() {
                ui.set_status_message(crate::recovery::prepare_paste(text.to_string()).into());
            }
        }
    });
    ui.on_delete_record({
        let weak = ui.as_weak();
        let store = store.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                let row = ui.get_selected_record();
                ui.set_confirm_delete(false);
                match row
                    .id
                    .parse()
                    .map_err(anyhow::Error::from)
                    .and_then(|id| store.delete_entry(id))
                {
                    Ok(_) => {
                        crate::recovery::history_deleted(&row);
                        load(&ui, &store, "Запись удалена");
                    }
                    Err(error) => {
                        ui.set_status_message(format!("Не удалось удалить. {error}").into())
                    }
                }
            }
        }
    });
    ui.on_toggle_favorite({
        let weak = ui.as_weak();
        let store = store.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                let row = ui.get_selected_record();
                match row
                    .id
                    .parse()
                    .map_err(anyhow::Error::from)
                    .and_then(|id| store.set_history_favorite(id, !row.favorite))
                {
                    Ok(_) => refresh(&ui, &store),
                    Err(error) => ui.set_status_message(
                        format!("Не удалось обновить избранное. {error}").into(),
                    ),
                }
            }
        }
    });
    ui.on_save_edit({
        let weak = ui.as_weak();
        let store = store.clone();
        let settings = settings.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                let row = ui.get_selected_record();
                let text = ui.get_draft();
                let prefs = settings.lock().unwrap_or_else(|e| e.into_inner()).clone();
                match save_correction(&store, &prefs, &row, &text, ui.get_automatic()) {
                    Ok(suggestion) => {
                        crate::recovery::history_changed(&row, &text);
                        load_page(&ui, &store, "Итоговый текст сохранён", true);
                        if ui.get_selected_record().id == row.id {
                            if let Some(Suggestion { from, to, count }) = suggestion {
                                ui.set_learn_count(count.min(i32::MAX as usize) as i32);
                                ui.set_learn_from(from.into());
                                ui.set_learn_to(to.into());
                                ui.set_scope_name(scope_label(&row.target_app).into());
                                ui.set_learn_app(row.target_app);
                            }
                        }
                    }
                    Err(error) => {
                        ui.set_status_message(format!("Не удалось сохранить. {error}").into())
                    }
                }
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
                ui.set_status_message(undo_rule(&db, saved.take()).into());
            }
        }
    });
    ui.on_learn({
        let weak = ui.as_weak();
        let store = store.clone();
        let settings = settings.clone();
        move |app| {
            if let Some(ui) = weak.upgrade() {
                let row = ui.get_selected_record();
                let prefs = settings.lock().unwrap_or_else(|e| e.into_inner()).clone();
                if ui.get_learn_from().is_empty() {
                    return;
                }
                match accept_correction(
                    &store,
                    &prefs,
                    row.id.parse().unwrap_or_default(),
                    &row.final_text,
                    ui.get_learn_from().to_string(),
                    ui.get_learn_to().to_string(),
                    app.to_string(),
                ) {
                    Ok((entry, message)) => {
                        ui.set_learned_rule(learned_label(&entry).into());
                        saved_rule.set(Some(entry));
                        ui.set_learn_from("".into());
                        ui.set_status_message(message.into());
                    }
                    Err(error) => ui.set_status_message(error.to_string().into()),
                }
            }
        }
    });
    ui.on_process_record({
        let weak = ui.as_weak();
        let store = store.clone();
        move |translate| {
            if let Some(ui) = weak.upgrade() {
                let prefs = settings.lock().unwrap_or_else(|e| e.into_inner()).clone();
                process(&ui, store.clone(), prefs, translate);
            }
        }
    });
    ui.on_export_history({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                let filter = filter(&ui);
                let store = store.clone();
                let weak = ui.as_weak();
                ui.set_exporting(true);
                ui.set_status_message("Экспорт выбранных записей…".into());
                tokio::task::spawn_blocking(move || {
                    let message = match export(&store, &filter, &crate::dirs_next()) {
                        Ok((path, count)) => {
                            format!("Сохранено записей — {count}. {}", path.display())
                        }
                        Err(error) => format!("Экспорт не завершён. {error}"),
                    };
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = weak.upgrade() {
                            ui.set_exporting(false);
                            ui.set_status_message(message.into());
                        }
                    });
                });
            }
        }
    });
    ui.window().on_close_requested({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                if ui.get_editing() && ui.get_draft() != ui.get_selected_record().final_text {
                    ui.set_status_message(
                        "Сохраните итог или отмените правку перед закрытием.".into(),
                    );
                    return slint::CloseRequestResponse::KeepWindowShown;
                }
                ui.invoke_select_record(HistoryRecord::default());
            }
            slint::CloseRequestResponse::HideWindow
        }
    });
    ui.on_close_window({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                ui.invoke_select_record(HistoryRecord::default());
                let _ = ui.hide();
            }
        }
    });
}

fn trial_status(ui: &HistoryWindow, store: &HistoryStore) {
    let (n, marked) = store.trial_counts();
    ui.set_collecting(store.trial_generation().is_some());
    ui.set_trial_summary(format!("В памяти {n}/50 · отмечено {marked}.").into());
}
fn connect_trials(ui: &HistoryWindow, store: Arc<HistoryStore>, prefs: Arc<Mutex<Settings>>) {
    ui.on_start_trial({
        let weak = ui.as_weak();
        let store = store.clone();
        let prefs = prefs.clone();
        move |start| {
            let Some(ui) = weak.upgrade() else { return };
            let settings = prefs.lock().unwrap();
            if start && !(settings.history_enabled && settings.use_local_engine) {
                ui.set_trial_result(
                    "Включите историю и локальное распознавание в настройках.".into(),
                );
                return;
            }
            store.trial_start(start);
            ui.set_trial_result("".into());
            trial_status(&ui, &store);
        }
    });
    ui.on_mark_trial({
        let weak = ui.as_weak();
        let store = store.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let mark = ui
                .get_selected_record()
                .id
                .parse()
                .ok()
                .and_then(|id| store.trial_mark(id));
            ui.set_trial_result(
                match mark {
                    Some(true) => "Запись отмечена.",
                    Some(false) => "Отметка снята.",
                    None => {
                        "Нет аудио. Выберите новую локальную диктовку длительностью до 30 секунд."
                    }
                }
                .into(),
            );
            trial_status(&ui, &store);
        }
    });
    ui.on_evaluate_trial({
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let Some(g) = store.trial_generation() else {
                return;
            };
            let prefs = prefs.lock().unwrap().clone();
            let weak = ui.as_weak();
            let store = store.clone();
            ui.set_evaluating(true);
            ui.set_trial_result("".into());
            tokio::task::spawn_blocking(move || {
                let result = compare_trials(&store, &prefs, g).unwrap_or_else(|e| e.to_string());
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.set_evaluating(false);
                        if store.trial_generation() == Some(g) {
                            ui.set_trial_result(result.into());
                        }
                    }
                });
            });
        }
    });
}

pub(crate) fn compare_trials(store: &HistoryStore, prefs: &Settings, g: u64) -> Result<String> {
    use molvi_core::{
        accuracy::Metrics, LocalAsrModel::*, LocalDevice, LocalEngine, TextRuleOptions, TextRules,
    };
    anyhow::ensure!(prefs.history_enabled, "История выключена.");
    let samples = store.trial_samples()?;
    anyhow::ensure!(
        !samples.is_empty(),
        "Отметьте хотя бы одну проверенную запись."
    );
    let mut data = Vec::new();
    for sample in samples {
        anyhow::ensure!(
            !molvi_core::context::excluded(prefs, &sample.app),
            "В списке есть исключённое приложение. Снимите отметку."
        );
        anyhow::ensure!(
            sample.reference.chars().any(char::is_alphanumeric)
                && sample.reference.chars().count() <= 2000,
            "Проверьте итоговый текст отмеченных записей."
        );
        let terms = if prefs.fix_terms_by_rules {
            format!(
                "{}\n{}",
                store.dictionary_vocabulary(&sample.app, "ru")?,
                prefs.vocabulary_text
            )
        } else {
            String::new()
        };
        data.push((sample, terms));
    }
    let engine = LocalEngine::new()?;
    let mut results = Vec::new();
    let mut modes = Vec::new();
    for (model, label) in [(GigaAmV4, "INT8"), (V4Fp32, "FP32"), (V4Rnnt, "RNN-T")] {
        modes.push((model, false, false, false, label));
        if model != V4Rnnt {
            modes.push((
                model,
                true,
                false,
                false,
                if model == GigaAmV4 {
                    "INT8 + поиск"
                } else {
                    "FP32 + поиск"
                },
            ));
            if prefs.kenlm_enabled && prefs.ctc_beam {
                let name = if model == GigaAmV4 {
                    "INT8 + KenLM"
                } else {
                    "FP32 + KenLM"
                };
                modes.push((model, true, true, false, name));
                if prefs.rnnoise_enabled {
                    modes.push((model, true, true, true, name));
                }
            }
        }
        if prefs.rnnoise_enabled {
            modes.push((model, false, false, true, label));
        }
    }
    for (model, beam, lm, denoise, label) in modes {
        let model = engine.for_model(model);
        if !model.is_installed() {
            continue;
        }
        let mut metrics = Metrics::default();
        for (sample, terms) in &data {
            anyhow::ensure!(store.trial_generation() == Some(g), "Сбор остановлен.");
            let text = model.transcribe_options(
                &sample.audio,
                LocalDevice::Cpu,
                "auto",
                molvi_core::FinalOptions {
                    terms: beam.then_some(terms.as_str()),
                    kenlm: lm.then_some(prefs.kenlm_path.as_str()),
                    denoise,
                },
            )?;
            let fixed = TextRules::apply_full(
                &text,
                TextRuleOptions {
                    clean_fillers: false,
                    balance_quotes: false,
                    fix_terms: prefs.fix_terms_by_rules,
                },
                terms,
            );
            metrics.add(&sample.reference, &fixed);
        }
        let value = metrics.result();
        results.push(format!(
            "{label}{} {}/{}",
            if denoise { " + RNNoise" } else { "" },
            value["word_errors"],
            value["word_count"]
        ));
    }
    anyhow::ensure!(!results.is_empty(), "Сначала установите GigaAM v4.");
    Ok(format!(
        "Ошибки / слова на {} записях · {}",
        data.len(),
        results.join(" · ")
    ))
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_automatic_learning_in_excluded_or_disabled_contexts() {
        let store = HistoryStore::open_in_memory().unwrap();
        let mut settings = Settings::default();
        let mut row = HistoryRecord {
            target_app: "Editor.exe".into(),
            ..Default::default()
        };
        assert!(may_suggest(&store, &settings, &row, false));
        assert!(!may_suggest(&store, &settings, &row, true));
        settings.history_enabled = false;
        assert!(!may_suggest(&store, &settings, &row, false));
        settings.history_enabled = true;
        settings.context_excluded = "editor.exe".into();
        assert!(!may_suggest(&store, &settings, &row, false));
        settings.context_excluded.clear();
        row.local_only = true;
        settings.pass_vocab_to_llm = true;
        assert!(!may_suggest(&store, &settings, &row, false));
        row.local_only = false;
        row.scene = "Старый удалённый профиль".into();
        assert!(!may_suggest(&store, &settings, &row, false));
        assert!(private_record(&store, &settings, &row).unwrap());
        row.scene = "Legacy".into();
        settings.active_scenario = "local".into();
        assert!(!may_suggest(&store, &settings, &row, false));
        assert_eq!(correction("Номер АБ125", "Номер АБ126"), None);
        assert_eq!(correction("Мой @пример", "Мой @почта"), None);
    }

    #[test]
    fn only_a_small_manual_correction_is_suggested() {
        assert_eq!(
            correction("Пишу про фан база.", "Пишу про Fanbaza."),
            Some(("фан база".into(), "Fanbaza".into()))
        );
        assert_eq!(correction("Привет.", "Привет!"), None);
        assert_eq!(correction("Привет.", "Привет всем."), None);
        assert_eq!(correction("раз два три", "вся фраза поменялась"), None);
        assert_eq!(correction("a@test.com", "b@test.com"), None);
        assert_eq!(correction("123", "456"), None);
    }

    #[test]
    fn repeated_correction_rechecks_privacy_and_stale_rows() -> Result<()> {
        let store = HistoryStore::open_in_memory()?;
        let mut prefs = Settings::default();
        let mut last = 0;
        for count in 1..=2 {
            last = store.insert_entry("Малвифлоу", "Малвифлоу", "RU", "editor.exe", 1.)?;
            let row = record(store.history_entry(last)?.unwrap());
            let pair = save_correction(&store, &prefs, &row, "Molvi Flow", false)?.unwrap();
            assert_eq!(pair.count, count);
            assert!(save_correction(&store, &prefs, &row, "Другая запись", false).is_err());
        }
        let accept = |p: &Settings| {
            accept_correction(
                &store,
                p,
                last,
                "Molvi Flow",
                "Малвифлоу".into(),
                "Molvi Flow".into(),
                "".into(),
            )
        };
        prefs.context_excluded = "editor.exe".into();
        assert!(accept(&prefs).is_err());
        prefs.context_excluded.clear();
        store.delete_entry(last)?;
        assert!(accept(&prefs).is_err());
        assert!(store.dictionary_entries()?.is_empty());
        Ok(())
    }

    #[test]
    fn undo_cannot_delete_a_later_manual_change() -> Result<()> {
        let store = HistoryStore::open_in_memory()?;
        let original = remember(
            &store,
            "фан база".into(),
            "Fanbaza".into(),
            "Code.exe".into(),
        )?;
        let mut edited = original.clone();
        edited.replacement = "FanBaza".into();
        store.save_dictionary_entry(&edited)?;
        assert!(store.undo_dictionary_addition(&original).is_err());
        assert_eq!(store.dictionary_entries()?, vec![edited.clone()]);
        store.delete_dictionary_entry(edited.id)?;
        assert!(store.undo_dictionary_addition(&original).is_err());
        Ok(())
    }

    #[test]
    fn application_labels_are_separate_from_process_keys() {
        assert_eq!(scope_label("CODE.EXE"), "VS Code");
        assert_eq!(scope_label("notepad.exe"), "Блокнот");
        assert_eq!(scope_label("OfficeApp.exe"), "OfficeApp.exe");
        for name in ["", "unknown.exe", "default"] {
            assert!(scope_label(name).is_empty());
        }
    }

    #[test]
    fn confirmed_corrections_are_scoped_and_duplicates_rejected() {
        let store = HistoryStore::open_in_memory().unwrap();
        let save = || {
            remember(
                &store,
                "фан база".into(),
                "Fanbaza".into(),
                "Editor.exe".into(),
            )
        };
        save().unwrap();
        assert!(save().is_err());
        assert!(store
            .dictionary_vocabulary("browser", "ru")
            .unwrap()
            .is_empty());
        assert_eq!(
            store.dictionary_vocabulary("editor.exe", "ru").unwrap(),
            "фан база => Fanbaza"
        );
    }

    #[test]
    fn export_uses_all_matching_pages_and_never_touches_existing_files() {
        let store = HistoryStore::open_in_memory().unwrap();
        for i in 0..511 {
            store
                .insert_entry("диктовка", &format!("итог #{i}"), "", "editor", 0.1)
                .unwrap();
        }
        store
            .insert_entry("диктовка", "чужой", "", "browser", 1.)
            .unwrap();
        let filter = HistoryFilter {
            query: "дикт".into(),
            application: "editor".into(),
            ..Default::default()
        };
        let dir = std::env::temp_dir().join(format!("history-test-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let existing = dir.join("Molviflow_History.txt");
        std::fs::write(&existing, "keep").unwrap();
        let (file, count) = export(&store, &filter, &dir).unwrap();
        assert_eq!(count, 511);
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("итог #0\r\n") && text.contains("итог #510\r\n"));
        assert!(!text.contains("чужой"));
        assert_eq!(std::fs::read_to_string(&existing).unwrap(), "keep");
        std::fs::remove_file(existing).unwrap();
        std::fs::remove_file(file).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
