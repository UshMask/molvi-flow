use crate::{DictionaryRow, DictionaryWindow, SettingsWindow, TermCandidate};
use molvi_core::{dictionary::DictionaryEntry, HistoryStore};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::{
    rc::Rc,
    sync::{Arc, Mutex},
};

fn refresh(ui: &DictionaryWindow, store: &HistoryStore) -> anyhow::Result<()> {
    let query = ui.get_query().trim().to_lowercase();
    let app = ui.get_app_filter().trim().to_lowercase();
    let language = ui.get_language_filter().trim().to_lowercase();
    let mut entries = store.dictionary_entries()?;
    // Keep saved bulk terms separate. They cannot be mutated via a database row ID.
    for (source, replacement) in molvi_core::parse_vocabulary(&ui.get_bulk()) {
        entries.push(DictionaryEntry {
            id: -1,
            kind: "bulk".into(),
            source,
            replacement,
            application: String::new(),
            language: String::new(),
            enabled: true,
        });
    }
    let rows = entries
        .into_iter()
        .filter(|e| {
            e.application.to_lowercase().contains(&app)
                && (language.is_empty() || e.language.to_lowercase() == language)
                && [
                    &e.source,
                    &e.replacement,
                    &e.application,
                    &e.kind,
                    &e.language,
                ]
                .iter()
                .any(|field| field.to_lowercase().contains(&query))
        })
        .map(|e| DictionaryRow {
            id: e.id.to_string().into(),
            kind: e.kind.into(),
            source: e.source.into(),
            replacement: e.replacement.into(),
            application: e.application.into(),
            language: e.language.into(),
            enabled: e.enabled,
        })
        .collect::<Vec<_>>();
    ui.set_names(ModelRc::from(Rc::new(VecModel::from(rows))));
    if !ui.get_dirty() {
        let current = ui.get_original();
        let pos = ui.get_names().iter().position(|row| {
            row.id == current.id && (row.kind != "bulk" || row.source == current.source)
        });
        if let Some(i) = pos.or_else(|| (ui.get_names().row_count() > 0).then_some(0)) {
            ui.invoke_select_entry(i as i32);
        } else {
            ui.invoke_new_entry();
        }
    }
    Ok(())
}
fn prepare_test(ui: &DictionaryWindow, store: &HistoryStore) -> anyhow::Result<()> {
    ui.invoke_clear_test();
    let mut keys = vec![slint::SharedString::default()];
    let mut labels = vec![slint::SharedString::from("Только общие правила")];
    let mut selected = 0;
    for rule in store.dictionary_entries()? {
        let app = rule.application;
        let name = crate::history::scope_label(&app);
        if name.is_empty() || keys.iter().any(|key| key.eq_ignore_ascii_case(&app)) {
            continue;
        }
        if app.eq_ignore_ascii_case(&ui.get_application()) {
            selected = keys.len() as i32;
        }
        labels.push(
            if name == app {
                name
            } else {
                format!("{name} · {app}")
            }
            .into(),
        );
        keys.push(app.into());
    }
    let settings = molvi_core::Settings::load(store);
    let lang = if !ui.get_language().is_empty() {
        ui.get_language().to_string()
    } else if !settings.use_local_engine {
        settings.stt_lang
    } else if settings.local_asr_model == molvi_core::LocalAsrModel::MultilingualV2 {
        settings.local_asr_language
    } else {
        "ru".into()
    };
    ui.set_test_language(lang.into());
    ui.set_test_keys(ModelRc::new(VecModel::from(keys)));
    ui.set_test_apps(ModelRc::new(VecModel::from(labels)));
    ui.set_test_scope(selected);
    if ui.get_test_input().is_empty() {
        ui.set_test_input(ui.get_source());
    }
    Ok(())
}

