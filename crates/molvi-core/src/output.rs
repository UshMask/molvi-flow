//! Foreground-checked output. Only our own UI activation may be undone; external switches fail closed.
use crate::{target::TargetWindow, ClipboardInjector, OutputMode};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutputResult {
    /// Windows accepted input events; the target app does not provide a generic consumed ACK.
    InputSent,
    Copied,
    CopiedFallback(String),
    PartiallyInserted {
        utf16_units: usize,
        reason: String,
    },
}

/// Keeping the clipboard uses Ctrl+V. Preserving it uses Unicode SendInput so arbitrary
/// clipboard formats remain untouched; Windows provides no generic paste-consumed ACK.
pub async fn deliver(
    text: &str,
    mode: OutputMode,
    keep_clipboard: bool,
    target: TargetWindow,
) -> anyhow::Result<OutputResult> {
    anyhow::ensure!(!text.trim().is_empty(), "Нет текста для вставки");
    if mode == OutputMode::ClipboardOnly {
        copy_for_output(text).await?;
        return Ok(OutputResult::Copied);
    }
    let can_paste = target.native_handle() != 0
        && crate::clipboard::prepare_injection().await
        && target.restore_from_own_ui();
    if keep_clipboard {
        copy_for_output(text).await?;
        // There is no await between the final target check and the OS call.
        if !can_paste || !target.is_foreground() || !crate::clipboard::modifiers_released_now() {
            return Ok(OutputResult::CopiedFallback(
                "Поле изменилось или клавиши удерживаются. Результат скопирован.".into(),
            ));
        }
        Ok(clipboard_paste_result(crate::clipboard::paste_now()?))
    } else {
        anyhow::ensure!(
            can_paste,
            "Поле изменилось или клавиши удерживаются. Буфер не изменён."
        );
        // Some native clients (including Winit) split VK_PACKET surrogate pairs into
        // separate text events and silently discard them. Do not partially insert a
        // result and report success merely because SendInput accepted the events.
        if requires_clipboard(text) {
            if let Some(result) = paste_native_edit(text, target)? {
                return Ok(result);
            }
            anyhow::bail!(
                "В это поле нельзя надёжно вставить эмодзи или редкие символы. Скопируйте текст вручную."
            );
        }
        unicode_insert(text, target)
    }
}

// Clipboard managers and other apps may briefly own the Win32 clipboard.
// Retry only publication, before dispatching any input to the editor.
async fn copy_for_output(text: &str) -> anyhow::Result<()> {
    let mut result = ClipboardInjector::copy_text(text);
    for delay_ms in [40, 100, 160] {
        if !matches!(
            result
                .as_ref()
                .err()
                .and_then(|e| e.downcast_ref::<arboard::Error>()),
            Some(arboard::Error::ClipboardOccupied)
        ) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
        result = ClipboardInjector::copy_text(text);
    }
    result
}

fn clipboard_paste_result(sent: u32) -> OutputResult {
    match sent {
        4 => OutputResult::InputSent,
        0 | 1 => OutputResult::CopiedFallback(format!(
            "Windows отклонила Ctrl+V ({sent}/4 событий). Текст скопирован. Вставьте его вручную."
        )),
        // V-down may have pasted the entire text. Prevent a blind repeat
        // even though we cannot count any confirmed UTF-16 units.
        _ => OutputResult::PartiallyInserted {
            utf16_units: 0,
            reason: format!(
                "Windows приняла часть Ctrl+V ({sent}/4 событий). Проверьте поле. Полный текст в буфере."
            ),
        },
    }
}

fn requires_clipboard(text: &str) -> bool {
    text.chars().any(|ch| ch.len_utf16() > 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejected_shortcut_keeps_manual_recovery_and_never_replays_a_possible_paste() {
        for sent in 0..=1 {
            assert!(matches!(
                clipboard_paste_result(sent),
                OutputResult::CopiedFallback(_)
            ));
        }
        for sent in 2..=3 {
            assert!(matches!(
                clipboard_paste_result(sent),
                OutputResult::PartiallyInserted { .. }
            ));
        }
        assert_eq!(clipboard_paste_result(4), OutputResult::InputSent);
    }

    #[tokio::test]
    async fn losing_the_target_does_not_force_copy_in_preserve_mode() {
        let err = deliver(
            "Проверка",
            OutputMode::Paste,
            false,
            TargetWindow::default(),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("Буфер не изменён"));
    }

    #[tokio::test]
    async fn blank_output_never_opens_the_clipboard_or_sends_input() {
        for mode in [OutputMode::ClipboardOnly, OutputMode::Paste] {
            let err = deliver(" \n\t", mode, true, TargetWindow::default())
                .await
                .unwrap_err();
            assert_eq!(err.to_string(), "Нет текста для вставки");
        }
    }

    #[test]
    fn surrogate_text_requires_a_whole_text_transfer() {
        assert!(!requires_clipboard("Русский 中文 ✓\n"));
        assert!(requires_clipboard("Before 🦀 after"));
        assert!(requires_clipboard("𠀀"));
    }
}

#[cfg(target_os = "windows")]
fn unicode_insert(text: &str, target: TargetWindow) -> anyhow::Result<OutputResult> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
    let mut written = 0;
    // One Unicode scalar per batch; surrogate pairs cannot be split between target checks.
    for ch in text.chars() {
        if !target.is_foreground() || !crate::clipboard::modifiers_released_now() {
            anyhow::ensure!(written != 0, "Ввод отменён до вставки. Буфер не изменён.");
            return Ok(OutputResult::PartiallyInserted {
                utf16_units: written,
                reason: "Вставка прервана. Проверьте поле и скопируйте недостающий фрагмент."
                    .into(),
            });
        }
        let mut utf16 = [0u16; 2];
        let units = ch.encode_utf16(&mut utf16);
        let mut events: [INPUT; 4] = unsafe { std::mem::zeroed() };
        for (i, unit) in units.iter().enumerate() {
            for up in 0..2 {
                events[i * 2 + up] = INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: 0,
                            wScan: *unit,
                            dwFlags: KEYEVENTF_UNICODE | if up == 1 { KEYEVENTF_KEYUP } else { 0 },
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                };
            }
        }
        let count = units.len() * 2;
        let sent = unsafe {
            SendInput(
                count as u32,
                events.as_ptr(),
                std::mem::size_of::<INPUT>() as i32,
            )
        } as usize;
        if sent != count {
            // Release any Unicode key whose down event was accepted without its up event.
            if sent % 2 == 1 {
                unsafe {
                    SendInput(1, &events[sent], std::mem::size_of::<INPUT>() as i32);
                }
            }
            return Ok(OutputResult::PartiallyInserted {
                utf16_units: written + sent / 2,
                reason:
                    "Windows отклонила часть ввода (возможно, окно запущено от администратора)."
                        .into(),
            });
        }
        written += units.len();
    }
    Ok(OutputResult::InputSent)
}

