use crate::{DictionaryWindow, SettingsWindow};
use molvi_core::{dictionary::DictionaryEntry, HistoryStore};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::{
    rc::Rc,
    sync::{Arc, Mutex},
};

fn filtered(ui: &DictionaryWindow, store: &HistoryStore) -> anyhow::Result<Vec<DictionaryEntry>> {
    let query = ui.get_query().to_lowercase();
    Ok(store
        .dictionary_entries()?
        .into_iter()
        .filter(|e| {
            format!(
                "{} {} {} {}",
                e.source, e.replacement, e.application, e.kind
            )
            .to_lowercase()
            .contains(&query)
        })
        .collect())
}
fn refresh(ui: &DictionaryWindow, store: &HistoryStore) -> anyhow::Result<()> {
    let entries = filtered(ui, store)?;
    ui.set_names(ModelRc::from(Rc::new(VecModel::from(
        entries
            .iter()
            .map(|e| format!("{} → {}", e.source, e.replacement).into())
            .collect::<Vec<_>>(),
    ))));
    Ok(())
}
pub fn connect(ui: &DictionaryWindow, settings: &SettingsWindow, store: Arc<HistoryStore>) {
    let id = Arc::new(Mutex::new(0i64));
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
                if let Err(e) = refresh(&ui, &store) {
                    ui.set_status(e.to_string().into());
                }
                let _ = ui.show();
            }
        }
    });
    ui.on_select_entry({
        let weak = ui.as_weak();
        let store = store.clone();
        let id = id.clone();
        move |index| {
            if let Some(ui) = weak.upgrade() {
                match filtered(&ui, &store) {
                    Ok(entries) => {
                        if let Some(e) = entries.get(index as usize) {
                            *id.lock().unwrap() = e.id;
                            ui.set_kind(e.kind.clone().into());
                            ui.set_source(e.source.clone().into());
                            ui.set_replacement(e.replacement.clone().into());
                            ui.set_language(e.language.clone().into());
                            ui.set_application(e.application.clone().into());
                            ui.set_entry_enabled(e.enabled);
                        }
                    }
                    Err(e) => ui.set_status(e.to_string().into()),
                }
            }
        }
    });
    ui.on_new_entry({
        let weak = ui.as_weak();
        let id = id.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                *id.lock().unwrap() = 0;
                ui.set_kind("correction".into());
                ui.set_source("".into());
                ui.set_replacement("".into());
                ui.set_language("".into());
                ui.set_application("".into());
                ui.set_entry_enabled(true);
                ui.set_status("Новая запись".into());
            }
        }
    });
    ui.on_save_entry({
        let weak = ui.as_weak();
        let store = store.clone();
        let id = id.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                let entry = DictionaryEntry {
                    id: *id.lock().unwrap(),
                    kind: ui.get_kind().to_string(),
                    source: ui.get_source().to_string(),
                    replacement: ui.get_replacement().to_string(),
                    language: ui.get_language().to_string(),
                    application: ui.get_application().to_string(),
                    enabled: ui.get_entry_enabled(),
                };
                let result = store.save_dictionary_entry(&entry).and_then(|saved_id| {
                    *id.lock().unwrap() = saved_id;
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
                let result = store
                    .delete_dictionary_entry(*id.lock().unwrap())
                    .and_then(|_| refresh(&ui, &store));
                if result.is_ok() {
                    *id.lock().unwrap() = 0;
                    ui.set_source("".into());
                    ui.set_replacement("".into());
                }
                ui.set_status(match result {
                    Ok(()) => "Запись удалена".into(),
                    Err(e) => e.to_string().into(),
                });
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
