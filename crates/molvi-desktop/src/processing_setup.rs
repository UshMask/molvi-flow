//! Check only local configuration before enabling a quick action. No requests,
//! model initialization or microphone access on a click.
use crate::{
    context::ActiveAppContext, coordinator, recording, IslandWindow, ProcessingSetupWindow,
    SettingsWindow,
};
use anyhow::{ensure, Result};
use molvi_core::{
    target::{TargetHistory, TargetWindow},
    HistoryStore, Settings, TranslationBackend,
};
use slint::ComponentHandle;
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy)]
enum Action {
    Translation,
    Editing,
}

impl Action {
    fn check(self, settings: &Settings, store: &HistoryStore, process: &str) -> Result<()> {
        let scene = recording::resolve_scenario(settings, store, process)?;
        let mode = match self {
            Self::Translation => "TRANSLATE_ONLY",
            Self::Editing => "POLISH_ONLY",
        };
        coordinator::plan(settings, scene.as_ref(), mode)?;
        let model = match self {
            Self::Translation if settings.translation_backend == TranslationBackend::Gguf => {
                &settings.translation_gguf_path
            }
            Self::Editing if settings.local_llm_enabled => &settings.local_llm_path,
            Self::Translation => {
                ensure!(
                    !settings.translate_model.trim().is_empty(),
                    "Укажите модель перевода."
                );
                coordinator::translation_client(settings)?;
                return Ok(());
            }
            Self::Editing => {
                ensure!(
                    settings.llm_url.trim().is_empty() || !settings.llm_model.trim().is_empty(),
                    "Укажите модель редактирования."
                );
                coordinator::polish_client(settings)?;
                return Ok(());
            }
        };
        let path = molvi_core::local_llm::model_path(model)?;
        molvi_core::local_llm::check_installation(&path)?;
        Ok(())
    }

    fn set(self, window: &IslandWindow, enabled: bool) {
        match self {
            Self::Translation => {
                window.set_is_translation_active(enabled);
                window.set_override_translation(true);
            }
            Self::Editing => {
                window.set_is_ai_polish_active(enabled);
                window.set_override_polish(true);
            }
        }
    }

    fn finish(self, window: &IslandWindow, prompt: &ProcessingSetupWindow, result: Result<()>) {
        self.set(window, result.is_ok());
        if let Err(error) = result {
            prompt.set_translation(matches!(self, Self::Translation));
            prompt.set_reason(error.to_string().into());
            let _ = prompt.show();
            #[cfg(windows)]
            crate::center_window_on_active_monitor_keep_size("Настройка диктовки — Molvi Flow");
        }
    }
}

pub fn connect(
    window: &IslandWindow,
    prompt: &ProcessingSetupWindow,
    settings: &SettingsWindow,
    state: Arc<Mutex<Settings>>,
    store: Arc<HistoryStore>,
    targets: Arc<Mutex<TargetHistory>>,
) {
    let weak = prompt.as_weak();
    prompt.on_dismiss(move || {
        if let Some(ui) = weak.upgrade() {
            let _ = ui.hide();
        }
    });
    let ui = settings.as_weak();
    let island = window.as_weak();
    let weak = prompt.as_weak();
    prompt.on_configure(move || {
        if let (Some(prompt), Some(settings), Some(w)) =
            (weak.upgrade(), ui.upgrade(), island.upgrade())
        {
            let translation = prompt.get_translation();
            let tab = if translation { 2 } else { 3 };
            settings.invoke_navigate(tab);
            if settings.get_active_tab() != tab {
                return;
            }
            if translation {
                settings.set_translate_options(true);
            } else {
                settings.set_edit_options(true);
            }
            let _ = prompt.hide();
            settings.set_settings_status(prompt.get_reason());
            w.invoke_open_settings();
        }
    });
    let bind = |action: Action| {
        let weak = window.as_weak();
        let dialog = prompt.as_weak();
        let state = state.clone();
        let store = store.clone();
        let targets = targets.clone();
        move || {
            let Some(w) = weak.upgrade() else { return };
            let (active, overridden) = match action {
                Action::Translation => {
                    (w.get_is_translation_active(), w.get_override_translation())
                }
                Action::Editing => (w.get_is_ai_polish_active(), w.get_override_polish()),
            };
            if active {
                action.set(&w, false);
                if overridden {
                    return;
                }
            }
            let revision = w.get_plan_revision();
            let config = state.lock().unwrap().clone();
            let pid = targets
                .lock()
                .unwrap()
                .observe(TargetWindow::current())
                .process_id();
            let store = store.clone();
            let (weak, dialog) = (weak.clone(), dialog.clone());
            tokio::task::spawn_blocking(move || {
                let process = ActiveAppContext::for_process(pid).process_name;
                let result = action.check(&config, &store, &process);
                let _ = slint::invoke_from_event_loop(move || {
                    let (Some(w), Some(prompt)) = (weak.upgrade(), dialog.upgrade()) else {
                        return;
                    };
                    if w.get_plan_revision() != revision
                        || w.get_is_preparing()
                        || w.get_is_listening()
                        || w.get_is_processing()
                    {
                        return;
                    }
                    if !active || result.is_err() {
                        action.finish(&w, &prompt, result);
                    }
                });
            });
        }
    };
    window.on_toggle_translation(bind(Action::Translation));
    window.on_toggle_ai_polish(bind(Action::Editing));
}

#[cfg(test)]
pub(crate) fn check_prompts() {
    let store = Arc::new(HistoryStore::open_in_memory().unwrap());
    let config = Settings {
        translation_backend: TranslationBackend::Gguf,
        local_llm_enabled: true,
        local_llm_path: String::new(),
        translation_gguf_path: r"C:\missing-molvi-qa\absent.gguf".into(),
        ..Default::default()
    };
    let w = IslandWindow::new().unwrap();
    let ui = SettingsWindow::new().unwrap();
    let dialog = ProcessingSetupWindow::new().unwrap();
    connect(
        &w,
        &dialog,
        &ui,
        Arc::new(Mutex::new(config.clone())),
        store.clone(),
        Default::default(),
    );
    let weak = ui.as_weak();
    w.on_open_settings(move || weak.unwrap().show().unwrap());
    for (action, tab, name) in [
        (Action::Translation, 2, "setup-translation"),
        (Action::Editing, 3, "setup-editing"),
    ] {
        let error = action.check(&config, &store, "test.exe").unwrap_err();
        action.finish(&w, &dialog, Err(error));
        assert!(dialog.window().is_visible());
        assert!(!w.get_is_translation_active() && !w.get_is_ai_polish_active());
        assert!(!dialog.get_reason().is_empty());
        crate::ui_tests::snapshot(&dialog, name, 456, 224);
        dialog.show().unwrap();
        dialog.invoke_dismiss();
        assert!(!dialog.window().is_visible() && !ui.window().is_visible());
        dialog.show().unwrap();
        dialog.invoke_configure();
        assert!(ui.window().is_visible() && !dialog.window().is_visible());
        assert_eq!(ui.get_active_tab(), tab);
        assert!(if tab == 2 {
            ui.get_translate_options()
        } else {
            ui.get_edit_options()
        });
        ui.hide().unwrap();
        action.finish(&w, &dialog, Ok(()));
        assert!(!dialog.window().is_visible());
        assert_eq!(w.get_is_translation_active(), tab == 2);
        assert_eq!(w.get_is_ai_polish_active(), tab == 3);
        action.set(&w, false);
    }
}
