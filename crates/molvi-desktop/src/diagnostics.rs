use crate::DiagnosticsWindow;
use molvi_core::capture::{CaptureHandle, CaptureService};
use molvi_core::{target::TargetWindow, AudioLevelState, OutputMode};
use slint::ComponentHandle;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Mutex,
};

/// Isolated native checks. Never reads settings, history, credentials or cloud providers.
pub fn run() -> anyhow::Result<()> {
    let external = std::env::args().any(|a| a == "--external-output-demo");
    let history = Arc::new(Mutex::new(molvi_core::target::TargetHistory::default()));
    history.lock().unwrap().observe(TargetWindow::current());
    let target_timer = slint::Timer::default();
    if external {
        let history = history.clone();
        target_timer.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_millis(40),
            move || {
                history.lock().unwrap().observe(TargetWindow::current());
            },
        );
    }
    let ui = DiagnosticsWindow::new()?;
    if external {
        ui.set_status("Выберите поле в Блокноте, затем нажмите «Вставить Unicode». Результат должен появиться в Блокноте.".into());
    }
    ui.on_check_output({
        let weak = ui.as_weak();
        move |clipboard| {
            let target = if external {
                history.lock().unwrap().observe(TargetWindow::current())
            } else {
                TargetWindow::current()
            };
            if let Some(ui) = weak.upgrade() {
                ui.set_busy(true);
            }
            let weak = weak.clone();
            tokio::spawn(async move {
                let result = molvi_core::output::deliver(
                    if clipboard {
                        "Проверка Molviflow: Unicode ✓ 🦀"
                    } else {
                        "Проверка Molviflow: Unicode ✓"
                    },
                    OutputMode::Paste,
                    clipboard,
                    target,
                )
                .await;
                let message = match result {
                    Ok(value) => format!("Вставка: {value:?}"),
                    Err(error) => format!("Ошибка: {error}"),
                };
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.set_status(message.into());
                        ui.set_busy(false);
                    }
                });
            });
        }
    });
    let level = AudioLevelState::new();
    let capture = CaptureService::new(level.clone())?;
    ui.on_sample_level(move || crate::microphone_test::display_level(level.get()));
    let active = Arc::new(Mutex::new(None::<CaptureHandle>));
    let generation = Arc::new(AtomicU64::new(0));
    ui.on_check_audio({
        let weak = ui.as_weak();
        let active = active.clone();
        let generation = generation.clone();
        move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let (handle, ready) = match capture.begin() {
                Ok(value) => value,
                Err(error) => {
                    ui.set_status(error.to_string().into());
                    return;
                }
            };
            *active.lock().unwrap() = Some(handle.clone());
            let current = generation.fetch_add(1, Ordering::AcqRel) + 1;
            ui.set_busy(true);
            ui.set_testing_audio(true);
            ui.set_status("Проверяю микрофон…".into());
            let weak = weak.clone();
            let generation = generation.clone();
            tokio::spawn(async move {
                let result: anyhow::Result<usize> = async {
                    ready.wait().await?;
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                    let samples = handle.stop()?.wait().await?;
                    anyhow::ensure!(!samples.is_empty(), "Микрофон не вернул аудио");
                    Ok(samples.len())
                }
                .await;
                let message = match result {
                    Ok(count) => format!(
                        "Микрофон: {count} отсчётов, {:.2} с при 16 кГц",
                        count as f64 / 16000.0
                    ),
                    Err(error) => format!("Микрофон: {error}"),
                };
                let _ = slint::invoke_from_event_loop(move || {
                    if generation.load(Ordering::Acquire) != current {
                        return;
                    }
                    if let Some(ui) = weak.upgrade() {
                        ui.set_testing_audio(false);
                        ui.set_status(message.into());
                        ui.set_busy(false);
                    }
                });
            });
        }
    });
    ui.on_cancel_audio({
        let weak = ui.as_weak();
        let active = active.clone();
        move || {
            generation.fetch_add(1, Ordering::AcqRel);
            if let Some(handle) = active.lock().unwrap().take() {
                handle.cancel();
            }
            if let Some(ui) = weak.upgrade() {
                ui.set_testing_audio(false);
                ui.set_busy(false);
                ui.set_status("Запись отменена".into());
            }
        }
    });
    ui.run()?;
    if let Some(handle) = active.lock().unwrap().take() {
        handle.cancel();
    }
    Ok(())
}
