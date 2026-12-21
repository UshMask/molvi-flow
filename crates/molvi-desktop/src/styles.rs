use crate::{SettingsWindow, StyleRow};
use molvi_core::{
    settings::{DictationStyle, MAX_PINNED_STYLES},
    Settings,
};
use slint::{ComponentHandle, Model, VecModel};

pub fn icon(options: &slint::ModelRc<crate::StyleIcon>, key: &str) -> crate::StyleIcon {
    options
        .iter()
        .find(|item| item.key == key)
        .unwrap_or_default()
}

// Edits stay in the settings window until the ordinary Save transaction.
fn draft(ui: &SettingsWindow) -> Vec<StyleRow> {
    let mut rows: Vec<_> = ui.get_styles().iter().collect();
    if let Some(row) = rows.get_mut(ui.get_style_index() as usize) {
        *row = StyleRow {
            name: ui.get_style_name(),
            badge: ui.get_style_badge(),
            icon: ui.get_style_icon(),
            prompt: ui.get_style_prompt(),
            gguf: ui.get_style_gguf(),
            pinned: ui.get_style_pinned(),
        };
    }
    rows
}

fn show(ui: &SettingsWindow, rows: Vec<StyleRow>, index: usize) {
    let index = index.min(rows.len().saturating_sub(1));
    let row = rows.get(index).cloned().unwrap_or_default();
    ui.set_other_pins(rows.iter().filter(|r| r.pinned).count() as i32 - i32::from(row.pinned));
    ui.set_style_index(if rows.is_empty() { -1 } else { index as i32 });
    ui.set_style_name(row.name);
    ui.set_style_badge(row.badge);
    ui.set_style_icon(row.icon);
    ui.set_style_prompt(row.prompt);
    ui.set_style_gguf(row.gguf);
    ui.set_style_pinned(row.pinned);
    ui.set_confirm_style_delete(false);
    ui.set_styles(std::rc::Rc::new(VecModel::from(rows)).into());
}

pub fn load(ui: &SettingsWindow, settings: &Settings) {
    show(
        ui,
        settings
            .dictation_styles
            .iter()
            .map(|s| StyleRow {
                name: s.name.as_str().into(),
                badge: s.badge.as_str().into(),
                icon: icon(&ui.get_style_options(), &s.icon),
                prompt: s.prompt.as_str().into(),
                gguf: s.gguf.as_str().into(),
                pinned: s.pinned,
            })
            .collect(),
        ui.get_style_index().max(0) as usize,
    );
}

pub fn connect(ui: &SettingsWindow) {
    let weak = ui.as_weak();
    ui.on_choose_style_model(move || {
        if let Some(ui) = weak.upgrade() {
            match crate::model_controls::choose_gguf() {
                Ok(Some(path)) => ui.set_style_gguf(path.to_string_lossy().as_ref().into()),
                Ok(None) => {}
                Err(e) => ui.set_settings_status(e.to_string().into()),
            }
        }
    });
    let weak = ui.as_weak();
    ui.on_select_style(move |i| {
        if let Some(ui) = weak.upgrade() {
            show(&ui, draft(&ui), i as usize)
        }
    });
    let weak = ui.as_weak();
    ui.on_add_style(move || {
        if let Some(ui) = weak.upgrade() {
            let mut rows = draft(&ui);
            let mut n = 1;
            while rows
                .iter()
                .any(|r| r.pinned && r.badge.trim() == n.to_string())
            {
                n += 1;
            }
            let i = rows.len();
            rows.push(StyleRow {
                name: format!("Стиль {}", i + 1).into(),
                badge: n.to_string().into(),
                icon: Default::default(),
                prompt: ui.get_ai_prompt(),
                gguf: Default::default(),
                pinned: rows.iter().filter(|s| s.pinned).count() < MAX_PINNED_STYLES,
            });
            show(&ui, rows, i)
        }
    });
    let weak = ui.as_weak();
    ui.on_remove_style(move || {
        if let Some(ui) = weak.upgrade() {
            let mut rows = draft(&ui);
            let i = ui.get_style_index() as usize;
            if i < rows.len() {
                rows.remove(i);
                show(&ui, rows, i);
            }
        }
    });
    let weak = ui.as_weak();
    ui.on_raise_style(move || {
        if let Some(ui) = weak.upgrade() {
            let mut rows = draft(&ui);
            let i = ui.get_style_index() as usize;
            if i > 0 && i < rows.len() {
                rows.swap(i, i - 1);
                show(&ui, rows, i - 1);
            }
        }
    });
}

pub fn read(ui: &SettingsWindow) -> Result<Vec<DictationStyle>, String> {
    let mut badges = std::collections::HashSet::new();
    draft(ui)
        .into_iter()
        .enumerate()
        .map(|(i, row)| {
            let badge = row.badge.trim();
            let key = row.icon.key.as_str();
            let error = if row.name.trim().is_empty() || row.prompt.trim().is_empty() {
                Some("заполните название и инструкцию")
            } else if key.is_empty() && !(1..=2).contains(&badge.chars().count()) {
                Some("используйте 1–2 символа для кнопки")
            } else if !row.gguf.trim().is_empty()
                && molvi_core::local_llm::model_path(&row.gguf).is_err()
            {
                Some("укажите полный путь к файлу GGUF или сбросьте модель")
            } else if row.pinned
                && !badges.insert(if key.is_empty() {
                    format!("text:{}", badge.to_lowercase())
                } else {
                    format!("icon:{key}")
                })
            {
                Some("такой знак уже есть на островке")
            } else {
                None
            };
            if let Some(msg) = error {
                ui.invoke_select_style(i as i32);
                return Err(format!("Стиль {} — {msg}", i + 1));
            }
            Ok(DictationStyle {
                name: row.name.trim().into(),
                badge: badge.into(),
                icon: key.into(),
                prompt: row.prompt.trim().into(),
                gguf: row.gguf.trim().into(),
                pinned: row.pinned,
            })
        })
        .collect()
}

// Resolve against the same snapshot used for planning and privacy checks.
pub fn apply(settings: &mut Settings, slot: i32) {
    if let Some(style) = settings
        .dictation_styles
        .iter()
        .filter(|s| s.pinned)
        .nth(slot as usize)
    {
        settings.ai_prompt.clone_from(&style.prompt);
        if !style.gguf.is_empty() {
            settings.local_llm_enabled = true;
            settings.local_llm_path.clone_from(&style.gguf);
        }
    }
}
