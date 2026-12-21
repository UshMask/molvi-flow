//! Clipboard backup, atomic paste injection via SendInput, and clipboard restoration.
//! Provides `ClipboardKeeper` for context-safe selection capture and atomic replacement.
//!
//! Selection capture restores a text backup only while it still owns the clipboard sequence.
//! Dictation preserving the clipboard uses Unicode insertion, so no paste-consumption delay is guessed.
//! Selection capture currently supports text-only backups; rich clipboard formats need a future provider.

use anyhow::{anyhow, Result};
use arboard::Clipboard;
use std::time::Duration;

#[cfg(target_os = "windows")]
mod injection {
    //! Ported from Voica `AutoInsert.cs:42-121`:
    //! * scan codes — terminals, consoles and IMEs mishandle synthesized keys whose `wScan` is 0
    //!   (the terminal receives the layout letter "v"/"м" instead of a paste);
    //! * the physical-modifier wait — an injected Ctrl+V while Alt/Shift/Win is still held turns
    //!   into Alt+Ctrl+V / the layout-switch chord, which loses or modifies the input;
    //! * the ordering — releasing Alt as a standalone event *after* the chord reads as a bare Alt
    //!   tap, activates the window menu and reproduces the exact bug the fix was meant to cure.
    //!   Stuck modifiers are therefore released inside the same `SendInput` batch, before Ctrl
    //!   goes down, and Ctrl is always the last event.

    use std::time::Duration;

    use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

    /// Virtual-key codes for the letters we paste/copy. Win32 headers only define them in some
    /// SDKs; the codes are stable across layouts.
    pub(super) const VK_C: u16 = 0x43;
    pub(super) const VK_V: u16 = 0x56;

    /// All physical modifiers must be released before injecting a chord.
    const MODIFIERS_TO_WAIT_FOR: [u16; 8] = [
        VK_LMENU,
        VK_RMENU,
        VK_LSHIFT,
        VK_RSHIFT,
        VK_LWIN,
        VK_RWIN,
        VK_LCONTROL,
        VK_RCONTROL,
    ];

    /// Wait cadence and budget (Voica `AutoInsert.cs:85-95`: 15 ms steps, <= 1000 ms).
    const MODIFIER_POLL_MS: u64 = 15;

