use crate::{ContextWindow, SettingsWindow};
use molvi_core::app_profile::{parse_rules, Family, Rule};
use molvi_core::{HistoryStore, Settings};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

const FAMILIES: [Family; 9] = [
    Family::General,
    Family::PersonalChat,
    Family::WorkChat,
    Family::Email,
    Family::Document,
    Family::ProjectManagement,
    Family::Developer,
    Family::Support,
    Family::Social,
];

fn process_rule(rule: &Rule) -> bool {
    !rule.process.is_empty() && rule.domain.is_empty() && rule.title_contains.is_empty()
}

fn show_profiles(ui: &ContextWindow, selected: usize) -> anyhow::Result<()> {
    let rules = parse_rules(&ui.get_app_rules())?;
    let profiles = rules.iter().filter(|r| process_rule(r)).collect::<Vec<_>>();
    let current = selected
        .checked_sub(1)
        .and_then(|i| profiles.get(i).copied());
    ui.set_profiles(ModelRc::from(Rc::new(VecModel::from(
        std::iter::once("Новый профиль".into())
            .chain(profiles.iter().map(|r| r.process.as_str().into()))
            .collect::<Vec<slint::SharedString>>(),
    ))));
    ui.set_profile_index(if current.is_some() {
        selected as i32
    } else {
        0
    });
    ui.set_app_name(current.map_or("", |r| r.process.as_str()).into());
    ui.set_app_style(current.map_or("", |r| r.style.as_str()).into());
    ui.set_family_index(
        current
            .and_then(|r| FAMILIES.iter().position(|f| *f == r.family))
            .unwrap_or_default() as i32,
    );
    Ok(())
}

fn edit_profile(
    json: &str,
    selected: usize,
    name: &str,
    style: &str,
    family: Family,
    remove: bool,
) -> anyhow::Result<(String, usize)> {
    let mut rules = parse_rules(json)?;
    let indices = rules
        .iter()
        .enumerate()
        .filter(|(_, r)| process_rule(r))
        .map(|(i, _)| i)
        .collect::<Vec<_>>();
    let index = selected
        .checked_sub(1)
        .and_then(|i| indices.get(i).copied());
    anyhow::ensure!(
        selected == 0 || index.is_some(),
        "Список изменился. Выберите профиль заново"
    );
    let name = name.trim();
    let next = if remove {
        let i = index.ok_or_else(|| anyhow::anyhow!("Выберите профиль"))?;
        anyhow::ensure!(
            rules[i].process.eq_ignore_ascii_case(name),
            "Сначала выберите профиль заново"
        );
        anyhow::ensure!(
            rules[i].scenario.is_empty(),
            "У профиля есть сценарий. Измените правило в JSON"
        );
        rules.remove(i);
        0
    } else {
        anyhow::ensure!(
            !name.is_empty() && !name.contains(['/', '\\', ':', '*', '?']),
            "Укажите имя приложения без пути, например Telegram.exe"
        );
        anyhow::ensure!(
            !indices
                .iter()
                .any(|i| Some(*i) != index && rules[*i].process.eq_ignore_ascii_case(name)),
            "Такое приложение уже есть в списке. Выберите его для изменения"
        );
        let rule = if let Some(i) = index {
            anyhow::ensure!(
                rules[i].scenario.is_empty() || rules[i].process.eq_ignore_ascii_case(name),
                "У профиля есть сценарий. Измените имя в JSON"
            );
            &mut rules[i]
        } else {
            rules.push(Rule::default());
            rules.last_mut().unwrap()
        };
        rule.process = name.into();
        rule.style = style.trim().into();
        rule.family = family;
        if selected == 0 {
            indices.len() + 1
        } else {
            selected
        }
    };
    let json = serde_json::to_string(&rules)?;
    parse_rules(&json)?;
    Ok((json, next))
}

