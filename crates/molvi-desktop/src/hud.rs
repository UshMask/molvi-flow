//! Text Selection HUD runtime: speculative draft/refinement and window state.
//!
//! The UI thread only starts a speculative run; updates (Draft -> Final/Failed) are
//! forwarded to the Slint window from a tokio task. A generation counter cancels
//! stale runs when the user picks another action or closes the HUD.

use crate::HudWindow;
use molvi_core::{ClipboardInjector, ClipboardKeeper, SpeculativeConfig};
use molvi_core::{HudAction, Refiner, SpeculativeEngine, SpeculativeUpdate};
use slint::{ComponentHandle, Weak};
use std::sync::{Arc, Mutex};

/// Refiner backed by the user's cloud LLM key (RouterAI / Groq).
pub struct KeyringRefiner {
    pub process: String,
    pub force_local: bool,
    pub guidance: String,
    pub settings: Arc<Mutex<molvi_core::Settings>>,
    pub store: Arc<molvi_core::HistoryStore>,
}

impl Refiner for KeyringRefiner {
    fn refine<'a>(
        &'a self,
        action: HudAction,
        text: &'a str,
    ) -> molvi_core::pipeline::BoxFuture<'a, anyhow::Result<String>> {
        Box::pin(async move {
            let settings = self
                .settings
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let local_only = self.force_local
                || crate::recording::resolve_scenario(&settings, &self.store, &self.process)?
                    .is_some_and(|s| s.local_only);
            let local = if action == HudAction::Translate {
                settings.translation_backend.is_local()
            } else {
                crate::coordinator::local_polish(&settings)
            };
            if local_only && !local {
                return Err(anyhow::anyhow!(
                    "В локальном сценарии облачная обработка выделения отключена"
                ));
            }
            let client = if action == HudAction::Translate {
                crate::coordinator::translation_client(&settings)?
            } else {
                crate::coordinator::polish_client(&settings)?
            };
            let result = match action {
                HudAction::Translate => {
                    client
                        .edit_selection(
                            text,
                            &crate::coordinator::translation_instruction(&settings),
                        )
                        .await
                }
                HudAction::FixAndPolish => client.fix_and_polish(text, &self.guidance).await,
                HudAction::MakeProfessional => client.make_professional(text).await,
                HudAction::Summarize => client.summarize_text(text).await,
                HudAction::AskAi => client.ask_ai(text, &self.guidance).await,
            }?;
            if settings.protect_code && !molvi_core::code_protection::preserved(text, &result) {
                return Err(anyhow::anyhow!(
                    "Обработка изменила защищённый код. Исходный текст сохранён."
                ));
            }
            Ok(result)
        })
    }
}

/// Bumps the generation so late updates of a previous action are ignored.
pub type Generation = tokio::sync::watch::Sender<u64>;

pub fn cancel(generation: &Arc<Generation>) {
    generation.send_modify(|value| *value = value.wrapping_add(1));
}

async fn next_update(
    changes: &mut tokio::sync::watch::Receiver<u64>,
    updates: &mut tokio::sync::mpsc::UnboundedReceiver<SpeculativeUpdate>,
) -> Option<SpeculativeUpdate> {
    tokio::select! {
        biased;
        _ = changes.changed() => None,
        update = updates.recv() => update,
    }
}

