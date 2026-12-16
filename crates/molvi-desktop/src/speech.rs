//! Explicit local speech: Windows voice or a user-selected Piper executable. Never reads selection.
use crate::{SettingsWindow, SpeechWindow};
use anyhow::{ensure, Result};
use molvi_core::{HistoryStore, Settings};
use slint::ComponentHandle;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};

fn validate(text: &str, exe: &str, model: &str) -> Result<()> {
    ensure!(
        !text.trim().is_empty() && text.len() <= 64 * 1024 && !text.contains('\0'),
        "Текст должен содержать от 1 до 65536 байт без NUL"
    );
    ensure!(
        exe.trim().is_empty() == model.trim().is_empty(),
        "Укажите оба пути Piper или оставьте оба пустыми"
    );
    Ok(())
}
pub fn connect(
    ui: &SpeechWindow,
    settings_ui: &SettingsWindow,
    settings: Arc<Mutex<Settings>>,
    store: Arc<HistoryStore>,
) {
    let cancel = Arc::new(AtomicBool::new(false));
    ui.on_stop({
        let cancel = cancel.clone();
        move || {
            cancel.store(true, Ordering::Release);
        }
    });
    ui.window().on_close_requested({
        let cancel = cancel.clone();
        move || {
            cancel.store(true, Ordering::Release);
            slint::CloseRequestResponse::HideWindow
        }
    });
    settings_ui.on_open_speech({
        let weak = ui.as_weak();
        let settings = settings.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                let s = settings.lock().unwrap();
                if !ui.get_busy() {
                    ui.set_piper(!s.tts_piper_exe.is_empty() || !s.tts_piper_model.is_empty());
                    ui.set_executable(s.tts_piper_exe.clone().into());
                    ui.set_model(s.tts_piper_model.clone().into());
                    ui.set_status("".into());
                }
                let _ = ui.show();
            }
        }
    });
    ui.on_save_options({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                if ui.get_piper() && ui.get_voice_exe().trim().is_empty() {
                    ui.set_status("Укажите путь к piper.exe".into());
                    return;
                }
                let exe = ui.get_voice_exe().trim().to_owned();
                let model = ui.get_voice_model().trim().to_owned();
                if let Err(e) = validate("voice", &exe, &model) {
                    ui.set_status(e.to_string().into());
                    return;
                }
                let mut s = settings.lock().unwrap().clone();
                s.tts_piper_exe = exe;
                s.tts_piper_model = model;
                match s.save(&store) {
                    Ok(()) => {
                        *settings.lock().unwrap() = s;
                        ui.set_status("Голос сохранён".into());
                    }
                    Err(e) => ui.set_status(e.to_string().into()),
                }
            }
        }
    });
    ui.on_speak({
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            if ui.get_busy() {
                return;
            }
            let text = ui.get_speech_input().to_string();
            let exe = ui.get_voice_exe().trim().to_owned();
            let model = ui.get_voice_model().trim().to_owned();
            if let Err(e) = validate(&text, &exe, &model) {
                ui.set_status(e.to_string().into());
                return;
            }
            cancel.store(false, Ordering::Release);
            ui.set_busy(true);
            ui.set_status("Озвучивание локальным голосом…".into());
            let cancel = cancel.clone();
            let weak = weak.clone();
            std::thread::spawn(move || {
                let result = speak(&text, &exe, &model, &cancel);
                let message = match result {
                    Err(e) => e.to_string(),
                    Ok(()) if cancel.load(Ordering::Acquire) => "Остановлено".into(),
                    Ok(()) => "Озвучивание завершено".into(),
                };
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.set_busy(false);
                        ui.set_status(message.into());
                    }
                });
            });
        }
    });
}
#[cfg(windows)]
fn speak(text: &str, exe: &str, model: &str, cancel: &AtomicBool) -> Result<()> {
    use windows::{
        core::{Interface, PCWSTR},
        Win32::{Media::Speech::*, System::Com::*},
    };
    use windows_sys::Win32::System::Threading::WaitForSingleObject;
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
    }
    struct Com;
    impl Drop for Com {
        fn drop(&mut self) {
            unsafe {
                CoUninitialize();
            }
        }
    }
    let _com = Com;
    let voice: ISpVoice = unsafe { CoCreateInstance(&SpVoice, None, CLSCTX_INPROC_SERVER)? };
    let mut stream = None::<ISpStream>;
    let mut file = None;
    if exe.is_empty() {
        let text = wide(text);
        unsafe {
            voice.Speak(
                PCWSTR(text.as_ptr()),
                (SPF_ASYNC.0 | SPF_IS_NOT_XML.0) as u32,
                None,
            )?;
        }
    } else {
        let wav = piper(text, exe, model, cancel)?;
        if cancel.load(Ordering::Acquire) {
            return Ok(());
        }
        let source: ISpStream = unsafe { CoCreateInstance(&SpStream, None, CLSCTX_INPROC_SERVER)? };
        let path = wide(&wav.0.to_string_lossy());
        unsafe {
            source.BindToFile(PCWSTR(path.as_ptr()), SPFM_OPEN_READONLY, None, None, 0)?;
            voice.SpeakStream(&source.cast::<IStream>()?, SPF_ASYNC.0 as u32, None)?;
        }
        stream = Some(source);
        file = Some(wav);
    }
    let event = unsafe { voice.SpeakCompleteEvent() };
    let started = std::time::Instant::now();
    loop {
        if cancel.load(Ordering::Acquire) {
            unsafe {
                voice.Speak(
                    PCWSTR::null(),
                    (SPF_ASYNC.0 | SPF_PURGEBEFORESPEAK.0) as u32,
                    None,
                )?;
            }
            break;
        }
        let result = unsafe { WaitForSingleObject(event.0, 100) };
        if result == 0 {
            break;
        }
        ensure!(result == 258, "Ошибка ожидания озвучивания");
        ensure!(
            started.elapsed() < std::time::Duration::from_secs(600),
            "Озвучивание превысило 10 минут"
        );
    }
    drop(voice);
    if let Some(stream) = stream {
        unsafe {
            stream.Close()?;
        }
    }
    drop(file);
    Ok(())
}
#[cfg(not(windows))]
fn speak(_: &str, _: &str, _: &str, _: &AtomicBool) -> Result<()> {
    anyhow::bail!("Озвучивание поддерживается в Windows")
}
struct TempWave(std::path::PathBuf);
impl Drop for TempWave {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
fn piper(text: &str, exe: &str, model: &str, cancel: &AtomicBool) -> Result<TempWave> {
    use std::{
        io::Write,
        process::{Command, Stdio},
        time::{Duration, Instant, SystemTime, UNIX_EPOCH},
    };
    ensure!(
        std::path::Path::new(exe).is_absolute() && std::path::Path::new(exe).is_file(),
        "Укажите абсолютный путь к piper.exe"
    );
    ensure!(
        std::path::Path::new(model).is_file()
            && std::path::Path::new(&format!("{model}.json")).is_file(),
        "Не найдены модель Piper и её .json"
    );
    let file = TempWave(std::env::temp_dir().join(format!(
        "molvi-speech-{}-{}.wav",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    )));
    let mut command = Command::new(exe);
    command
        .args(["--model", model, "--output_file"])
        .arg(&file.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let mut child = ChildGuard(command.spawn()?);
    #[cfg(windows)]
    let _job = PiperJob::attach(&child.0)?;
    let mut input = child.stdin.take().unwrap();
    let text = text.replace(['\n', '\r'], " ");
    // A separate writer prevents a stalled subprocess from blocking cancellation on stdin.
    let writer = std::thread::spawn(move || writeln!(input, "{text}"));
    let start = Instant::now();
    loop {
        if cancel.load(Ordering::Acquire) || start.elapsed() > Duration::from_secs(120) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = writer.join();
            ensure!(
                cancel.load(Ordering::Acquire),
                "Piper не ответил за 120 секунд"
            );
            return Ok(file);
        }
        if let Some(status) = child.try_wait()? {
            let written = writer
                .join()
                .map_err(|_| anyhow::anyhow!("Ошибка ввода Piper"))?;
            ensure!(status.success(), "Piper завершился с ошибкой: {status}");
            written?;
            ensure!(file.0.is_file(), "Piper не создал WAV");
            return Ok(file);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}
// Cover early errors as well as cancellation; never leave a failed synthesis child running.
struct ChildGuard(std::process::Child);
impl std::ops::Deref for ChildGuard {
    type Target = std::process::Child;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
impl std::ops::DerefMut for ChildGuard {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}
impl Drop for ChildGuard {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}
#[cfg(windows)]
struct PiperJob(windows_sys::Win32::Foundation::HANDLE);
#[cfg(windows)]
impl PiperJob {
    fn attach(child: &std::process::Child) -> Result<Self> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::JobObjects::*;
        unsafe {
            let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            ensure!(
                !handle.is_null(),
                "Не удалось создать изоляцию процесса Piper"
            );
            let job = Self(handle);
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            ensure!(
                SetInformationJobObject(
                    handle,
                    JobObjectExtendedLimitInformation,
                    (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                    std::mem::size_of_val(&info) as u32
                ) != 0,
                "Не удалось настроить завершение Piper"
            );
            ensure!(
                AssignProcessToJobObject(handle, child.as_raw_handle()) != 0,
                "Не удалось привязать Piper к приложению"
            );
            Ok(job)
        }
    }
}
#[cfg(windows)]
impl Drop for PiperJob {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn speech_input_is_bounded_and_piper_requires_both_paths() {
        assert!(validate("Привет <tag>", "", "").is_ok());
        assert!(validate("x", "piper.exe", "").is_err());
        assert!(validate("\0", "", "").is_err());
        assert!(validate(&"a".repeat(65537), "", "").is_err());
    }
}
