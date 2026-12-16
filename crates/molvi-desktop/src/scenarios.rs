use crate::{ScenariosWindow, SettingsWindow};
use molvi_core::{
    scenario::{Scenario, Stage},
    HistoryStore, Settings,
};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::{
    rc::Rc,
    sync::{Arc, Mutex},
};

const ORDERS: [[Stage; 3]; 6] = [
    [Stage::Rules, Stage::Polish, Stage::Translate],
    [Stage::Rules, Stage::Translate, Stage::Polish],
    [Stage::Polish, Stage::Rules, Stage::Translate],
    [Stage::Polish, Stage::Translate, Stage::Rules],
    [Stage::Translate, Stage::Rules, Stage::Polish],
    [Stage::Translate, Stage::Polish, Stage::Rules],
];

fn refresh(ui: &ScenariosWindow, store: &HistoryStore, id: &str) -> anyhow::Result<()> {
    let items = store.scenarios()?;
    ui.set_ids(ModelRc::new(VecModel::from(
        items
            .iter()
            .map(|s| s.id.clone().into())
            .collect::<Vec<_>>(),
    )));
    ui.set_names(ModelRc::from(Rc::new(VecModel::from(
        items
            .iter()
            .map(|s| s.name.clone().into())
            .collect::<Vec<_>>(),
    ))));
    let index = items.iter().position(|s| s.id == id).unwrap_or(0);
    ui.set_selected_index(index as i32);
    load(ui, &items[index]);
    Ok(())
}
fn load(ui: &ScenariosWindow, s: &Scenario) {
    ui.set_builtin(Scenario::builtins().iter().any(|entry| entry.id == s.id));
    ui.set_dirty(false);
    ui.set_deleting(false);
    ui.set_scenario_name(s.name.clone().into());
    ui.set_local_only(s.local_only);
    ui.set_rules(s.stages.contains(&Stage::Rules));
    ui.set_polish(s.stages.contains(&Stage::Polish));
    ui.set_translate(s.stages.contains(&Stage::Translate));
    ui.set_order_index(
        ORDERS
            .iter()
            .position(|order| {
                order
                    .iter()
                    .filter(|stage| s.stages.contains(stage))
                    .copied()
                    .collect::<Vec<_>>()
                    == s.stages
            })
            .unwrap_or(0) as i32,
    );
}
fn selected(ui: &ScenariosWindow, store: &HistoryStore) -> anyhow::Result<Scenario> {
    let id = ui
        .get_ids()
        .row_data(ui.get_selected_index() as usize)
        .ok_or_else(|| anyhow::anyhow!("Выберите сценарий"))?;
    store
        .scenarios()?
        .into_iter()
        .find(|s| s.id == id.as_str())
        .ok_or_else(|| anyhow::anyhow!("Выберите сценарий"))
}
fn edited(ui: &ScenariosWindow, store: &HistoryStore) -> anyhow::Result<Scenario> {
    let mut s = selected(ui, store)?;
    s.name = ui.get_scenario_name().to_string();
    s.local_only = ui.get_local_only();
    s.stages = ORDERS[ui.get_order_index().clamp(0, 5) as usize]
        .iter()
        .filter(|stage| match stage {
            Stage::Rules => ui.get_rules(),
            Stage::Polish => ui.get_polish(),
            Stage::Translate => ui.get_translate(),
        })
        .copied()
        .collect();
    s.validate()?;
    Ok(s)
}
fn report(ui: &ScenariosWindow, result: anyhow::Result<String>) {
    ui.set_status(
        match result {
            Ok(message) => message,
            Err(error) => error.to_string(),
        }
        .into(),
    );
}