fn test_phrase(ui: &DictionaryWindow, store: &HistoryStore) -> anyhow::Result<()> {
    ui.invoke_clear_test();
    ui.set_status("".into());
    let text = ui.get_test_input();
    anyhow::ensure!(!text.trim().is_empty(), "Введите фразу для проверки.");
    anyhow::ensure!(
        text.chars().count() <= 1500,
        "Для проверки выберите фрагмент до 1500 символов."
    );
    let app = ui
        .get_test_keys()
        .row_data(ui.get_test_scope() as usize)
        .ok_or_else(|| anyhow::anyhow!("Выберите приложение заново."))?;
    let settings = molvi_core::Settings::load(store);
    let scoped = store.dictionary_vocabulary(&app, ui.get_test_language().trim())?;
    let vocabulary = format!("{scoped}\n{}", settings.vocabulary_text);
    let plain = crate::coordinator::apply_text_rules(&text, &settings, "");
    let actual = crate::coordinator::apply_text_rules(&text, &settings, &vocabulary);
    ui.set_verdict(
        if !settings.fix_terms_by_rules {
            "Автозамена по словарю выключена. Включите её в настройках обработки текста."
        } else if plain == actual {
            "Оба варианта совпали. Проверьте написание слова, приложение и язык."
        } else {
            "Личный словарь изменил текст. Проверены только сохранённые правила, без ИИ и перевода."
        }
        .into(),
    );
    let (before, after) = crate::quick_history::comparison_lines(&plain, &actual);
    ui.set_before_lines(before);
    ui.set_after_lines(after);
    ui.set_baseline(plain.into());
    ui.set_personalized(actual.into());
    Ok(())
}