#[cfg(not(target_os = "windows"))]
fn unicode_insert(_: &str, _: TargetWindow) -> anyhow::Result<OutputResult> {
    anyhow::bail!("Unicode insertion requires Windows")
}

/// WM_PASTE is synchronous for native Edit/RichEdit controls. Do not guess a delay
/// or send this message to arbitrary custom applications which may ignore it.
#[cfg(windows)]
fn paste_native_edit(text: &str, target: TargetWindow) -> anyhow::Result<Option<OutputResult>> {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    unsafe {
        let mut pid = 0;
        let tid = GetWindowThreadProcessId(target.native_handle() as _, &mut pid);
        if pid != target.process_id() || !target.is_foreground() {
            return Ok(None);
        }
        let mut info: GUITHREADINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<GUITHREADINFO>() as u32;
        if GetGUIThreadInfo(tid, &mut info) == 0 || info.hwndFocus.is_null() {
            return Ok(None);
        }
        let mut focused_pid = 0;
        GetWindowThreadProcessId(info.hwndFocus, &mut focused_pid);
        if focused_pid != pid {
            return Ok(None);
        }
        let mut name = [0u16; 128];
        let n = GetClassNameW(info.hwndFocus, name.as_mut_ptr(), 128);
        let name = String::from_utf16_lossy(&name[..n.max(0) as usize]).to_ascii_lowercase();
        if !supports_synchronous_paste(&name) {
            return Ok(None);
        }
        let focused = info.hwndFocus;
        let focus_unchanged = || {
            let mut current: GUITHREADINFO = std::mem::zeroed();
            current.cbSize = std::mem::size_of::<GUITHREADINFO>() as u32;
            GetGUIThreadInfo(tid, &mut current) != 0
                && current.hwndFocus == focused
                && target.is_foreground()
        };
        let backup = crate::clipboard_snapshot::Snapshot::capture()?;
        anyhow::ensure!(focus_unchanged(), "Поле ввода изменилось до вставки");
        let sequence = backup.publish_text(text)?;
        if !focus_unchanged() {
            backup.restore(sequence)?;
            anyhow::bail!("Поле ввода изменилось до вставки");
        }
        anyhow::ensure!(
            windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber() == sequence,
            "Буфер обмена изменился до вставки"
        );
        let mut result = 0usize;
        let delivered = SendMessageTimeoutW(
            focused,
            0x0302,
            0,
            0,
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            1000,
            &mut result,
        );
        if delivered == 0 {
            // The recipient may still process WM_PASTE. Restoring now
            // could insert the user's previous clipboard into that field.
            return Ok(Some(OutputResult::PartiallyInserted {
                utf16_units: 0,
                reason:
                    "Приложение не подтвердило вставку. Проверьте поле. Текст оставлен в буфере."
                        .into(),
            }));
        }
        if backup.restore(sequence).is_err() {
            // WM_PASTE has already run: the recovery UI must not replay it.
            return Ok(Some(OutputResult::PartiallyInserted {
                utf16_units: 0,
                reason:
                    "Команда вставки отправлена, но восстановить буфер не удалось. Проверьте поле."
                        .into(),
            }));
        }
        Ok(Some(OutputResult::InputSent))
    }
}
#[cfg(not(windows))]
fn paste_native_edit(_: &str, _: TargetWindow) -> anyhow::Result<Option<OutputResult>> {
    Ok(None)
}
fn supports_synchronous_paste(class: &str) -> bool {
    class == "edit" || class.starts_with("richedit") || class == "riched20a" || class == "riched20w"
}
#[cfg(test)]
mod native_policy_tests {
    #[test]
    fn only_standard_edit_handlers_are_used() {
        for name in ["edit", "richeditd2dpt", "riched20w"] {
            assert!(super::supports_synchronous_paste(name));
        }
        for name in ["chrome_widgetwin_1", "winit window", "window"] {
            assert!(!super::supports_synchronous_paste(name));
        }
    }
}