pub fn connect(
    ui: &ScenariosWindow,
    settings_ui: &SettingsWindow,
    store: Arc<HistoryStore>,
    settings: Arc<Mutex<Settings>>,
    island: Option<&crate::IslandWindow>,
) {
    let island = island.map(|ui| ui.as_weak());
    let refresh_island = move || {
        if let Some(ui) = island.as_ref().and_then(|weak| weak.upgrade()) {
            ui.invoke_refresh_processing(true);
        }
    };
    let weak = ui.as_weak();
    settings_ui.on_open_scenarios({
        let weak = weak.clone();
        let store = store.clone();
        let settings = settings.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                let id = settings.lock().unwrap().active_scenario.clone();
                ui.set_active_id(id.as_str().into());
                ui.window().set_minimized(false);
                if ui.get_dirty() {
                    let _ = ui.show();
                    return;
                }
                let result = refresh(&ui, &store, &id).map(|_| {
                    if id.is_empty() {
                        "Сейчас используются общие настройки".into()
                    } else {
                        "Выбранный сценарий применяется при следующей записи".into()
                    }
                });
                report(&ui, result);
                let _ = ui.show();
            }
        }
    });
    ui.on_choose({
        let weak = weak.clone();
        let store = store.clone();
        move |index| {
            if let Some(ui) = weak.upgrade() {
                if index < 0 || index as usize >= ui.get_ids().row_count() {
                    return;
                }
                ui.set_selected_index(index);
                report(
                    &ui,
                    selected(&ui, &store).map(|s| {
                        load(&ui, &s);
                        String::new()
                    }),
                );
            }
        }
    });
    ui.on_apply({
        let refresh_island = refresh_island.clone();
        let weak = weak.clone();
        let store = store.clone();
        let settings = settings.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                report(
                    &ui,
                    (|| {
                        let scenario = selected(&ui, &store)?;
                        if scenario != edited(&ui, &store)? {
                            anyhow::bail!("Сначала сохраните изменения или создайте копию");
                        }
                        let mut config = settings.lock().unwrap().clone();
                        let mut check = config.clone();
                        scenario.apply_privacy(&mut check)?;
                        config.active_scenario = scenario.id;
                        config.save(&store)?;
                        ui.set_active_id(config.active_scenario.as_str().into());
                        *settings.lock().unwrap() = config;
                        refresh_island();
                        Ok(format!("Активен: {}", scenario.name))
                    })(),
                );
            }
        }
    });
    ui.on_use_settings({
        let refresh_island = refresh_island.clone();
        let weak = weak.clone();
        let store = store.clone();
        let settings = settings.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                report(
                    &ui,
                    (|| {
                        let mut config = settings.lock().unwrap().clone();
                        config.active_scenario.clear();
                        config.save(&store)?;
                        ui.set_active_id(config.active_scenario.as_str().into());
                        *settings.lock().unwrap() = config;
                        refresh_island();
                        Ok("Используются общие настройки".into())
                    })(),
                );
            }
        }
    });
    ui.on_save({
        let weak = weak.clone();
        let store = store.clone();
        let settings = settings.clone();
        move |copy| {
            if let Some(ui) = weak.upgrade() {
                report(
                    &ui,
                    (|| {
                        let mut s = edited(&ui, &store)?;
                        if copy {
                            s.name =
                                format!("{} — копия", s.name.chars().take(70).collect::<String>());
                            s.id = format!(
                                "user-{}",
                                std::time::SystemTime::now()
                                    .duration_since(std::time::UNIX_EPOCH)?
                                    .as_nanos()
                            );
                        }
                        store.save_scenario(&s)?;
                        if settings.lock().unwrap().active_scenario == s.id {
                            refresh_island();
                        }
                        refresh(&ui, &store, &s.id)?;
                        Ok("Сохранено".into())
                    })(),
                );
            }
        }
    });
    ui.on_delete({
        let weak = weak.clone();
        let store = store.clone();
        let settings = settings.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                report(
                    &ui,
                    (|| {
                        let s = selected(&ui, &store)?;
                        if settings.lock().unwrap().active_scenario == s.id {
                            anyhow::bail!("Сначала выберите другой активный сценарий");
                        }
                        store.delete_scenario(&s.id)?;
                        refresh(&ui, &store, "")?;
                        Ok("Удалено".into())
                    })(),
                );
            }
        }
    });
    ui.on_import_file({
        let weak = weak.clone();
        let store = store.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                report(
                    &ui,
                    (|| {
                        let path = ui.get_file_path().to_string();
                        if std::fs::metadata(&path)?.len() > 64 * 1024 {
                            anyhow::bail!("Файл слишком велик");
                        }
                        let mut s = Scenario::from_json(&std::fs::read_to_string(path)?)?;
                        // Import never overwrites a user's existing scenario, including a built-in ID.
                        s.id = format!(
                            "user-{}",
                            std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)?
                                .as_nanos()
                        );
                        store.save_scenario(&s)?;
                        refresh(&ui, &store, &s.id)?;
                        Ok("Импортировано".into())
                    })(),
                );
            }
        }
    });
    ui.on_export_file({
        let weak = weak.clone();
        let store = store.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                report(
                    &ui,
                    (|| {
                        use std::io::Write;
                        let json = edited(&ui, &store)?.to_json()?;
                        let mut file = std::fs::OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .open(ui.get_file_path().as_str())?;
                        file.write_all(json.as_bytes())?;
                        Ok("Экспортировано".into())
                    })(),
                );
            }
        }
    });
}