pub fn connect(ui: &DictionaryWindow, settings: &SettingsWindow, store: Arc<HistoryStore>) {
    let id = Arc::new(Mutex::new(0i64));
    let weak = ui.as_weak();
    ui.window().on_close_requested(move || {
        if let Some(ui) = weak.upgrade() {
            ui.set_test_input("".into());
            ui.invoke_clear_test();
        }
        slint::CloseRequestResponse::HideWindow
    });
    let weak = ui.as_weak();
    let db = store.clone();
    ui.on_prepare_test(move || {
        if let Some(ui) = weak.upgrade() {
            if let Err(e) = prepare_test(&ui, &db) {
                ui.set_status(e.to_string().into());
            }
        }
    });
    let weak = ui.as_weak();
    let db = store.clone();
    ui.on_test_phrase(move || {
        if let Some(ui) = weak.upgrade() {
            if let Err(e) = test_phrase(&ui, &db) {
                ui.set_status(e.to_string().into());
            }
        }
    });
    ui.on_query_changed({
        let weak = ui.as_weak();
        let store = store.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                if let Err(error) = refresh(&ui, &store) {
                    ui.set_status(error.to_string().into());
                }
            }
        }
    });
    settings.on_open_dictionary({
        let weak = ui.as_weak();
        let store = store.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_bulk(molvi_core::Settings::load(&store).vocabulary_text.into());
                if let Err(e) = refresh(&ui, &store) {
                    ui.set_status(e.to_string().into());
                }
                if ui.get_page() == 3 {
                    ui.invoke_prepare_test();
                }
                let _ = ui.show();
            }
        }
    });
    ui.on_bulk_settings({
        let parent = settings.as_weak();
        let weak = ui.as_weak();
        move || {
            if let (Some(parent), Some(ui)) = (parent.upgrade(), weak.upgrade()) {
                parent.invoke_navigate(4);
                if parent.get_active_tab() == 4 {
                    parent.set_show_list(true);
                    let _ = ui.hide();
                    let _ = parent.show();
                    parent.window().set_minimized(false);
                }
            }
        }
    });
    ui.on_select_entry({
        let weak = ui.as_weak();
        let id = id.clone();
        move |index| {
            let Some(ui) = weak.upgrade() else { return };
            if let Some(row) = ui.get_names().row_data(index as usize) {
                let Ok(key) = row.id.parse::<i64>() else {
                    return;
                };
                *id.lock().unwrap() = key;
                ui.set_selected(index);
                ui.invoke_load_row(row);
            }
        }
    });
    ui.on_new_entry({
        let weak = ui.as_weak();
        let id = id.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                *id.lock().unwrap() = 0;
                ui.set_selected(-1);
                ui.invoke_load_row(DictionaryRow {
                    kind: "correction".into(),
                    enabled: true,
                    ..Default::default()
                });
            }
        }
    });
    ui.on_save_entry({
        let weak = ui.as_weak();
        let store = store.clone();
        let id = id.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                let key = *id.lock().unwrap();
                if key < 0 {
                    return;
                }
                let entry = DictionaryEntry {
                    id: key,
                    kind: ui.get_kind().to_string(),
                    source: ui.get_source().to_string(),
                    replacement: if ui.get_kind() == "word"
                        && ui.get_replacement().trim().is_empty()
                    {
                        ui.get_source().to_string()
                    } else {
                        ui.get_replacement().to_string()
                    },
                    language: ui.get_language().to_string(),
                    application: ui.get_application().to_string(),
                    enabled: ui.get_entry_enabled(),
                };
                let result = store.save_dictionary_entry(&entry).and_then(|saved_id| {
                    *id.lock().unwrap() = saved_id;
                    ui.invoke_load_row(DictionaryRow {
                        id: saved_id.to_string().into(),
                        source: entry.source.trim().into(),
                        replacement: entry.replacement.trim().into(),
                        kind: entry.kind.as_str().into(),
                        language: entry.language.trim().into(),
                        application: entry.application.trim().into(),
                        enabled: entry.enabled,
                    });
                    ui.invoke_clear_filters();
                    refresh(&ui, &store)
                });
                ui.set_status(match result {
                    Ok(()) => "Сохранено. Применится к следующей диктовке.".into(),
                    Err(e) => e.to_string().into(),
                });
            }
        }
    });
    ui.on_delete_entry({
        let weak = ui.as_weak();
        let store = store.clone();
        let id = id.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                let key = *id.lock().unwrap();
                if key <= 0 {
                    return;
                }
                let result = store.delete_dictionary_entry(key).and_then(|_| {
                    ui.invoke_new_entry();
                    refresh(&ui, &store)
                });
                ui.set_status(match result {
                    Ok(()) => "Запись удалена".into(),
                    Err(e) => e.to_string().into(),
                });
            }
        }
    });
    ui.on_collect_terms({
        let weak = ui.as_weak();
        let store = store.clone();
        move |history| {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_from_history(history);
            ui.set_chosen_count(0);
            ui.set_suggestions(ModelRc::default());
            match candidates(&store, history, &ui.get_sample()) {
                Ok(list) => {
                    let rows: Vec<_> = list
                        .into_iter()
                        .map(|(count, word)| TermCandidate {
                            name: word.clone().into(),
                            spelling: word.into(),
                            heard: "".into(),
                            occurrences: count as i32,
                            chosen: !history,
                        })
                        .collect();
                    if !history {
                        ui.set_chosen_count(rows.len() as i32);
                    }
                    ui.set_status(if rows.is_empty() {
                        "Новых названий не найдено".into()
                    } else {
                        "".into()
                    });
                    ui.set_suggestions(ModelRc::new(VecModel::from(rows)));
                }
                Err(e) => ui.set_status(e.to_string().into()),
            }
        }
    });
    ui.on_choose_term({
        let weak = ui.as_weak();
        move |i, value| {
            let Some(ui) = weak.upgrade() else { return };
            let rows = ui.get_suggestions();
            if let Some(mut row) = rows.row_data(i as usize) {
                row.chosen = value;
                rows.set_row_data(i as usize, row);
                ui.set_chosen_count(rows.iter().filter(|r| r.chosen).count() as i32);
            }
        }
    });
    ui.on_select_all_terms({
        let weak = ui.as_weak();
        move |value| {
            let Some(ui) = weak.upgrade() else { return };
            let rows = ui.get_suggestions();
            for (i, mut row) in rows.iter().enumerate() {
                row.chosen = value;
                rows.set_row_data(i, row);
            }
            ui.set_chosen_count(if value { rows.row_count() as i32 } else { 0 });
        }
    });
    ui.on_add_terms({
        let weak = ui.as_weak();
        let store = store.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let rows = ui.get_suggestions();
            let result = (|| -> anyhow::Result<usize> {
                if ui.get_from_history() {
                    let allowed = candidates(&store, true, "")?;
                    anyhow::ensure!(
                        rows.iter()
                            .filter(|r| r.chosen)
                            .all(|r| allowed.iter().any(|(_, name)| name == r.name.as_str())),
                        "История или словарь изменились. Обновите предложения."
                    );
                }
                let mut terms = Vec::new();
                for row in rows.iter().filter(|r| r.chosen) {
                    let spelling = row.spelling.trim();
                    let heard = row.heard.trim();
                    anyhow::ensure!(!spelling.is_empty(), "Укажите написание слова");
                    terms.push((
                        if heard.is_empty() { spelling } else { heard }.to_owned(),
                        spelling.to_owned(),
                    ));
                }
                add_terms(&store, terms)
            })();
            match result {
                Ok(count) => {
                    let rest = rows.iter().filter(|r| !r.chosen).collect::<Vec<_>>();
                    ui.set_suggestions(ModelRc::new(VecModel::from(rest)));
                    ui.set_chosen_count(0);
                    if ui.get_suggestions().row_count() == 0 {
                        ui.set_sample("".into());
                    }
                    ui.set_status(match refresh(&ui, &store) {
                        Ok(()) => format!("Добавлено в словарь · {count}").into(),
                        Err(e) => e.to_string().into(),
                    });
                }
                Err(e) => ui.set_status(e.to_string().into()),
            }
        }
    });
    ui.on_import_file({
        let weak = ui.as_weak();
        let store = store.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                let result = (|| -> anyhow::Result<()> {
                    let path = ui.get_file_path().to_string();
                    anyhow::ensure!(
                        std::fs::metadata(&path)?.len() <= 2_000_000,
                        "Максимум 2 МБ"
                    );
                    let json = molvi_core::dictionary_format::import(
                        &path,
                        &std::fs::read_to_string(&path)?,
                    )?;
                    store.import_dictionary(&json)?;
                    refresh(&ui, &store)?;
                    Ok(())
                })();
                ui.set_status(match result {
                    Ok(()) => "Словарь импортирован".into(),
                    Err(e) => e.to_string().into(),
                });
            }
        }
    });
    ui.on_export_file({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                let result = (|| -> anyhow::Result<()> {
                    use std::io::Write;
                    let json = molvi_core::dictionary_format::export(
                        ui.get_file_path().as_str(),
                        &store.dictionary_entries()?,
                    )?;
                    let mut file = std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(ui.get_file_path().as_str())?;
                    file.write_all(json.as_bytes())?;
                    Ok(())
                })();
                ui.set_status(match result {
                    Ok(()) => "Словарь экспортирован".into(),
                    Err(e) => e.to_string().into(),
                });
            }
        }
    });
}

