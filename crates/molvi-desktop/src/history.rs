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

fn record(e: HistoryEntry) -> HistoryRecord {
    HistoryRecord {
        id: e.id.to_string().into(),
        timestamp: e.timestamp.into(),
        mode: e.mode.into(),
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

fn load(ui: &HistoryWindow, store: &HistoryStore, message: &str) {
    let count = ui.get_limit().max(PAGE_SIZE) as usize;
    let selected_id = ui.get_selected_record().id;
    let mut records = Vec::new();
    let mut status = message.to_owned();
    match store.history_page(&filter(ui), None, count + 1) {
        Ok(entries) => records.extend(entries.into_iter().map(record)),
        Err(error) => status = format!("Не удалось обновить историю. {error}"),
    }
    ui.set_more_available(records.len() > count);
    records.truncate(count);
    let selected = records
        .iter()
        .find(|r| r.id == selected_id)
        .or_else(|| records.first());
    ui.invoke_select_record(selected.cloned().unwrap_or_default());
    ui.set_records(ModelRc::new(VecModel::from(records)));
    ui.set_status_message(status.into());
}

// Stream the entire matching result in bounded batches. Never replace existing
// files, including repeated exports in the same second.
fn export(store: &HistoryStore, filter: &HistoryFilter, dir: &Path) -> Result<(PathBuf, usize)> {
    let mut page = store.history_page(filter, None, 100)?;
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
        page = store.history_page(filter, page.last().map(|e| e.id), 100)?;
    }
    writer.flush()?;
    Ok((path, count))
}

/// Suggest one small, unambiguous change only. No global keyboard hooks,
/// clipboard monitoring or automatic harvesting of full sentences.
fn correction(before: &str, after: &str) -> Option<(String, String)> {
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

fn private_record(store: &HistoryStore, settings: &Settings, row: &HistoryRecord) -> Result<bool> {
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

fn may_suggest(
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

fn remember(
    store: &HistoryStore,
    source: String,
    replacement: String,
    application: String,
) -> Result<()> {
    let entry = DictionaryEntry {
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
    store.save_dictionary_entry(&entry)?;
    Ok(())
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
                        crate::recovery::forget_if_matches(&row.final_text);
                        crate::recovery::forget_if_matches(&row.raw_text);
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
                let suggest = may_suggest(
                    &store,
                    &settings.lock().unwrap_or_else(|e| e.into_inner()),
                    &row,
                    ui.get_automatic(),
                );
                let pair = suggest
                    .then(|| correction(&row.final_text, &text))
                    .flatten();
                match row.id.parse().map_err(anyhow::Error::from).and_then(|id| {
                    store.update_history_correction(
                        id,
                        &row.final_text,
                        &text,
                        pair.as_ref().map(|(from, to)| (from.as_str(), to.as_str())),
                    )
                }) {
                    Ok(count) => {
                        load(&ui, &store, "Итоговый текст сохранён");
                        if ui.get_selected_record().id == row.id {
                            if let Some((from, to)) = pair {
                                ui.set_learn_count(count.min(i32::MAX as usize) as i32);
                                ui.set_learn_from(from.into());
                                ui.set_learn_to(to.into());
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
    ui.on_learn({
        let weak = ui.as_weak();
        let store = store.clone();
        let settings = settings.clone();
        move |app| {
            if let Some(ui) = weak.upgrade() {
                if !may_suggest(&store,&settings.lock().unwrap_or_else(|e| e.into_inner()), &ui.get_selected_record(), false) {
                    ui.set_learn_from("".into());
                    ui.set_status_message("Настройки приватности изменились. Замена не добавлена.".into());
                    return;
                }
                match remember(
                    &store,
                    ui.get_learn_from().to_string(),
                    ui.get_learn_to().to_string(),
                    app.to_string(),
                ) {
                    Ok(_) => {
                        ui.set_learn_from("".into());
                        let prefs = settings.lock().unwrap_or_else(|e| e.into_inner());
                        ui.set_status_message(if !prefs.fix_terms_by_rules {
                            "Замена сохранена. Для применения включите автозамену по словарю в настройках."
                        } else {
                            "Замена сохранена. Изменить или удалить её можно в словаре."
                        }.into());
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
