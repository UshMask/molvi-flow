//! Explicit model maintenance, cancellation, stale-result fencing and serialized disk writes.
use crate::SettingsWindow;
use molvi_core::{LocalAsrModel, LocalEngine};
use slint::ComponentHandle;
use std::path::PathBuf;

enum Operation {
    Download,
    Import(PathBuf),
    Remove,
}

#[cfg(windows)]
fn choose_file(filter: &str, title: &str) -> anyhow::Result<Option<PathBuf>> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::UI::{Controls::Dialogs::*, Input::KeyboardAndMouse::GetActiveWindow};
    let mut buffer = vec![0u16; 32768];
    let filter: Vec<_> = filter.encode_utf16().collect();
    let title: Vec<_> = title.encode_utf16().collect();
    // The modal dialog borrows these buffers until GetOpenFileNameW returns.
    let mut dialog = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: unsafe { GetActiveWindow() },
        lpstrTitle: title.as_ptr(),
        lpstrFilter: filter.as_ptr(),
        lpstrFile: buffer.as_mut_ptr(),
        nMaxFile: buffer.len() as u32,
        Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR | OFN_EXPLORER,
        ..unsafe { std::mem::zeroed() }
    };
    if unsafe { GetOpenFileNameW(&mut dialog) } == 0 {
        anyhow::ensure!(
            unsafe { CommDlgExtendedError() } == 0,
            "Не удалось открыть окно выбора файла"
        );
        return Ok(None);
    }
    let end = buffer.iter().position(|v| *v == 0).unwrap_or(buffer.len());
    Ok(Some(std::ffi::OsString::from_wide(&buffer[..end]).into()))
}
#[cfg(not(windows))]
fn choose_file(_: &str, _: &str) -> anyhow::Result<Option<PathBuf>> {
    anyhow::bail!("Выбор файла доступен в Windows")
}

fn choose_model_file() -> anyhow::Result<Option<PathBuf>> {
    choose_file(
        "Файлы модели (*.onnx)\0*.onnx\0\0",
        "Выберите файл ONNX в папке с полным комплектом модели\0",
    )
}

pub fn choose_gguf() -> anyhow::Result<Option<PathBuf>> {
    choose_file(
        "Модель GGUF (*.gguf)\0*.gguf\0\0",
        "Выберите локальную модель GGUF\0",
    )
}