fn candidates(
    store: &HistoryStore,
    history: bool,
    sample: &str,
) -> anyhow::Result<Vec<(usize, String)>> {
    use std::collections::{HashMap, HashSet};
    let settings = molvi_core::Settings::load(store);
    let mut known: HashSet<_> = store
        .dictionary_entries()?
        .into_iter()
        .flat_map(|e| [e.source.to_lowercase(), e.replacement.to_lowercase()])
        .collect();
    known.extend(
        molvi_core::parse_vocabulary(&settings.vocabulary_text)
            .into_iter()
            .flat_map(|(source, replacement)| [source.to_lowercase(), replacement.to_lowercase()]),
    );
    let mut counts = HashMap::<String, (usize, String)>::new();
    let mut scan = |text: &str| {
        let mut seen = HashSet::new();
        for raw in text.split_whitespace() {
            let word = raw.trim_matches(|c: char| ",.!?;:()[]«»\"“”".contains(c));
            if !(3..=40).contains(&word.chars().count())
                || !word.chars().all(|c| c.is_alphabetic() || c == '-')
            {
                continue;
            }
            let key = word.to_lowercase();
            let latin = word.chars().any(|c| c.is_ascii_alphabetic());
            let upper = word.chars().any(char::is_uppercase);
            if !(latin && (upper || history)
                || upper && (history || word.chars().skip(1).any(char::is_uppercase)))
                || known.contains(&key)
                || !seen.insert(key.clone())
            {
                continue;
            }
            let item = counts.entry(key).or_insert_with(|| (0, word.to_owned()));
            item.0 += 1;
            if upper {
                item.1 = word.to_owned()
            }
        }
    };
    if history {
        anyhow::ensure!(
            settings.history_enabled,
            "История выключена. Используйте пример текста."
        );
        for row in store.get_recent(100)? {
            let row = crate::history::record(row);
            if !row.local_only && crate::history::may_suggest(store, &settings, &row, false) {
                scan(&row.final_text)
            }
        }
    } else {
        anyhow::ensure!(
            !sample.trim().is_empty() && sample.len() <= 200_000,
            "Вставьте текст объёмом до 200 КБ."
        );
        scan(sample)
    }
    let mut ranked: Vec<_> = counts
        .into_values()
        .filter(|(count, _)| !history || *count >= 2)
        .collect();
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    Ok(ranked.into_iter().take(100).collect())
}