/// Runs one action speculatively and streams updates into the HUD.
pub fn spawn_updates(
    hud: Weak<HudWindow>,
    engine: Arc<SpeculativeEngine>,
    action: HudAction,
    selection: String,
    generation: Arc<Generation>,
) {
    cancel(&generation);
    let mut changes = generation.subscribe();
    let my_generation = *changes.borrow_and_update();

    // Immediate loading state; the local draft arrives through the receiver.
    {
        let weak = hud.clone();
        let mode = action.label().to_string();
        let generation = generation.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if *generation.borrow() != my_generation {
                return;
            }
            if let Some(hud) = weak.upgrade() {
                hud.set_can_apply(false);
                hud.set_prompt_title("Обработка текста".into());
                hud.set_current_mode(mode.into());
                hud.set_has_result(false);
                hud.set_final_result("".into());
                hud.set_speculative_draft("".into());
                hud.set_is_loading(true);
            }
        });
    }

    let run = match engine.run(action, selection) {
        Ok(run) => run,
        Err(err) => {
            let weak = hud.clone();
            let message = err.to_string();
            let generation = generation.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if *generation.borrow() != my_generation {
                    return;
                }
                if let Some(hud) = weak.upgrade() {
                    hud.set_can_apply(false);
                    hud.set_is_loading(false);
                    hud.set_has_result(true);
                    hud.set_final_result(message.into());
                }
            });
            return;
        }
    };

    let mut updates = run.updates();
    tokio::spawn(async move {
        let _run = run; // keeps the run alive so Drop cancels the refiner
        while let Some(update) = next_update(&mut changes, &mut updates).await {
            let terminal = matches!(
                update,
                SpeculativeUpdate::Final { .. } | SpeculativeUpdate::Failed { .. }
            );
            let weak = hud.clone();
            let generation = generation.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if *generation.borrow() != my_generation {
                    return;
                }
                if let Some(hud) = weak.upgrade() {
                    match update {
                        SpeculativeUpdate::Draft { text } => {
                            hud.set_speculative_draft(text.into());
                            hud.set_is_loading(true);
                            hud.set_has_result(false);
                        }
                        SpeculativeUpdate::Final { text } => {
                            hud.set_can_apply(!text.trim().is_empty());
                            hud.set_speculative_draft("".into());
                            hud.set_is_loading(false);
                            hud.set_has_result(true);
                            hud.set_final_result(text.into());
                        }
                        SpeculativeUpdate::Failed { message } => {
                            hud.set_can_apply(false);
                            hud.set_speculative_draft("".into());
                            hud.set_is_loading(false);
                            hud.set_has_result(true);
                            hud.set_final_result(message.into());
                        }
                    }
                }
            });
            if terminal {
                break;
            }
        }
    });
}