use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Mutex,
};
pub fn connect(ui: &SettingsWindow, engine: Arc<Option<LocalEngine>>) {
    ui.on_refresh_local_model({
        let weak = ui.as_weak();
        let engine = engine.clone();
        move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            if ui.get_local_model_downloading() {
                return;
            }
            let model = LocalAsrModel::from_index(ui.get_local_asr_model().into());
            ui.set_model_size_mb(model_size_mb(model));
            let ready = engine
                .as_ref()
                .as_ref()
                .is_some_and(|engine| engine.for_model(model).is_installed());
            ui.set_model_retry(false);
            ui.set_local_model_ready(ready);
            ui.set_local_model_progress(0.0);
            ui.set_local_model_status(
                if ready {
                    "Модель установлена"
                } else {
                    "Модель не установлена"
                }
                .into(),
            );
        }
    });
    ui.invoke_refresh_local_model();
    let generation = Arc::new(AtomicU64::new(0));
    let job = Arc::new(Mutex::new(None::<tokio::task::AbortHandle>));
    let operation = Arc::new(tokio::sync::Mutex::new(()));
    ui.on_cancel_local_model({
        let weak = ui.as_weak();
        let generation = generation.clone();
        let job = job.clone();
        move || {
            if weak
                .upgrade()
                .is_some_and(|ui| ui.get_local_model_removing())
            {
                return;
            }
            generation.fetch_add(1, Ordering::AcqRel);
            if let Some(job) = job.lock().unwrap().take() {
                job.abort();
            }
            if let Some(ui) = weak.upgrade() {
                ui.set_local_model_downloading(false);
                ui.set_model_retry(true);
                ui.set_local_model_status(
                    "Операция отменена. Можно повторить или выбрать файлы на компьютере.".into(),
                );
            }
        }
    });
    let start: Arc<dyn Fn(Operation)> = Arc::new({
        let weak = ui.as_weak();
        move |action| {
            let remove = matches!(action, Operation::Remove);
            let Some(ui) = weak.upgrade() else {
                return;
            };
            if ui.get_local_model_downloading() {
                return;
            }
            let Some(engine) = engine.as_ref().clone() else {
                ui.set_local_model_status("Локальный движок недоступен".into());
                return;
            };
            let model_index = ui.get_local_asr_model();
            let engine = engine.for_model(LocalAsrModel::from_index(model_index.into()));
            let epoch = generation.fetch_add(1, Ordering::AcqRel) + 1;
            ui.set_model_retry(false);
            ui.set_local_model_removing(remove);
            ui.set_local_model_downloading(true);
            ui.set_local_model_progress(0.0);
            ui.set_local_model_status(
                if matches!(action, Operation::Import(_)) {
                    "Проверяю файлы на компьютере…"
                } else if remove {
                    "Удаление модели…"
                } else {
                    "Проверка / загрузка модели…"
                }
                .into(),
            );
            let weak = weak.clone();
            let generation = generation.clone();
            let operation = operation.clone();
            let task = tokio::spawn(async move {
                let _guard = operation.lock().await;
                let importing = matches!(action, Operation::Import(_));
                let progress_ui = weak.clone();
                let progress_generation = generation.clone();
                let mut last = -1i32;
                let mut progress = move |value: f32, message: &str| {
                    let percent = (value * 100.0) as i32;
                    if percent == last {
                        return;
                    }
                    last = percent;
                    let weak = progress_ui.clone();
                    let generation = progress_generation.clone();
                    let message = message.to_owned();
                    let _ = slint::invoke_from_event_loop(move || {
                        if generation.load(Ordering::Acquire) == epoch {
                            if let Some(ui) = weak.upgrade() {
                                ui.set_local_model_progress(value);
                                ui.set_local_model_status(message.into());
                            }
                        }
                    });
                };
                let outcome = if let Operation::Import(source) = action {
                    engine
                        .import_model(&source, |value| {
                            if generation.load(Ordering::Acquire) != epoch {
                                return false;
                            }
                            progress(value, "Импорт и проверка SHA-256…");
                            true
                        })
                        .map(|_| "Модель установлена с компьютера и проверена".to_owned())
                } else if remove {
                    engine
                        .remove_installation()
                        .map(|_| "Модель удалена".to_string())
                } else {
                    // Hashing is bounded and occurs on a worker, never on the UI thread.
                    let verified = engine.verify_installation();
                    match verified {
                        Ok(report) if report.ok => Ok("Модель проверена (SHA-256)".to_string()),
                        Err(error) => Err(error),
                        Ok(_) => engine
                            .ensure_installed(progress)
                            .await
                            .map(|_| "Модель установлена и проверена".to_string()),
                    }
                };
                let ready = engine.is_installed() && (outcome.is_ok() || importing || remove);
                let retry = outcome.is_err() && !remove;
                let _ = slint::invoke_from_event_loop(move || {
                    if generation.load(Ordering::Acquire) != epoch {
                        return;
                    }
                    if let Some(ui) = weak.upgrade() {
                        ui.set_local_model_removing(false);
                        ui.set_local_model_downloading(false);
                        if ui.get_local_asr_model() != model_index {
                            ui.invoke_refresh_local_model();
                            return;
                        }
                        ui.set_local_model_ready(ready);
                        ui.set_model_retry(retry);
                        ui.set_local_model_progress(if outcome.is_ok() && !remove {
                            1.0
                        } else {
                            0.0
                        });
                        ui.set_local_model_status(
                            match outcome {
                                Ok(message) => message,
                                Err(error) if importing => format!("Не удалось установить модель. {error}"),
                                Err(error) if remove => error.to_string(),
                                Err(error) => {
                                    tracing::warn!("Model installation failed: {error:#}");
                                    "Загрузка не удалась. Проверьте подключение и свободное место или выберите файлы на компьютере.".into()
                                },
                            }
                            .into(),
                        );
                    }
                });
            });
            *job.lock().unwrap() = Some(task.abort_handle());
        }
    });
    ui.on_download_local_model({
        let start = start.clone();
        move || start(Operation::Download)
    });
    ui.on_import_local_model({
        let weak = ui.as_weak();
        let start = start.clone();
        move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            if ui.get_local_model_downloading() {
                return;
            }
            let model = LocalAsrModel::from_index(ui.get_local_asr_model().into());
            match choose_model_file() {
                Ok(Some(file)) => {
                    let Some(folder) = file.parent() else {
                        return;
                    };
                    if !model
                        .manifest()
                        .files
                        .iter()
                        .any(|f| file.ends_with(&f.name))
                    {
                        ui.set_local_model_status(
                            format!("Выберите файл ONNX из комплекта {}.", model.label()).into(),
                        );
                        return;
                    }
                    start(Operation::Import(folder.to_owned()));
                }
                Ok(None) => {}
                Err(error) => ui.set_local_model_status(error.to_string().into()),
            }
        }
    });
    ui.on_remove_local_model(move || start(Operation::Remove));
}

pub fn model_size_mb(model: LocalAsrModel) -> i32 {
    model.manifest().total_size().div_ceil(1_000_000) as i32
}
