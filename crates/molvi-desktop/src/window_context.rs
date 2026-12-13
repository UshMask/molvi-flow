//! UI Automation runs in a disposable helper process: a hung provider cannot hang the UI.
use molvi_core::{context::WindowContext, target::TargetWindow, Settings};

static LAST_STATUS: std::sync::LazyLock<std::sync::Mutex<String>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new("Контекст ещё не запрашивался".into()));
pub fn last_status() -> String {
    LAST_STATUS.lock().unwrap().clone()
}
pub async fn collect(target: TargetWindow, settings: &Settings, process: &str) -> WindowContext {
    let mask = u8::from(settings.context_title)
        | (u8::from(settings.context_text) << 1)
        | (u8::from(settings.context_selection) << 2)
        | (u8::from(settings.context_ocr) << 3);
    if mask == 0 || molvi_core::context::excluded(settings, process) {
        return WindowContext::default();
    }
    let result = tokio::task::spawn_blocking(move || capture(target, mask))
        .await
        .unwrap_or_else(|_| WindowContext {
            diagnostic: "Сбор контекста прерван".into(),
            ..Default::default()
        });
    *LAST_STATUS.lock().unwrap() = result.diagnostic.clone();
    result
}
fn capture(target: TargetWindow, mask: u8) -> WindowContext {
    let result = (|| -> anyhow::Result<WindowContext> {
        use std::{
            io::Read,
            process::{Command, Stdio},
            time::{Duration, Instant},
        };
        let mut command = Command::new(std::env::current_exe()?);
        command
            .args([
                "--context-helper",
                &target.native_handle().to_string(),
                &target.process_id().to_string(),
                &mask.to_string(),
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000);
        }
        let mut child = command.spawn()?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow::anyhow!("Нет канала контекста"))?;
        let reader = std::thread::spawn(move || {
            let mut bytes = Vec::new();
            stdout.take(65536).read_to_end(&mut bytes).map(|_| bytes)
        });
        let started = Instant::now();
        loop {
            if child.try_wait()?.is_some() {
                break;
            }
            if started.elapsed() > Duration::from_millis(if mask & 8 != 0 { 2000 } else { 800 }) {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                anyhow::bail!("Контекст: превышен таймаут; содержимое не получено");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let bytes = reader
            .join()
            .map_err(|_| anyhow::anyhow!("Ошибка канала контекста"))??;
        Ok(serde_json::from_slice(&bytes)?)
    })();
    result.unwrap_or_else(|e| WindowContext {
        diagnostic: e.to_string(),
        ..Default::default()
    })
}

pub fn helper(args: &[String]) -> anyhow::Result<()> {
    let result = (|| -> anyhow::Result<WindowContext> {
        anyhow::ensure!(args.len() == 5, "Неверные параметры контекста");
        let hwnd: usize = args[2].parse()?;
        let pid: u32 = args[3].parse()?;
        let mask: u8 = args[4].parse()?;
        read(hwnd, pid, mask)
    })()
    .unwrap_or_else(|e| WindowContext {
        diagnostic: format!("UI Automation недоступна: {e}"),
        ..Default::default()
    });
    println!("{}", serde_json::to_string(&result)?);
    Ok(())
}

#[cfg(not(windows))]
fn read(_: usize, _: u32, _: u8) -> anyhow::Result<WindowContext> {
    anyhow::bail!("Поддерживается только Windows")
}

#[cfg(windows)]
fn read(handle: usize, process: u32, mask: u8) -> anyhow::Result<WindowContext> {
    use windows::Win32::{System::Com::*, UI::Accessibility::*};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowTextW, GetWindowThreadProcessId, IsWindow,
    };
    unsafe {
        let hwnd = handle as windows_sys::Win32::Foundation::HWND;
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        anyhow::ensure!(
            IsWindow(hwnd) != 0 && pid == process && process != 0,
            "Окно назначения изменилось"
        );
        let mut result = WindowContext::default();
        if mask & 1 != 0 {
            let mut title = [0u16; 1024];
            let n = GetWindowTextW(hwnd, title.as_mut_ptr(), title.len() as i32);
            if n > 0 {
                result.title = String::from_utf16_lossy(&title[..n as usize]);
            }
        }
        if mask & 8 != 0 {
            match crate::ocr::capture(handle) {
                Ok(text) => {
                    result.ocr = text;
                    result.diagnostic = "Локальный OCR завершён".into();
                }
                Err(error) => result.diagnostic = format!("OCR недоступен: {error}"),
            }
        }
        if mask & 6 == 0 {
            return Ok(result);
        }
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let outcome = (|| -> anyhow::Result<()> {
            let automation: IUIAutomation =
                CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
            let root =
                automation.ElementFromHandle(windows::Win32::Foundation::HWND(handle as *mut _))?;
            let walker = automation.ControlViewWalker()?;
            let mut queue = vec![(root, 0)];
            let mut visited = 0;
            while let Some((element, depth)) = queue.pop() {
                visited += 1;
                if visited > 128 {
                    break;
                }
                // Unknown protection/visibility fails closed.
                if element
                    .CurrentIsPassword()
                    .map(|v| v.as_bool())
                    .unwrap_or(true)
                    || element
                        .CurrentIsOffscreen()
                        .map(|v| v.as_bool())
                        .unwrap_or(true)
                {
                    continue;
                }
                if mask & 2 != 0 && result.text.chars().count() < 4096 {
                    if let Ok(name) = element.CurrentName() {
                        append(&mut result.text, &name.to_string());
                    }
                }
                if let Ok(pattern) =
                    element.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
                {
                    if mask & 2 != 0 && result.text.chars().count() < 4096 {
                        if let Ok(range) = pattern.DocumentRange() {
                            if let Ok(text) = range.GetText(4096) {
                                append(&mut result.text, &text.to_string());
                            }
                        }
                    }
                    if mask & 4 != 0 && result.selection.chars().count() < 4096 {
                        if let Ok(ranges) = pattern.GetSelection() {
                            for i in 0..ranges.Length()?.min(8) {
                                if let Ok(range) = ranges.GetElement(i) {
                                    if let Ok(text) = range.GetText(4096) {
                                        append(&mut result.selection, &text.to_string());
                                    }
                                }
                            }
                        }
                    }
                }
                if depth < 4 {
                    if let Ok(mut child) = walker.GetFirstChildElement(&element) {
                        loop {
                            if queue.len() + visited >= 128 {
                                break;
                            }
                            queue.push((child.clone(), depth + 1));
                            match walker.GetNextSiblingElement(&child) {
                                Ok(next) => child = next,
                                Err(_) => break,
                            }
                        }
                    }
                }
            }
            let uia_status: String = if result.text.is_empty() && result.selection.is_empty() {
                "Окно не предоставило доступный текст; возможны ограничения прав или UI Automation"
                    .into()
            } else {
                format!("UI Automation: {visited} элементов, глубина ≤4, лимит 4096 символов на источник")
            };
            result.diagnostic.push_str(&format!("; {uia_status}"));
            Ok(())
        })();
        CoUninitialize();
        if let Err(error) = outcome {
            result.diagnostic = format!("UI Automation: {error}");
        }
        Ok(result)
    }
}
fn append(target: &mut String, text: &str) {
    let remaining = 4096usize.saturating_sub(target.chars().count());
    if remaining > 1 && !text.trim().is_empty() {
        target.push('\n');
        target.extend(text.chars().take(remaining - 1));
    }
}