fn add_terms(store: &HistoryStore, list: Vec<(String, String)>) -> anyhow::Result<usize> {
    let mut seen: std::collections::HashSet<_> = store
        .dictionary_entries()?
        .into_iter()
        .filter(|e| e.application.is_empty() && e.language.is_empty())
        .map(|e| e.source.to_lowercase())
        .collect();
    let mut batch = Vec::new();
    for (src, dst) in list {
        let entry = DictionaryEntry {
            id: 0,
            source: src.trim().into(),
            replacement: dst.trim().into(),
            enabled: true,
            kind: if src == dst { "word" } else { "pronunciation" }.into(),
            language: String::new(),
            application: String::new(),
        };
        entry.validate()?;
        if seen.insert(entry.source.to_lowercase()) {
            batch.push(entry)
        }
    }
    anyhow::ensure!(
        !batch.is_empty() && batch.len() <= 100,
        "Нужно от 1 до 100 новых слов. Повторы пропускаются."
    );
    store.import_dictionary(&serde_json::to_string(&batch)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preview_requires_confirmation_and_filters_sensitive_tokens() -> anyhow::Result<()> {
        let store = HistoryStore::open_in_memory()?;
        assert_eq!(
            candidates(
                &store,
                false,
                "Проверить Fanbaza, Fanbaza! Max@Email.ru https://Test.ru API 123456"
            )?,
            [(1, "API".into()), (1, "Fanbaza".into())]
        );
        assert!(store.dictionary_entries()?.is_empty());
        assert!(add_terms(
            &store,
            vec![("API".into(), "API".into()), ("bad".into(), "".into())]
        )
        .is_err());
        assert!(store.dictionary_entries()?.is_empty());
        assert_eq!(
            add_terms(
                &store,
                vec![
                    ("API".into(), "API".into()),
                    ("api".into(), "api".into()),
                    ("фан база".into(), "Fanbaza".into())
                ]
            )?,
            2
        );
        assert!(candidates(&store, false, "Fanbaza API")?.is_empty());
        Ok(())
    }
    #[test]
    fn history_needs_independent_records() -> anyhow::Result<()> {
        let store = HistoryStore::open_in_memory()?;
        for app in ["a.exe", "b.exe"] {
            store.insert_entry("", "RouterAI RouterAI", "General", app, 2.)?;
        }
        assert_eq!(candidates(&store, true, "")?, [(2, "RouterAI".into())]);
        store.set_setting("context_excluded", "b.exe")?;
        assert!(candidates(&store, true, "")?.is_empty());
        store.set_setting("history_enabled", "false")?;
        assert!(candidates(&store, true, "").is_err());
        Ok(())
    }
}
