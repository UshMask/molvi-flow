//! Recording and wake-trigger UI adapter. Processing/output live in ApplicationCoordinator.
use crate::{
    application,
    context::{ActiveAppContext, AppCategory},
    live_preview, rewind, session_message, show_error, sound, wake, IslandWindow, PreviewWindow,
    SettingsWindow,
};
use molvi_core::{
    capture::{CaptureHandle, CaptureService},
    scenario::{Scenario, Stage},
    session::{SessionCoordinator, SessionState, SessionTicket},
    target::{TargetHistory, TargetWindow},
    HistoryStore, LocalEngine, Settings,
};
use slint::ComponentHandle;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::time::Instant;

const WAKE_START_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(3500);

/// Quick toggles are temporary, independent overrides. Tapping translation does
/// not implicitly allow AI polishing on a process with a different default.
pub fn island_mode(w: &IslandWindow) -> &'static str {
    let polish = w.get_override_polish().then(|| w.get_is_ai_polish_active());
    let translate = w
        .get_override_translation()
        .then(|| w.get_is_translation_active());
    match (polish, translate) {
        (None, None) => "RU",
        (None, Some(true)) => "EN",
        (None, Some(false)) => "NO_TRANSLATE",
        (Some(true), None) => "POLISH",
        (Some(false), None) => "NO_POLISH",
        (Some(true), Some(true)) => "BOTH",
        (Some(false), Some(false)) => "RAW",
        (Some(true), Some(false)) => "POLISH_ONLY",
        (Some(false), Some(true)) => "TRANSLATE_ONLY",
    }
}

pub fn resolve_scenario(
    config: &Settings,
    store: &HistoryStore,
    process: &str,
) -> anyhow::Result<Option<Scenario>> {
    let by_app = if config.context_app && !molvi_core::context::excluded(config, process) {
        let rules = molvi_core::app_profile::parse_rules(&config.app_rules)?;
        molvi_core::app_profile::scene_for_process(&rules, process)
    } else {
        None
    };
    if config.active_scenario.is_empty() && by_app.is_none() {
        return Ok(None);
    }
    let scenarios = store.scenarios()?;
    let lookup = |id: &str| {
        scenarios
            .iter()
            .find(|s| s.id == id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("Выбранный сценарий не найден"))
    };
    let active = (!config.active_scenario.is_empty())
        .then(|| lookup(&config.active_scenario))
        .transpose()?;
    // An automatic profile must never weaken an explicitly selected local-only policy.
    if let Some(id) = by_app {
        if !active.as_ref().is_some_and(|s| s.local_only) {
            return lookup(&id).map(Some);
        }
    }
    Ok(active)
}

fn prepare(
    config: &mut Settings,
    store: &HistoryStore,
    process: &str,
    mode: &str,
) -> anyhow::Result<Option<Scenario>> {
    let mut scene = resolve_scenario(config, store, process)?;
    let stages = crate::coordinator::plan(config, scene.as_ref(), mode)?;
    if let Some(scene) = &mut scene {
        scene.stages = stages;
        scene.apply_privacy(config)?;
        config.active_scenario = scene.id.clone();
    } else {
        config.ai_polish_enabled = stages.contains(&Stage::Polish);
        config.translate_enabled = stages.contains(&Stage::Translate);
    }
    Ok(scene)
}

struct WakeRecording {
    ticket: SessionTicket,
    epoch: Arc<AtomicBool>,
    activated_at: Instant,
    heard_speech: bool,
    ended: bool,
}
impl WakeRecording {
    fn is_recording(&self) -> bool {
        matches!(
            self.ticket.state(),
            Some(SessionState::Preparing | SessionState::Recording)
        )
    }
}

pub struct Services {
    pub history_store: Arc<HistoryStore>,
    pub settings_state: Arc<Mutex<Settings>>,
    pub capture: CaptureService,
    pub local_engine: Arc<Option<LocalEngine>>,
    pub target_history: Arc<Mutex<TargetHistory>>,
    pub rewind_service: rewind::RewindService,
    pub wake_service: Arc<wake::WakeWordService>,
    pub wake_rx: tokio::sync::mpsc::UnboundedReceiver<wake::WakeEvent>,
}
#[derive(Clone, Copy, PartialEq)]
enum Origin {
    Home,
    Shortcut,
    Wake,
}