/// Wires the selection workflow to the shared foreground coordinator.
pub fn connect(
    hud_window: &HudWindow,
    settings_state: Arc<Mutex<molvi_core::Settings>>,
    history_store: Arc<molvi_core::HistoryStore>,
    sessions: molvi_core::session::SessionCoordinator,
) -> Arc<dyn Fn(Option<HudAction>) + Send + Sync> {
    let hud_weak = hud_window.as_weak();
    // Ownership begins before clipboard capture and ends after cleanup/output.
    let hud_generation = Arc::new(tokio::sync::watch::channel(0u64).0);
    let hud_selection = Arc::new(Mutex::new(String::new()));
    let hud_keeper: Arc<Mutex<Option<ClipboardKeeper>>> = Arc::new(Mutex::new(None));
    let hud_lease = Arc::new(Mutex::new(None::<Arc<molvi_core::session::SelectionLease>>));

    let hud_engine = {
        let keeper = hud_keeper.clone();
        let settings = settings_state.clone();
        Arc::new(move || {
            let process = keeper
                .lock()
                .unwrap()
                .as_ref()
                .map(|k| {
                    crate::context::ActiveAppContext::for_process(k.target_process()).process_name
                })
                .unwrap_or_default();
            let mut config = SpeculativeConfig::default();
            let prefs = settings.lock().unwrap_or_else(|e| e.into_inner());
            if prefs.local_llm_enabled
                || prefs.translation_backend == molvi_core::TranslationBackend::Gguf
            {
                config.refine_timeout = std::time::Duration::from_secs(140);
            }
            Arc::new(
                SpeculativeEngine::new(config).with_refiner(Arc::new(KeyringRefiner {
                    guidance: "Общий текст".into(),
                    settings: settings.clone(),
                    store: history_store.clone(),
                    process,
                    force_local: false,
                })),
            )
        })
    };

    let open_hud = {
        let preferences = settings_state.clone();
        let hud_weak = hud_weak.clone();
        let hud_engine = Arc::clone(&hud_engine);
        let hud_generation = Arc::clone(&hud_generation);
        let hud_selection = Arc::clone(&hud_selection);
        let hud_keeper = Arc::clone(&hud_keeper);
        Arc::new(
            move |selection: String, action: Option<HudAction>, keeper: Option<ClipboardKeeper>| {
                *hud_selection.lock().unwrap_or_else(|e| e.into_inner()) = selection.clone();
                *hud_keeper.lock().unwrap_or_else(|e| e.into_inner()) = keeper;
                cancel(&hud_generation);

                if let Some(h) = hud_weak.upgrade() {
                    let prefs = preferences.lock().unwrap().clone();
                    h.set_delivery_error("".into());
                    h.set_panel_opacity(prefs.hud_opacity as f32 / 100.0);
                    h.set_can_apply(false);
                    h.set_prompt_title(
                        if action.is_some() {
                            "Обработка текста"
                        } else {
                            "Действия с текстом"
                        }
                        .into(),
                    );
                    h.set_current_mode(action.map(|a| a.label()).unwrap_or("").into());
                    h.set_speculative_draft("".into());
                    h.set_final_result("".into());
                    h.set_has_result(false);
                    h.set_is_loading(action.is_some());
                    let _ = h.show();
                    #[cfg(target_os = "windows")]
                    crate::position_hud_with_anchor(crate::HUD_TITLE, prefs.hud_anchor);
                }

                if let Some(action) = action {
                    spawn_updates(
                        hud_weak.clone(),
                        hud_engine(),
                        action,
                        selection,
                        Arc::clone(&hud_generation),
                    );
                }
            },
        )
    };

    let launch_hud = {
        let open_hud = Arc::clone(&open_hud);
        let hud_weak = hud_weak.clone();
        let sessions = sessions.clone();
        let settings = settings_state.clone();
        let hud_lease = hud_lease.clone();
        Arc::new(move |action: Option<HudAction>| {
            if !settings.lock().unwrap().hud_enabled {
                return;
            }
            let Some(lease) = sessions.begin_selection() else {
                tracing::info!("Selection HUD rejected: another foreground operation is active");
                return;
            };
            let lease = Arc::new(lease);
            *hud_lease.lock().unwrap() = Some(lease.clone());
            let open_hud = Arc::clone(&open_hud);
            let hud_weak = hud_weak.clone();
            let hud_lease = hud_lease.clone();
            tokio::spawn(async move {
                let result = ClipboardKeeper::capture_selection(180).await;
                let _ = slint::invoke_from_event_loop(move || {
                    let current = hud_lease
                        .lock()
                        .unwrap()
                        .as_ref()
                        .is_some_and(|active| Arc::ptr_eq(active, &lease));
                    if !current {
                        if let Ok((keeper, _)) = result {
                            keeper.restore();
                        }
                        return;
                    }
                    match result {
                        Ok((keeper, text)) => open_hud(text, action, Some(keeper)),
                        Err(err) => {
                            let message =
                                format!("{err}. Выделите текст в любом приложении и повторите.");
                            if let Some(h) = hud_weak.upgrade() {
                                h.set_can_apply(false);
                                h.set_delivery_error("".into());
                                h.set_prompt_title("Molviflow HUD".into());
                                h.set_current_mode("".into());
                                h.set_speculative_draft("".into());
                                h.set_is_loading(false);
                                h.set_has_result(true);
                                h.set_final_result(message.into());
                                let _ = h.show();
                                #[cfg(target_os = "windows")]
                                crate::position_hud_near_cursor(crate::HUD_TITLE);
                            }
                        }
                    }
                });
            });
        })
    };

    let run_hud_action = {
        let hud_weak = hud_weak.clone();
        let hud_engine = Arc::clone(&hud_engine);
        let hud_selection = Arc::clone(&hud_selection);
        let hud_generation = Arc::clone(&hud_generation);
        let hud_lease = hud_lease.clone();
        Arc::new(move |action: HudAction| {
            if hud_lease.lock().unwrap().is_none() {
                return;
            }
            let text = hud_selection
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if text.trim().is_empty() {
                return;
            }
            spawn_updates(
                hud_weak.clone(),
                hud_engine(),
                action,
                text,
                Arc::clone(&hud_generation),
            );
        })
    };

    hud_window.on_action_translate({
        let run = Arc::clone(&run_hud_action);
        move || run(HudAction::Translate)
    });
    hud_window.on_action_fix({
        let run = Arc::clone(&run_hud_action);
        move || run(HudAction::FixAndPolish)
    });
    hud_window.on_action_business({
        let run = Arc::clone(&run_hud_action);
        move || run(HudAction::MakeProfessional)
    });
    hud_window.on_action_summarize({
        let run = Arc::clone(&run_hud_action);
        move || run(HudAction::Summarize)
    });

    hud_window.on_apply_replace({
        let hud_weak = hud_weak.clone();
        let hud_keeper = Arc::clone(&hud_keeper);
        let hud_generation = Arc::clone(&hud_generation);
        let hud_lease = hud_lease.clone();
        move || {
            let Some(h) = hud_weak.upgrade() else { return };
            if !h.get_can_apply() {
                return;
            }
            let text = h.get_final_result().to_string();
            if text.trim().is_empty() {
                return;
            }
            let Some(lease) = hud_lease.lock().unwrap().take() else {
                return;
            };
            cancel(&hud_generation);
            let keeper = hud_keeper.lock().unwrap_or_else(|e| e.into_inner()).take();
            let weak = h.as_weak();
            let generation = hud_generation.clone();
            let version = *generation.borrow();
            h.set_can_apply(false);
            let _ = h.hide();
            tokio::spawn(async move {
                let result = match keeper {
                    Some(keeper) => keeper.replace_selection(&text).await,
                    None => Err(anyhow::anyhow!("Нет сохранённого выделения для замены")),
                };
                if let Err(err) = result {
                    tracing::error!("HUD apply failed: {err}");
                    let _ = slint::invoke_from_event_loop(move || {
                        if *generation.borrow() != version {
                            return;
                        }
                        if let Some(h) = weak.upgrade() {
                            // The keeper is consumed. Never repeat a potentially partial insert.
                            h.set_current_mode("Проверьте поле перед повторной вставкой".into());
                            h.set_delivery_error(err.to_string().into());
                            h.set_can_apply(false);
                            let _ = h.show();
                            #[cfg(windows)]
                            crate::position_hud_near_cursor(crate::HUD_TITLE);
                        }
                    });
                }
                drop(lease);
            });
        }
    });

    hud_window.on_copy_result({
        let hud_weak = hud_weak.clone();
        move || {
            if let Some(h) = hud_weak.upgrade() {
                let text = h.get_final_result().to_string();
                if !text.trim().is_empty() {
                    h.set_current_mode(match ClipboardInjector::copy_text(&text) {
                        Ok(()) => "Скопировано".into(),
                        Err(error) => format!("Не удалось скопировать: {error}").into(),
                    });
                }
            }
        }
    });

    hud_window.on_close_hud({
        let hud_weak = hud_weak.clone();
        let hud_keeper = Arc::clone(&hud_keeper);
        let hud_generation = Arc::clone(&hud_generation);
        let hud_lease = hud_lease.clone();
        let hud_selection = hud_selection.clone();
        move || {
            cancel(&hud_generation);
            if let Some(keeper) = hud_keeper.lock().unwrap_or_else(|e| e.into_inner()).take() {
                keeper.restore();
            }
            hud_selection.lock().unwrap().clear();
            hud_lease.lock().unwrap().take();
            if let Some(h) = hud_weak.upgrade() {
                h.set_can_apply(false);
                let _ = h.hide();
            }
        }
    });

    // Dev/QA entry point: open the HUD with a synthetic selection.
    // --hud-demo runs Fix&Polish immediately; --hud-demo-toolbar shows the action toolbar.
    if std::env::args().any(|arg| arg == "--hud-demo" || arg == "--hud-demo-toolbar") {
        let toolbar_only = std::env::args().any(|arg| arg == "--hud-demo-toolbar");
        let open_hud = Arc::clone(&open_hud);
        let sessions = sessions.clone();
        let hud_lease = hud_lease.clone();
        slint::Timer::single_shot(std::time::Duration::from_millis(1200), move || {
            let Some(lease) = sessions.begin_selection() else {
                return;
            };
            *hud_lease.lock().unwrap() = Some(Arc::new(lease));
            open_hud(
                "Пример выделенного текста: на расте пишем код и пушим в гитхаб".to_string(),
                if toolbar_only {
                    None
                } else {
                    Some(HudAction::FixAndPolish)
                },
                None,
            );
        });
    }

    launch_hud
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn closing_hud_wakes_pending_update_and_rejects_queued_final() {
        let generation = Arc::new(tokio::sync::watch::channel(0).0);
        let mut changes = generation.subscribe();
        let (tx, mut updates) = tokio::sync::mpsc::unbounded_channel();
        let cancellation = generation.clone();
        let task = tokio::spawn(async move {
            tokio::task::yield_now().await;
            cancel(&cancellation);
        });
        let update = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            next_update(&mut changes, &mut updates),
        )
        .await
        .unwrap();
        assert!(
            update.is_none(),
            "closing must not wait for the refiner timeout"
        );
        task.await.unwrap();
        tx.send(SpeculativeUpdate::Final {
            text: "obsolete".into(),
        })
        .unwrap();
        cancel(&generation);
        assert!(
            next_update(&mut changes, &mut updates).await.is_none(),
            "cancellation must win over a queued final result"
        );
    }
}