pub fn connect(
    ui: &ContextWindow,
    settings: &SettingsWindow,
    state: Arc<Mutex<Settings>>,
    store: Arc<HistoryStore>,
) {
    settings.on_open_context({
        let weak = ui.as_weak();
        let state = state.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                let s = state.lock().unwrap().clone();
                ui.set_cloud_app(s.context_app_cloud);
                ui.set_collect_app(s.context_app);
                ui.set_app_rules(s.app_rules.clone().into());
                ui.set_collect_ocr(s.context_ocr);
                ui.set_cloud_ocr(s.context_ocr_cloud);
                ui.set_collect_title(s.context_title);
                ui.set_collect_text(s.context_text);
                ui.set_collect_selection(s.context_selection);
                ui.set_cloud_title(s.context_title_cloud);
                ui.set_cloud_text(s.context_text_cloud);
                ui.set_cloud_selection(s.context_selection_cloud);
                ui.set_excluded(s.context_excluded.into());
                ui.set_status(crate::window_context::last_status().into());
                if let Err(error) = show_profiles(&ui, 0) {
                    ui.set_status(error.to_string().into());
                    ui.set_advanced(true);
                }
                let _ = ui.show();
            }
        }
    });
    ui.on_select_profile({
        let weak = ui.as_weak();
        move |index| {
            if let Some(ui) = weak.upgrade() {
                if let Err(error) = show_profiles(&ui, index as usize) {
                    ui.set_status(error.to_string().into());
                }
            }
        }
    });
    ui.on_update_profile({
        let weak = ui.as_weak();
        move |remove| {
            if let Some(ui) = weak.upgrade() {
                let result = edit_profile(
                    &ui.get_app_rules(),
                    ui.get_profile_index() as usize,
                    &ui.get_app_name(),
                    &ui.get_app_style(),
                    FAMILIES
                        .get(ui.get_family_index() as usize)
                        .copied()
                        .unwrap_or_default(),
                    remove,
                )
                .and_then(|(json, index)| {
                    ui.set_app_rules(json.into());
                    show_profiles(&ui, index)
                });
                ui.set_status(match result {
                    Ok(()) => "Список изменён. Нажмите «Сохранить», чтобы применить.".into(),
                    Err(error) => error.to_string().into(),
                });
            }
        }
    });
    ui.on_save({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                let mut s = state.lock().unwrap().clone();
                let rules = ui.get_app_rules().to_string();
                if let Err(error) = molvi_core::app_profile::parse_rules(&rules) {
                    ui.set_status(error.to_string().into());
                    return;
                }
                s.context_app_cloud = ui.get_cloud_app();
                s.context_app = ui.get_collect_app();
                s.app_rules = rules;
                s.context_ocr = ui.get_collect_ocr();
                s.context_ocr_cloud = ui.get_cloud_ocr();
                s.context_title = ui.get_collect_title();
                s.context_text = ui.get_collect_text();
                s.context_selection = ui.get_collect_selection();
                s.context_title_cloud = ui.get_cloud_title();
                s.context_text_cloud = ui.get_cloud_text();
                s.context_selection_cloud = ui.get_cloud_selection();
                s.context_excluded = ui.get_excluded().to_string();
                match s.save(&store) {
                    Ok(()) => {
                        *state.lock().unwrap() = s;
                        ui.set_status("Сохранено. Применится к следующей диктовке.".into());
                    }
                    Err(e) => ui.set_status(e.to_string().into()),
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_editor_preserves_advanced_rules_and_never_grants_permissions() {
        let json = r#"[{"process":"mail.exe","title_contains":"Work","family":"work_chat"},{"process":"mail.exe","scenario":"local"}]"#;
        let (json, i) =
            edit_profile(json, 1, "mail.exe", "Без приветствия", Family::Email, false).unwrap();
        let rules = parse_rules(&json).unwrap();
        assert_eq!(rules[0].family, Family::WorkChat);
        assert_eq!(rules[1].scenario, "local");
        assert_eq!(rules[1].family, Family::Email);
        assert!(edit_profile(&json, i, "mail.exe", "", Family::General, true).is_err());
        assert!(edit_profile(&json, 0, "MAIL.exe", "", Family::General, false).is_err());
        let (json, i) =
            edit_profile(&json, 0, "todo.exe", "", Family::ProjectManagement, false).unwrap();
        let rules = parse_rules(&json).unwrap();
        assert_eq!(
            molvi_core::app_profile::resolve(&rules, "TODO.EXE", None, None).0,
            Family::ProjectManagement
        );
        let (json, _) = edit_profile(&json, i, "todo.exe", "", Family::General, true).unwrap();
        assert_eq!(parse_rules(&json).unwrap().len(), 2);
    }
}