pub struct Bindings {
    pub start: Arc<dyn Fn(&str) + Send + Sync>,
    pub stop: Arc<dyn Fn() + Send + Sync>,
    pub cancel: Arc<dyn Fn() + Send + Sync>,
    pub rewind: Arc<dyn Fn() + Send + Sync>,
    pub started: Arc<Mutex<Option<Instant>>>,
    pub status_timer: slint::Timer,
}
pub fn connect(
    services: Services,
    sessions: SessionCoordinator,
    window_weak: slint::Weak<IslandWindow>,
    preview_weak: slint::Weak<PreviewWindow>,
    settings_weak: slint::Weak<SettingsWindow>,
) -> Bindings {
    let Services {
        history_store,
        settings_state,
        capture,
        local_engine,
        target_history,
        rewind_service,
        wake_service,
        mut wake_rx,
    } = services;
    let active_capture = Arc::new(Mutex::new(None::<CaptureHandle>));
    let active_session = Arc::new(Mutex::new(None::<SessionTicket>));
    let target_window = Arc::new(Mutex::new(None::<TargetWindow>));

    if let Some(window) = window_weak.upgrade() {
        let weak = window_weak.clone();
        let state = settings_state.clone();
        let history = target_history.clone();
        let store = history_store.clone();
        window.on_refresh_processing(move |reset| {
            let Some(w) = weak.upgrade() else { return };
            w.set_plan_revision(w.get_plan_revision().wrapping_add(1));
            if reset {
                w.set_style_slot(0);
                w.set_override_polish(false);
                w.set_override_translation(false);
            }
            let mut settings = state.lock().unwrap().clone();
            crate::styles::apply(&mut settings, w.get_style_slot());
            let target = history.lock().unwrap().observe(TargetWindow::current());
            let process = ActiveAppContext::for_process(target.process_id()).process_name;
            let stages = resolve_scenario(&settings, &store, &process)
                .and_then(|scene| crate::coordinator::plan(&settings, scene.as_ref(), "RU"))
                .unwrap_or_default();
            if !w.get_override_polish() {
                w.set_is_ai_polish_active(stages.contains(&Stage::Polish));
            }
            if !w.get_override_translation() {
                w.set_is_translation_active(stages.contains(&Stage::Translate));
            }
        });
        window.invoke_refresh_processing(true);
    }

    // 7. Shared Recording State & Pipeline Execution
    let recording_start_time = Arc::new(Mutex::new(None::<Instant>));
    let active_mode = Arc::new(Mutex::new("RU".to_string()));
    let target_app_context = Arc::new(Mutex::new(ActiveAppContext {
        snapshot: None,
        process_name: "unknown.exe".into(),
        category: AppCategory::General,
    }));

    let start_recording = {
        let store = history_store.clone();
        let sessions = sessions.clone();
        let active_session = active_session.clone();
        let target_window = target_window.clone();
        let target_history = target_history.clone();
        let settings_state = settings_state.clone();
        let capture = capture.clone();
        let local_engine = local_engine.clone();
        let active_capture = active_capture.clone();
        let recording_start_time = Arc::clone(&recording_start_time);
        let active_mode = Arc::clone(&active_mode);
        let target_app_context = Arc::clone(&target_app_context);
        let window_weak = window_weak.clone();
        let preview_weak = preview_weak.clone();

        Arc::new(move |mode_label: &str, origin: Origin| {
            if sessions.is_busy() {
                return;
            }
            let Some(w) = window_weak.upgrade() else {
                return;
            };

            if !settings_state.lock().unwrap().microphone_enabled {
                show_error(
                    &window_weak,
                    &preview_weak,
                    "Микрофонная диктовка выключена в настройках.",
                );
                return;
            }
            let mut config = settings_state.lock().unwrap().clone();
            let target = (origin != Origin::Home).then(|| {
                target_history
                    .lock()
                    .unwrap()
                    .observe(TargetWindow::current())
            });
            let mut app_ctx = if let Some(target) = target {
                ActiveAppContext::for_process(target.process_id())
            } else {
                // Do not sample another application's text, OCR or selection.
                config.windows_commands_enabled = false;
                ActiveAppContext {
                    process_name: "Molvi Flow".into(),
                    category: AppCategory::General,
                    snapshot: None,
                }
            };
            let mode_label = match mode_label {
                "RU" => island_mode(&w),
                // The explicit translate shortcut still honours the polish toggle.
                "EN" if w.get_override_polish() && !w.get_is_ai_polish_active() => "TRANSLATE_ONLY",
                "EN" if w.get_override_polish() => "BOTH",
                other => other,
            };
            crate::styles::apply(&mut config, w.get_style_slot());
            let scenario = match prepare(&mut config, &store, &app_ctx.process_name, mode_label) {
                Ok(scenario) => scenario,
                Err(error) => {
                    show_error(&window_weak, &preview_weak, &error.to_string());
                    return;
                }
            };
            let Some(mut ticket) = sessions.begin_scenario(config, scenario) else {
                return;
            };
            ticket.style_slot = usize::try_from(w.get_style_slot()).ok();
            *target_window.lock().unwrap() = target;
            *active_session.lock().unwrap() = Some(ticket.clone());
            if let Some(target) = target {
                app_ctx.begin_snapshot(target, &ticket.settings);
            }
            tracing::info!(
                "Active target application: {} ({:?})",
                app_ctx.process_name,
                app_ctx.category
            );
            *target_app_context.lock().unwrap() = app_ctx;

            let (handle, ready) = match capture.begin_with_context(ticket.settings.capture_edges) {
                Ok(value) => value,
                Err(error) => {
                    ticket.transition(SessionState::Error);
                    session_message(
                        ticket,
                        window_weak.clone(),
                        preview_weak.clone(),
                        error.to_string(),
                        false,
                    );
                    return;
                }
            };
            *active_capture.lock().unwrap() = Some(handle);
            *active_mode.lock().unwrap() = mode_label.to_string();
            w.set_is_listening(false);
            w.set_preview_enabled(ticket.settings.live_preview);
            w.set_preview_folded(false);
            w.set_is_preparing(true);
            w.set_is_processing(false);
            w.set_is_done(false);
            w.set_duration_text("···".into());
            crate::island::set_visible(&w, ticket.settings.show_island);
            if let Some(pw) = preview_weak.upgrade() {
                pw.set_ui_scale(w.get_ui_scale());
                pw.set_ui_light(w.get_ui_light());
                pw.invoke_show_text("".into());
                pw.set_tone(crate::PreviewTone::Normal);
                pw.set_status("Включаю микрофон…".into());
                if ticket.settings.live_preview {
                    let _ = pw.show();
                    #[cfg(target_os = "windows")]
                    crate::position_preview_above_island(crate::PREVIEW_TITLE, crate::ISLAND_TITLE);
                } else {
                    let _ = pw.hide();
                }
            }
            if let Some(target) = target {
                target.restore_from_own_ui();
            }
            let mode = mode_label.to_string();
            let window = window_weak.clone();
            let preview = preview_weak.clone();
            let started = recording_start_time.clone();
            let preview_capture = capture.clone();
            let preview_engine = local_engine.clone();
            tokio::spawn(async move {
                if let Err(error) = ready.wait().await {
                    if ticket.transition(SessionState::Error) {
                        session_message(
                            ticket,
                            window,
                            preview,
                            format!("Не удалось открыть микрофон: {error}"),
                            false,
                        );
                    }
                    return;
                }
                let _ = slint::invoke_from_event_loop(move || {
                    // Stop/Cancel may already have arrived while the driver was opening.
                    if !ticket.transition(SessionState::Recording) {
                        return;
                    }
                    *started.lock().unwrap() = Some(Instant::now());
                    if origin == Origin::Wake {
                        sound::play_wake_cue();
                    } else {
                        sound::play_start_cue();
                    }
                    if let Some(w) = window.upgrade() {
                        w.set_is_preparing(false);
                        w.set_is_listening(true);
                        w.set_is_processing(false);
                    }
                    if let Some(pw) = preview.upgrade() {
                        pw.set_status(
                            match mode.as_str() {
                                "EN" | "BOTH" | "TRANSLATE_ONLY" => "Слушаю речь для перевода…",
                                "AI" => "Слушаю вопрос для AI…",
                                _ => "Слушаю диктовку…",
                            }
                            .into(),
                        );
                    }
                    live_preview::start(
                        ticket.clone(),
                        preview_capture,
                        preview_engine,
                        preview.clone(),
                    );
                });
            });
        })
    };

    let cancel_recording = {
        let sessions = sessions.clone();
        let active_capture = active_capture.clone();
        let recording_start_time = Arc::clone(&recording_start_time);
        let window_weak = window_weak.clone();
        let preview_weak = preview_weak.clone();

        Arc::new(move || {
            if !sessions.cancel() {
                return;
            }
            if let Some(handle) = active_capture.lock().unwrap().take() {
                handle.cancel();
            }
            let Some(w) = window_weak.upgrade() else {
                return;
            };
            *recording_start_time.lock().unwrap() = None;
            sound::play_stop_cue();

            w.set_is_listening(false);
            w.set_is_preparing(false);
            w.set_is_processing(false);
            w.set_is_done(false);
            w.set_preview_folded(false);
            w.set_preview_enabled(false);

            if let Some(pw) = preview_weak.upgrade() {
                let _ = pw.hide();
            }
            tracing::info!("Recording cancelled by user");
        })
    };

    // Dictation and Rewind share the same processing, privacy, output and history path.
    let process_audio = {
        let window_weak = window_weak.clone();
        let preview_weak = preview_weak.clone();
        let settings_ui = settings_weak.clone();
        let history_store = history_store.clone();
        let local_engine = local_engine.clone();
        Arc::new(
            move |ticket: SessionTicket,
                  samples: Vec<f32>,
                  mode: String,
                  app_ctx: ActiveAppContext,
                  target: Option<TargetWindow>| {
                let w_weak = window_weak.clone();
                let p_weak = preview_weak.clone();
                let settings_ui = settings_ui.clone();
                let store = history_store.clone();
                let local_engine = local_engine.clone();
                tokio::spawn(async move {
                    let service = application::ApplicationCoordinator {
                        history: store,
                        local: local_engine.clone(),
                    };
                    let Some(completion) = service
                        .complete_audio(&ticket, samples, &mode, &app_ctx, target)
                        .await
                    else {
                        return;
                    };
                    if let Some(provider) = local_engine
                        .as_ref()
                        .as_ref()
                        .and_then(|engine| engine.execution_provider())
                    {
                        let ticket_ui = ticket.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if ticket_ui.is_current() {
                                if let Some(ui) = settings_ui.upgrade() {
                                    ui.set_local_model_status(
                                        format!("Последний запуск: {provider}").into(),
                                    );
                                }
                            }
                        });
                    }
                    session_message(
                        ticket,
                        w_weak,
                        p_weak,
                        completion.message,
                        completion.success,
                    );
                });
            },
        )
    };

    let stop_recording = {
        let process_audio = process_audio.clone();
        let active_session = active_session.clone();
        let target_window = target_window.clone();
        let active_capture = active_capture.clone();
        let recording_start_time = Arc::clone(&recording_start_time);
        let active_mode = Arc::clone(&active_mode);
        let target_app_context = Arc::clone(&target_app_context);
        let window_weak = window_weak.clone();
        let preview_weak = preview_weak.clone();

        Arc::new(move || {
            let Some(ticket) = active_session.lock().unwrap().clone() else {
                return;
            };
            if !ticket.transition(SessionState::Stopping) {
                return;
            }
            let target = *target_window.lock().unwrap();
            let Some(w) = window_weak.upgrade() else {
                return;
            };
            w.set_is_listening(false);
            w.set_is_preparing(false);
            w.set_is_processing(true);

            if let Some(pw) = preview_weak.upgrade() {
                pw.set_tone(crate::PreviewTone::Working);
                pw.set_status("Распознаю…".into());
            }

            *recording_start_time.lock().unwrap() = None;
            let handle = active_capture.lock().unwrap().clone();
            let mode = active_mode.lock().unwrap().clone();
            let app_ctx = {
                let guard = target_app_context.lock().unwrap();
                guard.clone()
            };
            let w_weak = window_weak.clone();
            let p_weak = preview_weak.clone();
            let process_audio = process_audio.clone();
            tokio::spawn(async move {
                if ticket.settings.capture_edges {
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                }
                let result = match handle
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("Нет активной записи"))
                    .and_then(|h| h.stop())
                {
                    Ok(stopping) => stopping.wait().await,
                    Err(error) => Err(error),
                };
                if result.is_ok() {
                    sound::play_stop_cue();
                }
                drop(handle);
                let samples = match result {
                    Ok(samples) => samples,
                    Err(error) => {
                        if ticket.transition(SessionState::Error) {
                            session_message(ticket, w_weak, p_weak, error.to_string(), false);
                        }
                        return;
                    }
                };
                process_audio(ticket, samples, mode, app_ctx, target);
            });
        })
    };

    if let Some(ui) = settings_weak.upgrade() {
        let start = start_recording.clone();
        let stop = stop_recording.clone();
        let sessions = sessions.clone();
        let weak = ui.as_weak();
        let owner = target_window.clone();
        let activity = sessions.clone();
        let stop_on_leave = stop.clone();
        let page = ui.as_weak();
        ui.on_allow_leave(move || {
            let Some(ui) = page.upgrade() else {
                return false;
            };
            if ui.get_editing_result() {
                if !crate::retention::confirm("Отменить несохранённую правку текста и выйти?")
                {
                    return false;
                }
                ui.set_editing_result(false);
                ui.set_result_draft("".into());
            }
            if activity.is_capturing() && owner.lock().unwrap().is_none() {
                if !crate::retention::confirm(
                    "Завершить диктовку и выйти? Текст появится в Molvi Flow.",
                ) {
                    return false;
                }
                if activity.is_capturing() && owner.lock().unwrap().is_none() {
                    stop_on_leave();
                }
            }
            if ui.get_phone_running() && !ui.get_phone_stopping() {
                if !crate::retention::confirm("Остановить обмен с телефоном и выйти из раздела?")
                {
                    return false;
                }
                if ui.get_phone_running() && !ui.get_phone_stopping() {
                    ui.invoke_phone_transfer();
                }
            }
            true
        });
        ui.on_home_toggle(move || {
            let Some(ui) = weak.upgrade() else { return };
            if sessions.is_capturing() {
                stop();
            } else if !sessions.is_busy() {
                ui.set_settings_status("".into());
                start("RU", Origin::Home);
            }
        });
        let cancel = cancel_recording.clone();
        ui.on_home_cancel(move || cancel());
    }

    let run_rewind = {
        let target_history = target_history.clone();
        let settings_state = settings_state.clone();
        let store = history_store.clone();
        let sessions = sessions.clone();
        let active_session = active_session.clone();
        let window_weak = window_weak.clone();
        let preview_weak = preview_weak.clone();
        let rewind = rewind_service.clone();
        let process_audio = process_audio.clone();
        Arc::new(move || {
            if sessions.is_busy() {
                return;
            }
            if !settings_state.lock().unwrap().rewind_enabled {
                show_error(&window_weak, &preview_weak, "Откройте «Инструменты» → «Последние секунды» и включите запись системного звука. Звук запоминается только после включения.");
                return;
            }
            let mut config = settings_state.lock().unwrap().clone();
            let target = target_history
                .lock()
                .unwrap()
                .observe(TargetWindow::current());
            let mut app_ctx = ActiveAppContext::for_process(target.process_id());
            let Some(w) = window_weak.upgrade() else {
                return;
            };
            let mode_label = island_mode(&w);
            crate::styles::apply(&mut config, w.get_style_slot());
            let scenario = match prepare(&mut config, &store, &app_ctx.process_name, mode_label) {
                Ok(scenario) => scenario,
                Err(error) => {
                    show_error(&window_weak, &preview_weak, &error.to_string());
                    return;
                }
            };
            let Some(mut ticket) = sessions.begin_scenario(config, scenario) else {
                return;
            };
            ticket.style_slot = usize::try_from(w.get_style_slot()).ok();
            if !ticket.transition(SessionState::Snapshotting) {
                return;
            }
            app_ctx.begin_snapshot(target, &ticket.settings);
            *active_session.lock().unwrap() = Some(ticket.clone());
            let snapshot = rewind.snapshot(ticket.settings.rewind_seconds as usize);
            if let Some(ui) = window_weak.upgrade() {
                ui.set_is_listening(false);
                ui.set_is_preparing(false);
                ui.set_is_processing(true);
                ui.set_preview_enabled(false);
                ui.set_preview_folded(false);
            }
            if let Some(ui) = preview_weak.upgrade() {
                ui.invoke_show_text("".into());
                ui.set_tone(crate::PreviewTone::Working);
                ui.set_status("Распознаю системный звук…".into());
            }
            let w_weak = window_weak.clone();
            let p_weak = preview_weak.clone();
            let process_audio = process_audio.clone();
            tokio::spawn(async move {
                let result = match snapshot {
                    Ok(reply) => reply.wait().await,
                    Err(error) => Err(error),
                };
                match result {
                    Ok(samples) => {
                        process_audio(ticket, samples, "REWIND".into(), app_ctx, Some(target))
                    }
                    Err(error) => {
                        if ticket.transition(SessionState::Error) {
                            session_message(ticket, w_weak, p_weak, error.to_string(), false);
                        }
                    }
                }
            });
        })
    };

    let wake_status_timer = slint::Timer::default();
    {
        let service = wake_service.clone();
        let rewind = rewind_service.clone();
        let ui = settings_weak.clone();
        let state = settings_state.clone();
        let island = window_weak.clone();
        let target = target_history.clone();
        let observed = std::cell::RefCell::new(None);
        wake_status_timer.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_millis(500),
            move || {
                let signature = {
                    let settings = state.lock().unwrap();
                    settings.context_app.then(|| {
                        (
                            target
                                .lock()
                                .unwrap()
                                .observe(TargetWindow::current())
                                .process_id(),
                            settings.app_rules.clone(),
                            settings.context_excluded.clone(),
                        )
                    })
                };
                if *observed.borrow() != signature {
                    *observed.borrow_mut() = signature;
                    if let Some(window) = island.upgrade() {
                        window.invoke_refresh_processing(false);
                    }
                }
                if let Some(ui) = ui.upgrade() {
                    ui.set_rewind_status(rewind.status().into());
                }
                if state.lock().unwrap().wake_word_enabled {
                    if let Some(ui) = ui.upgrade() {
                        if ui.get_wake_word_models_ready() {
                            ui.set_wake_word_status(service.status().into());
                        }
                    }
                }
            },
        );
    }

    // 7.1 Wake Word runtime: start listener if configured, then react to cascade events.
    {
        let wake_service = Arc::clone(&wake_service);
        let start_recording = Arc::clone(&start_recording);
        let stop_recording = Arc::clone(&stop_recording);
        let cancel_recording = Arc::clone(&cancel_recording);
        let recording_start_time = Arc::clone(&recording_start_time);

        let wake_settings = settings_state.lock().unwrap().clone();
        if let Some(settings_window) = settings_weak
            .upgrade()
            .filter(|_| wake_settings.wake_word_enabled && wake_settings.microphone_enabled)
        {
            let (ready, _, status) = wake::probe_models();
            if ready {
                let config = wake::config_for_keyword(&wake_settings.wake_word_keyword);
                match wake_service.start(config, wake_settings.capture_edges) {
                    Ok(()) => settings_window.set_wake_word_status(wake_service.status().into()),
                    Err(err) => settings_window.set_wake_word_status(format!("⚠️ {}", err).into()),
                }
            } else {
                settings_window.set_wake_word_status(status.into());
            }
        }

        let active_session = active_session.clone();
        let wake_recording = Arc::new(Mutex::new(None::<WakeRecording>));
        tokio::spawn(async move {
            while let Some(message) = wake_rx.recv().await {
                let current = wake_recording.clone();
                let service = wake_service.clone();
                let active_session = active_session.clone();
                let started = recording_start_time.clone();
                let start = start_recording.clone();
                let stop = stop_recording.clone();
                let cancel = cancel_recording.clone();
                // The listener's FIFO order must also hold on the UI thread. A speech
                // event queued behind WordDetected belongs to the accepted recording.
                let _ = slint::invoke_from_event_loop(move || {
                    use molvi_core::wakeword::WakeWordEvent::*;
                    let epoch = message.cancelled;
                    if !service.is_current(&epoch) {
                        return;
                    }
                    let mut state = current.lock().unwrap();
                    if state.as_ref().is_some_and(|run| !run.is_recording()) {
                        *state = None;
                    }
                    let event = match message.event {
                        Err(error) => {
                            tracing::warn!("Wake Word stopped: {error}");
                            if state
                                .as_ref()
                                .is_some_and(|run| Arc::ptr_eq(&run.epoch, &epoch))
                            {
                                *state = None;
                                cancel();
                            }
                            return;
                        }
                        Ok(_) if epoch.load(Ordering::Acquire) => return,
                        Ok(event) => event,
                    };
                    match event {
                        WordDetected { keyword, score } => {
                            tracing::info!("Wake Word '{}' detected (score {:.3})", keyword, score);
                            let previous = active_session.lock().unwrap().as_ref().map(|t| t.id);
                            start("RU", Origin::Wake);
                            let Some(ticket) = active_session.lock().unwrap().clone() else {
                                return;
                            };
                            if Some(ticket.id) == previous {
                                return;
                            }
                            let run = WakeRecording {
                                ticket,
                                epoch,
                                activated_at: Instant::now(),
                                heard_speech: false,
                                ended: false,
                            };
                            if !run.is_recording() {
                                return;
                            }
                            let id = run.ticket.id;
                            *state = Some(run);
                            drop(state);
                            slint::Timer::single_shot(WAKE_START_TIMEOUT, move || {
                                let mut state = current.lock().unwrap();
                                let Some(run) = state
                                    .as_ref()
                                    .filter(|run| run.ticket.id == id && run.is_recording())
                                else {
                                    return;
                                };
                                if !run.heard_speech
                                    || run.ticket.state() == Some(SessionState::Preparing)
                                {
                                    *state = None;
                                    cancel();
                                } else if run.ended {
                                    *state = None;
                                    stop();
                                }
                            });
                        }
                        SpeechStarted | SpeechActivity | SpeechEnded => {
                            let Some(run) =
                                state.as_mut().filter(|run| Arc::ptr_eq(&run.epoch, &epoch))
                            else {
                                return;
                            };
                            if matches!(event, SpeechEnded) {
                                run.ended = true;
                                let old_enough = started
                                    .lock()
                                    .unwrap()
                                    .is_some_and(|at| at.elapsed().as_millis() >= 1200);
                                if run.heard_speech
                                    && (old_enough
                                        || run.activated_at.elapsed() >= WAKE_START_TIMEOUT)
                                {
                                    *state = None;
                                    stop();
                                }
                            } else {
                                run.heard_speech = true;
                                run.ended = false;
                            }
                        }
                    }
                });
            }
        });
    }

    Bindings {
        start: Arc::new(move |mode| start_recording(mode, Origin::Shortcut)),
        stop: stop_recording,
        cancel: cancel_recording,
        rewind: run_rewind,
        started: recording_start_time,
        status_timer: wake_status_timer,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_rules_cannot_override_local_only_or_island_opt_out() {
        let store = HistoryStore::open_in_memory().unwrap();
        let mut settings = Settings {
            context_app: true,
            active_scenario: "local".into(),
            app_rules: r#"[{"process":"editor.exe","scenario":"polish"}]"#.into(),
            ..Default::default()
        };
        let scenario = prepare(&mut settings, &store, "editor.exe", "RU")
            .unwrap()
            .unwrap();
        assert!(scenario.local_only && settings.use_local_engine);
        assert!(prepare(&mut settings, &store, "editor.exe", "POLISH").is_err());
        settings.active_scenario.clear();
        let scene = prepare(&mut settings, &store, "editor.exe", "NO_POLISH")
            .unwrap()
            .unwrap();
        assert_eq!(scene.id, "polish");
        assert_eq!(scene.stages, vec![Stage::Rules]);
        settings.active_scenario.clear();
        settings.context_excluded = "Editor.exe".into();
        assert!(resolve_scenario(&settings, &store, "editor.exe")
            .unwrap()
            .is_none());
    }
}