    /// True while `vk` is physically held. Only the high bit is used; the low "pressed since the
    /// last poll" bit is irrelevant here.
    fn is_physically_down(vk: u16) -> bool {
        // SAFETY: GetAsyncKeyState only queries the current async key state.
        unsafe { (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0 }
    }

    pub(super) fn any_modifier_down() -> bool {
        MODIFIERS_TO_WAIT_FOR
            .iter()
            .any(|&vk| is_physically_down(vk))
    }

    /// Waits until modifiers are physically up (polled every 15 ms, at most `timeout_ms`).
    /// Returns false on timeout; the caller skips injection rather than releasing user-held keys.
    pub(super) async fn wait_for_modifiers_released(timeout_ms: u64) -> bool {
        let start = std::time::Instant::now();
        loop {
            if !any_modifier_down() {
                return true;
            }
            if start.elapsed() >= Duration::from_millis(timeout_ms) {
                tracing::info!(
                    "clipboard: modifiers still held after {} ms — skipping simulated input",
                    timeout_ms
                );
                return false;
            }
            tokio::time::sleep(Duration::from_millis(MODIFIER_POLL_MS)).await;
        }
    }

    /// The scan code `MapVirtualKeyW` reports for `vk`, or 0 when the OS cannot map it.
    fn scan_code_for(vk: u16) -> u16 {
        // SAFETY: MapVirtualKeyW has no memory arguments; it only maps a code.
        unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) as u16 }
    }

    /// Extended (non-numpad) keys need `KEYEVENTF_EXTENDEDKEY` when injected by scan code: it is
    /// what separates Right Alt from Left Alt (and Right Win from Left Win). Without it a stuck
    /// right-hand modifier would be "released" on the wrong side and stay stuck.
    fn needs_extended_flag(vk: u16) -> bool {
        matches!(vk, VK_RMENU | VK_RCONTROL | VK_LWIN | VK_RWIN)
    }

    /// Builds one keyboard `INPUT` event. Scan-code injection is the default; when the mapping
    /// returns 0 (synthesized/unknown virtual key) the event falls back to plain virtual-key
    /// injection without `KEYEVENTF_SCANCODE`. `scan_override` lets the tests exercise both paths
    /// without depending on the live keyboard layout; production always passes `None`.
    fn key_event_with(vk: u16, up: bool, scan_override: Option<u16>) -> INPUT {
        let scan = scan_override.unwrap_or_else(|| scan_code_for(vk));
        let mut flags = if up { KEYEVENTF_KEYUP } else { 0 };
        let w_scan = if scan != 0 {
            flags |= KEYEVENTF_SCANCODE;
            if needs_extended_flag(vk) {
                flags |= KEYEVENTF_EXTENDEDKEY;
            }
            scan
        } else {
            0
        };

        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    // wVk may be 0 together with KEYEVENTF_SCANCODE; keeping it helps the few
                    // apps/IMEs that inspect wVk before wScan.
                    wVk: vk,
                    wScan: w_scan,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    fn key_down(vk: u16) -> INPUT {
        key_event_with(vk, false, None)
    }

    fn key_up(vk: u16) -> INPUT {
        key_event_with(vk, true, None)
    }

    /// Event batch for `Ctrl+<key>`: stuck-modifier releases first (inside the same batch), then
    /// Ctrl-down, the key down/up and Ctrl-up last. A standalone modifier-up after the chord is
    /// never emitted (Voica `AutoInsert.cs:52-61`).
    fn chord_events(key_vk: u16, stuck_modifiers: &[u16]) -> Vec<INPUT> {
        let mut events = Vec::with_capacity(stuck_modifiers.len() + 4);
        for &modifier in stuck_modifiers {
            events.push(key_up(modifier));
        }
        events.push(key_down(VK_CONTROL));
        events.push(key_down(key_vk));
        events.push(key_up(key_vk));
        events.push(key_up(VK_CONTROL));
        events
    }

    pub(super) fn copy_now() -> anyhow::Result<()> {
        let sent = send_now(VK_C);
        anyhow::ensure!(
            sent == 4,
            "Windows отклонила копирование ({sent}/4 событий)."
        );
        Ok(())
    }
    pub(super) fn paste_now() -> u32 {
        send_now(VK_V)
    }
    fn send_now(key: u16) -> u32 {
        let events = chord_events(key, &[]);
        let sent = unsafe {
            SendInput(
                events.len() as u32,
                events.as_ptr(),
                std::mem::size_of::<INPUT>() as i32,
            )
        };
        if (1..=3).contains(&sent) {
            // Release only keys whose down event was accepted without its up.
            let release = [key_up(key), key_up(VK_CONTROL)];
            let release = if sent == 2 {
                &release[..]
            } else {
                &release[1..]
            };
            unsafe {
                SendInput(
                    release.len() as u32,
                    release.as_ptr(),
                    std::mem::size_of::<INPUT>() as i32,
                );
            }
        }
        sent
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            INPUT, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP,
            KEYEVENTF_SCANCODE, VK_CONTROL, VK_LMENU, VK_RMENU, VK_RSHIFT,
        };

        /// Reads the keyboard union member of an `INPUT` built by this module.
        fn kb(input: &INPUT) -> KEYBDINPUT {
            // SAFETY: every event built here uses the keyboard union member.
            unsafe { input.Anonymous.ki }
        }

        #[test]
        fn scan_code_is_available_for_paste_and_copy_keys() {
            // VK→VSC mapping for letter keys is layout-independent, so both must map.
            assert_ne!(scan_code_for(VK_V), 0, "VK_V must map to a scan code");
            assert_ne!(scan_code_for(VK_C), 0, "VK_C must map to a scan code");
        }

        #[test]
        fn scan_code_events_set_scancode_flag_and_keyup() {
            let down = key_down(VK_V);
            assert_eq!(down.r#type, INPUT_KEYBOARD);
            assert_eq!(kb(&down).wVk, VK_V);
            assert_ne!(kb(&down).wScan, 0);
            assert_eq!(kb(&down).dwFlags & KEYEVENTF_SCANCODE, KEYEVENTF_SCANCODE);
            assert_eq!(kb(&down).dwFlags & KEYEVENTF_KEYUP, 0);

            let up = key_up(VK_V);
            assert_eq!(up.r#type, INPUT_KEYBOARD);
            assert_ne!(kb(&up).wScan, 0);
            assert_eq!(kb(&up).dwFlags & KEYEVENTF_SCANCODE, KEYEVENTF_SCANCODE);
            assert_eq!(kb(&up).dwFlags & KEYEVENTF_KEYUP, KEYEVENTF_KEYUP);
        }

        #[test]
        fn zero_scan_code_falls_back_to_virtual_key_event() {
            // Forced through the injectable override, independent of the live layout.
            let down = key_event_with(VK_V, false, Some(0));
            assert_eq!(down.r#type, INPUT_KEYBOARD);
            assert_eq!(kb(&down).wVk, VK_V);
            assert_eq!(kb(&down).wScan, 0);
            assert_eq!(kb(&down).dwFlags, 0);

            let up = key_event_with(VK_V, true, Some(0));
            assert_eq!(kb(&up).wVk, VK_V);
            assert_eq!(kb(&up).wScan, 0);
            assert_eq!(kb(&up).dwFlags & KEYEVENTF_SCANCODE, 0);
            assert_eq!(kb(&up).dwFlags, KEYEVENTF_KEYUP);
        }

        #[test]
        fn extended_keys_keep_extended_flag_in_scan_code_events() {
            let alt_up = key_event_with(VK_RMENU, true, Some(0x38));
            assert_eq!(kb(&alt_up).wScan, 0x38);
            assert_eq!(kb(&alt_up).dwFlags & KEYEVENTF_SCANCODE, KEYEVENTF_SCANCODE);
            assert_eq!(kb(&alt_up).dwFlags & KEYEVENTF_KEYUP, KEYEVENTF_KEYUP);
            assert_eq!(
                kb(&alt_up).dwFlags & KEYEVENTF_EXTENDEDKEY,
                KEYEVENTF_EXTENDEDKEY
            );

            let letter_down = key_event_with(VK_V, false, Some(0x2F));
            assert_eq!(kb(&letter_down).dwFlags & KEYEVENTF_EXTENDEDKEY, 0);
            assert_eq!(kb(&letter_down).dwFlags, KEYEVENTF_SCANCODE);
        }

        #[test]
        fn chord_releases_stuck_modifiers_before_ctrl_down_and_ends_with_ctrl_up() {
            let events = chord_events(VK_V, &[VK_LMENU, VK_RSHIFT]);
            assert_eq!(events.len(), 6);

            // Stuck modifiers are released inside the same batch, BEFORE Ctrl goes down: a
            // standalone Alt-up after the chord reads as a bare Alt tap and reverts the fix.
            assert_eq!(kb(&events[0]).wVk, VK_LMENU);
            assert_ne!(kb(&events[0]).dwFlags & KEYEVENTF_KEYUP, 0);
            assert_eq!(kb(&events[1]).wVk, VK_RSHIFT);
            assert_ne!(kb(&events[1]).dwFlags & KEYEVENTF_KEYUP, 0);

            // Ctrl down → key down/up → Ctrl up last.
            assert_eq!(kb(&events[2]).wVk, VK_CONTROL);
            assert_eq!(kb(&events[2]).dwFlags & KEYEVENTF_KEYUP, 0);
            assert_eq!(kb(&events[3]).wVk, VK_V);
            assert_eq!(kb(&events[4]).wVk, VK_V);
            assert_ne!(kb(&events[4]).dwFlags & KEYEVENTF_KEYUP, 0);
            assert_eq!(kb(&events[5]).wVk, VK_CONTROL);
            assert_ne!(kb(&events[5]).dwFlags & KEYEVENTF_KEYUP, 0);
            assert_eq!(kb(events.last().unwrap()).wVk, VK_CONTROL);

            // With no stuck modifiers the batch is exactly the four-event chord.
            let clean = chord_events(VK_V, &[]);
            assert_eq!(clean.len(), 4);
            assert_eq!(kb(&clean[0]).wVk, VK_CONTROL);
            assert_eq!(kb(&clean[3]).wVk, VK_CONTROL);
        }
    }
}

/// Safe clipboard context manager for capturing selected text and replacing it atomically
/// without losing the user's previous clipboard contents.
pub struct ClipboardKeeper {
    prev_text: Option<String>,
    #[cfg(windows)]
    snapshot: Option<crate::clipboard_snapshot::Snapshot>,
    target: crate::target::TargetWindow,
    owned_sequence: Option<u32>,
}

impl Drop for ClipboardKeeper {
    fn drop(&mut self) {
        self.restore_if_owned();
    }
}

impl Default for ClipboardKeeper {
    fn default() -> Self {
        Self::new()
    }
}

impl ClipboardKeeper {
    pub fn target_process(&self) -> u32 {
        self.target.process_id()
    }

    pub fn new() -> Self {
        let before = clipboard_sequence();
        let prev_text = match Clipboard::new() {
            Ok(mut cb) => cb.get_text().ok(),
            Err(_) => None,
        };
        Self {
            #[cfg(windows)]
            snapshot: None,
            prev_text: if before == clipboard_sequence() {
                prev_text
            } else {
                None
            },
            target: crate::target::TargetWindow::current(),
            owned_sequence: None,
        }
    }

    /// Captures the currently selected text in the active foreground window
    /// without stealing focus. Returns the keeper (which holds the original clipboard backup)
    /// and the captured text.
    pub async fn capture_selection(timeout_ms: u64) -> Result<(Self, String)> {
        let mut keeper = Self::new();

        #[cfg(target_os = "windows")]
        {
            use windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber;

            // Send Ctrl+C after waiting out physically held modifiers, so Alt+Ctrl+C cannot form
            // the layout-switch chord and lose the selection.
            if !prepare_injection().await || !keeper.target.is_foreground() {
                return Err(anyhow!("Окно изменилось или клавиши удерживаются"));
            }
            // Take the backup after modifier waiting, not one second before the actual copy.
            let original_target = keeper.target;
            keeper = Self::new();
            keeper.target = original_target;
            let snapshot = crate::clipboard_snapshot::Snapshot::capture()?;
            let seq_before = snapshot.sequence;
            keeper.snapshot = Some(snapshot);
            if seq_before != clipboard_sequence() {
                return Err(anyhow!("Буфер изменился. Повторите действие."));
            }
            if !keeper.target.is_foreground() {
                return Err(anyhow!("Окно изменилось. Повторите действие."));
            }
            injection::copy_now()?;

            let start = std::time::Instant::now();
            let timeout = Duration::from_millis(timeout_ms.max(50));
            let mut captured = None;

            while start.elapsed() < timeout {
                tokio::time::sleep(Duration::from_millis(15)).await;
                let seq_now = unsafe { GetClipboardSequenceNumber() };
                if seq_now != seq_before {
                    let owner =
                        unsafe { windows_sys::Win32::System::DataExchange::GetClipboardOwner() };
                    let mut pid = 0;
                    unsafe {
                        windows_sys::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(
                            owner, &mut pid,
                        );
                    }
                    if !keeper.target.is_foreground() || pid != keeper.target.process_id() {
                        return Err(anyhow!(
                            "Другое приложение изменило буфер; его содержимое сохранено"
                        ));
                    }
                    keeper.owned_sequence = Some(seq_now);
                    if let Ok(mut cb) = Clipboard::new() {
                        if let Ok(t) = cb.get_text() {
                            if clipboard_sequence() != seq_now || !keeper.target.is_foreground() {
                                return Err(anyhow!(
                                    "Буфер или окно изменились во время чтения выделения"
                                ));
                            }
                            if !t.trim().is_empty() {
                                captured = Some((t, seq_now));
                                break;
                            }
                        }
                    }
                }
            }

            if let Some((text, captured_sequence)) = captured {
                tracing::info!(
                    "ClipboardKeeper: captured {} chars from selection",
                    text.len()
                );
                keeper.owned_sequence = Some(captured_sequence);
                keeper.restore_if_owned();
                Ok((keeper, text))
            } else {
                // Nothing was selected or copied: restore original clipboard
                keeper.restore();
                Err(anyhow!("Текст не выделен"))
            }
        }

        #[cfg(not(target_os = "windows"))]
        {
            if let Some(text) = keeper.prev_text.clone() {
                if !text.trim().is_empty() {
                    return Ok((keeper, text));
                }
            }
            Err(anyhow!("Текст не выделен"))
        }
    }

    /// Uses Unicode injection to preserve the clipboard without guessing when Ctrl+V was consumed.
    pub async fn replace_selection(mut self, new_text: &str) -> Result<()> {
        self.restore_if_owned();
        match crate::output::deliver(new_text, crate::OutputMode::Paste, false, self.target).await?
        {
            crate::output::OutputResult::InputSent | crate::output::OutputResult::Copied => Ok(()),
            crate::output::OutputResult::CopiedFallback(reason)
            | crate::output::OutputResult::PartiallyInserted { reason, .. } => Err(anyhow!(reason)),
        }
    }
    fn restore_if_owned(&mut self) {
        #[cfg(target_os = "windows")]
        if let Some(sequence) = self.owned_sequence.take() {
            if let Some(snapshot) = &self.snapshot {
                if let Err(error) = snapshot.restore(sequence) {
                    tracing::warn!("Clipboard restore: {error}");
                }
            } else {
                restore_owned_text(sequence, self.prev_text.as_deref());
            }
        }
    }
    pub fn restore(mut self) {
        self.restore_if_owned();
    }
}

#[cfg(target_os = "windows")]
fn restore_owned_text(sequence: u32, previous: Option<&str>) {
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::{DataExchange::*, Memory::*};
    // Allocate before taking the global clipboard lock. The sequence check and write are atomic
    // with respect to other clipboard writers, so even another copy of the same text is preserved.
    let text: Vec<u16> = previous
        .unwrap_or("")
        .encode_utf16()
        .chain(Some(0))
        .collect();
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, text.len() * 2);
        if memory.is_null() {
            return;
        }
        let pointer = GlobalLock(memory) as *mut u16;
        if pointer.is_null() {
            GlobalFree(memory);
            return;
        }
        std::ptr::copy_nonoverlapping(text.as_ptr(), pointer, text.len());
        GlobalUnlock(memory);
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        let class: Vec<u16> = "STATIC".encode_utf16().chain(Some(0)).collect();
        let owner = CreateWindowExW(
            0,
            class.as_ptr(),
            std::ptr::null(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
        );
        if owner.is_null() {
            GlobalFree(memory);
            return;
        }
        if OpenClipboard(owner) == 0 {
            DestroyWindow(owner);
            GlobalFree(memory);
            return;
        }
        let emptied = GetClipboardSequenceNumber() == sequence && EmptyClipboard() != 0;
        let transferred = emptied && previous.is_some() && !SetClipboardData(13, memory).is_null();
        CloseClipboard();
        DestroyWindow(owner);
        if !transferred {
            GlobalFree(memory);
        }
    }
}

/// Backwards-compatible injector for speech transcription paste.
pub struct ClipboardInjector;

pub(crate) async fn prepare_injection() -> bool {
    #[cfg(target_os = "windows")]
    {
        injection::wait_for_modifiers_released(1000).await
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

pub(crate) fn paste_now() -> Result<u32> {
    #[cfg(target_os = "windows")]
    {
        Ok(injection::paste_now())
    }
    #[cfg(not(target_os = "windows"))]
    {
        Err(anyhow!("Paste requires Windows"))
    }
}

pub(crate) fn modifiers_released_now() -> bool {
    #[cfg(target_os = "windows")]
    {
        !injection::any_modifier_down()
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

impl ClipboardKeeper {
    /// Sets `text` on the clipboard, pastes it with Ctrl+V and leaves the text there
    /// (does not restore the previous clipboard). Used when the user enables
    /// "keep inserted text in clipboard".
    pub async fn paste_keeping(text: &str) -> Result<()> {
        let target = crate::target::TargetWindow::current();
        match crate::output::deliver(text, crate::OutputMode::Paste, true, target).await? {
            crate::output::OutputResult::InputSent | crate::output::OutputResult::Copied => Ok(()),
            crate::output::OutputResult::CopiedFallback(reason)
            | crate::output::OutputResult::PartiallyInserted { reason, .. } => Err(anyhow!(reason)),
        }
    }
}

impl ClipboardInjector {
    /// Directly sets clipboard text without pasting.
    pub fn copy_text(text: &str) -> Result<()> {
        let mut cb = Clipboard::new()?;
        cb.set_text(text.to_owned())?;
        Ok(())
    }

    /// Uses guarded Unicode input. Unsupported symbols use an explicit clipboard fallback.
    pub async fn inject_text(text: &str) -> Result<()> {
        let keeper = ClipboardKeeper::new();
        keeper.replace_selection(text).await
    }

    /// Injects text into the focused field honouring the "keep clipboard" setting:
    /// `keep_clipboard = true` leaves the dictated text on the clipboard, `false`
    /// restores whatever the user had copied before.
    pub async fn inject_text_with(text: &str, keep_clipboard: bool) -> Result<()> {
        if keep_clipboard {
            ClipboardKeeper::paste_keeping(text).await
        } else {
            Self::inject_text(text).await
        }
    }
}

/// Detect an intervening copy while a requested transformation is running.
pub fn clipboard_sequence() -> u32 {
    #[cfg(target_os = "windows")]
    unsafe {
        windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber()
    }
    #[cfg(not(target_os = "windows"))]
    {
        0
    }
}
