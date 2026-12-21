//! Win32 Low-Level Keyboard Hook for robust Push-to-Talk and Multi-Action Shortcuts.

use molvi_core::key_chord::{ALT, CTRL, CTRL_WIN, SHIFT, WIN};
use std::cell::RefCell;
use std::sync::{mpsc as control, Mutex};
use tokio::sync::mpsc;
use windows_sys::Win32::Foundation::LRESULT;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyAction {
    DictationStart,
    DictationStop,
    TranslateStart,
    TranslateStop,
    AskAiStart,
    AskAiStop,
    EditSelection,
    TranslateSelection,
    PolishSelection,
    HistoryOpen,
    RepeatPaste,
    AudioRewind,
    CancelRecording,
}

#[derive(Debug, Clone, Copy)]
pub enum HotkeyEvent {
    Press { shift: bool, ctrl: bool, at: u32 },
    Release(u32),
    Configure(HotkeyConfig),
    Action(HotkeyAction),
}

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DictationMode {
    PushToTalk,
    Toggle,
    HoldOrToggle,
}

/// Maximum gap between the two presses of a double tap (Voica `Hotkey.cs:39` — 350 ms).
/// Kept as one named constant so the hook logic and its test cannot drift apart.
pub const DOUBLE_TAP_WINDOW_MS: u32 = 350;
const HOLD_THRESHOLD_MS: u32 = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HotkeyConfig {
    pub primary_vk: u16,
    pub primary_modifiers: u8,
    pub selection: molvi_core::key_chord::Chord,
    pub mode: DictationMode,
    pub double_tap_toggle: bool,
}

impl Default for HotkeyConfig {
    fn default() -> Self {
        Self {
            primary_modifiers: 0,
            selection: molvi_core::key_chord::Chord {
                key: 0x55,
                modifiers: 2,
            },
            primary_vk: VK_RMENU, // Right Alt by default
            mode: DictationMode::PushToTalk,
            double_tap_toggle: true,
        }
    }
}

/// Maps a human readable hotkey name from the settings UI to a virtual-key code.
/// Unknown names fall back to Right Alt (the documented default).
pub fn primary_vk_from_name(name: &str) -> u16 {
    match name.trim().to_ascii_lowercase().as_str() {
        "right alt" | "rightalt" | "alt right" => VK_RMENU,
        "left alt" | "leftalt" | "alt" => VK_LMENU,
        "right ctrl" | "right control" | "rightctrl" => VK_RCONTROL,
        "left ctrl" | "left control" | "ctrl" | "control" => VK_LCONTROL,
        "f8" => VK_F8,
        "f9" => VK_F9,
        "f10" => VK_F10,
        "caps lock" | "capslock" => VK_CAPITAL,
        _ => molvi_core::key_chord::Chord::parse(name)
            .map(|c| c.key)
            .unwrap_or(VK_RMENU),
    }
}

impl HotkeyConfig {
    pub fn settings(settings: &molvi_core::Settings) -> Self {
        let mut config = Self::from_settings(
            settings.is_ptt_mode,
            settings.double_tap_toggle,
            &settings.selected_hotkey,
        );
        if settings.hotkey_hold_or_toggle {
            config.mode = DictationMode::HoldOrToggle;
        }
        config.selection = molvi_core::key_chord::Chord::parse(&settings.selected_text_hotkey)
            .unwrap_or(config.selection);
        config
    }
    fn selection_action(&self, vk: u16, modifiers: u8) -> Option<HotkeyAction> {
        self.selection
            .matches(vk, modifiers)
            .then_some(HotkeyAction::EditSelection)
    }

    /// Builds the runtime hook configuration from typed user settings.
    pub fn from_settings(
        is_ptt_mode: bool,
        double_tap_toggle: bool,
        selected_hotkey: &str,
    ) -> Self {
        Self {
            primary_modifiers: molvi_core::key_chord::Chord::parse(selected_hotkey)
                .map(|c| c.modifiers)
                .unwrap_or(0),
            selection: molvi_core::key_chord::Chord {
                key: 0x55,
                modifiers: 2,
            },
            primary_vk: primary_vk_from_name(selected_hotkey),
            mode: if is_ptt_mode {
                DictationMode::PushToTalk
            } else {
                DictationMode::Toggle
            },
            double_tap_toggle,
        }
    }
}

const WM_CONFIGURE: u32 = WM_APP + 41;

enum Command {
    Configure(HotkeyConfig),
    Stop,
}

pub struct HotkeyManager {
    thread_id: u32,
    commands: control::Sender<Command>,
    worker: Mutex<Option<std::thread::JoinHandle<()>>>,
}

// Only the hook's own thread can access this state. Cross-thread updates are messages.
thread_local! { static HOOK: RefCell<Option<HookState>> = const { RefCell::new(None) }; }
struct HookState {
    config: HotkeyConfig,
    sender: mpsc::UnboundedSender<HotkeyEvent>,
    sessions: molvi_core::session::SessionCoordinator,
    held: [bool; 256],
    consumed: [bool; 256],
    ctrl_win_active: bool,
    swallow_escape: bool,
}

fn physical_key(vk: u16, flags: u32) -> u16 {
    match vk {
        VK_CONTROL if flags & LLKHF_EXTENDED != 0 => VK_RCONTROL,
        VK_CONTROL => VK_LCONTROL,
        _ => vk,
    }
}

impl HookState {
    // A key-up can disappear when Windows changes desktops or another app
    // consumes it. Reconcile only keys we already saw, before the next chord.
    // The current event is not yet reflected in GetAsyncKeyState. A swallowed
    // Win-down is invisible to it. Keep it during Ctrl repeats, but never
    // let a stale swallowed Win turn a fresh Ctrl press into dictation.
    fn reconcile_ctrl_win(&mut self, vk: u16, now: u32, mut down: impl FnMut(u16) -> bool) {
        for (index, held) in self.held.iter_mut().enumerate() {
            if *held && (!self.consumed[index] || index == vk as usize) && !down(index as u16) {
                *held = false;
                self.consumed[index] = false;
            }
        }
        let ctrl = self.held[VK_LCONTROL as usize] || self.held[VK_RCONTROL as usize];
        if !ctrl && matches!(vk, VK_LCONTROL | VK_RCONTROL) {
            for key in [VK_LWIN as usize, VK_RWIN as usize] {
                if self.consumed[key] {
                    self.held[key] = false;
                    self.consumed[key] = false;
                }
            }
        }
        let win = self.held[VK_LWIN as usize] || self.held[VK_RWIN as usize];
        if self.ctrl_win_active && !(ctrl && win) {
            self.ctrl_win_active = false;
            let _ = self.sender.send(HotkeyEvent::Release(now));
        }
    }

    fn ctrl_win_event(
        &mut self,
        vk: u16,
        down: bool,
        repeat: bool,
        modifiers: u8,
        now: u32,
    ) -> (Option<HotkeyEvent>, bool) {
        let ctrl = self.held[VK_LCONTROL as usize] || self.held[VK_RCONTROL as usize];
        let win = self.held[VK_LWIN as usize] || self.held[VK_RWIN as usize];
        let action = if self.ctrl_win_active && !(ctrl && win) {
            self.ctrl_win_active = false;
            Some(HotkeyEvent::Release(now))
        } else if !self.ctrl_win_active
            && down
            && !repeat
            && ctrl
            && win
            && modifiers & (ALT | SHIFT) == 0
            && !self.held.iter().enumerate().any(|(key, held)| {
                *held && !matches!(key as u16, VK_LCONTROL | VK_RCONTROL | VK_LWIN | VK_RWIN)
            })
        {
            self.ctrl_win_active = true;
            Some(HotkeyEvent::Press {
                shift: false,
                ctrl: false,
                at: now,
            })
        } else {
            None
        };
        // A Win key already forwarded to the shell must also get its key-up.
        let swallow = consume_shortcut(
            &mut self.consumed,
            vk,
            down,
            matches!(vk, VK_LWIN | VK_RWIN) && action.is_some() && down,
        );
        (action, swallow)
    }
}

pub(crate) struct HotkeyState {
    config: HotkeyConfig,
    recording: bool,
    locked: bool,
    pressed: bool,
    last_press: Option<u32>,
    stop_action: HotkeyAction,
}
impl HotkeyState {
    pub(crate) fn new(config: HotkeyConfig) -> Self {
        Self {
            config,
            recording: false,
            locked: false,
            pressed: false,
            last_press: None,
            stop_action: HotkeyAction::DictationStop,
        }
    }

    pub(crate) fn handle(&mut self, event: HotkeyEvent, capturing: bool) -> Option<HotkeyAction> {
        if self.recording != capturing {
            // Island, wake word, Escape and capture failures can change the recording.
            // A recording started outside this shortcut can be ended by a fresh press.
            self.recording = capturing;
            self.locked = capturing;
            self.last_press = None;
            self.stop_action = HotkeyAction::DictationStop;
        }
        self.action(event)
    }

    fn action(&mut self, event: HotkeyEvent) -> Option<HotkeyAction> {
        match event {
            HotkeyEvent::Press { shift, ctrl, at } => self.down(shift, ctrl, at),
            HotkeyEvent::Release(at) => self.up(at),
            HotkeyEvent::Configure(config) => self.configure(config),
            HotkeyEvent::Action(action) => Some(action),
        }
    }
    fn down(&mut self, shift: bool, ctrl: bool, now: u32) -> Option<HotkeyAction> {
        if self.pressed {
            return None;
        }
        self.pressed = true;
        let double = self.config.mode == DictationMode::PushToTalk
            && self.config.double_tap_toggle
            && self
                .last_press
                .is_some_and(|p| now.wrapping_sub(p) < DOUBLE_TAP_WINDOW_MS);
        self.last_press = Some(now);
        if self.recording {
            if self.locked {
                self.recording = false;
                self.locked = false;
                return Some(self.stop_action);
            }
            return None;
        }
        self.recording = true;
        self.locked = double || self.config.mode == DictationMode::Toggle;
        let (start, stop) = if shift {
            (HotkeyAction::TranslateStart, HotkeyAction::TranslateStop)
        } else if ctrl {
            (HotkeyAction::AskAiStart, HotkeyAction::AskAiStop)
        } else {
            (HotkeyAction::DictationStart, HotkeyAction::DictationStop)
        };
        self.stop_action = stop;
        Some(start)
    }
    fn up(&mut self, now: u32) -> Option<HotkeyAction> {
        if !std::mem::take(&mut self.pressed) {
            return None;
        }
        if self.recording && !self.locked {
            if self.config.mode == DictationMode::HoldOrToggle
                && self
                    .last_press
                    .is_some_and(|p| now.wrapping_sub(p) < HOLD_THRESHOLD_MS)
            {
                self.locked = true;
                return None;
            }
            self.recording = false;
            Some(self.stop_action)
        } else {
            None
        }
    }
    fn configure(&mut self, config: HotkeyConfig) -> Option<HotkeyAction> {
        let stop = self.recording.then_some(self.stop_action);
        *self = Self::new(config);
        stop
    }
}

impl HotkeyManager {
    pub fn start(
        config: HotkeyConfig,
        sessions: molvi_core::session::SessionCoordinator,
    ) -> (Self, mpsc::UnboundedReceiver<HotkeyEvent>) {
        let (sender, receiver) = mpsc::unbounded_channel();
        let (commands, controls) = control::channel();
        let (ready_tx, ready_rx) = control::sync_channel(1);
        let worker = std::thread::spawn(move || unsafe {
            let mut msg: MSG = std::mem::zeroed();
            // Establish the queue before publishing its thread id (Drop can run immediately).
            PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_NOREMOVE);
            HOOK.with(|slot| {
                *slot.borrow_mut() = Some(HookState {
                    config,
                    sender,
                    sessions,
                    held: [false; 256],
                    consumed: [false; 256],
                    ctrl_win_active: false,
                    swallow_escape: false,
                })
            });
            let hook = SetWindowsHookExW(
                WH_KEYBOARD_LL,
                Some(low_level_keyboard_proc),
                windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null()),
                0,
            );
            if hook.is_null() {
                tracing::error!("Не удалось установить горячие клавиши Windows");
                let _ = ready_tx.send(0);
                HOOK.with(|slot| *slot.borrow_mut() = None);
                return;
            }
            let _ = ready_tx.send(GetCurrentThreadId());
            'messages: while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                if msg.message == WM_CONFIGURE {
                    for command in controls.try_iter() {
                        match command {
                            Command::Stop => break 'messages,
                            Command::Configure(config) => HOOK.with(|slot| {
                                if let Some(hook) = slot.borrow_mut().as_mut() {
                                    if hook.config != config {
                                        hook.ctrl_win_active = false;
                                        hook.config = config;
                                        let _ = hook.sender.send(HotkeyEvent::Configure(config));
                                    }
                                }
                            }),
                        }
                    }
                } else {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            UnhookWindowsHookEx(hook);
            HOOK.with(|slot| *slot.borrow_mut() = None);
        });
        let thread_id = ready_rx.recv().unwrap_or(0);
        (
            Self {
                thread_id,
                commands,
                worker: Mutex::new(Some(worker)),
            },
            receiver,
        )
    }
    fn send(&self, command: Command) {
        if self.thread_id != 0 && self.commands.send(command).is_ok() {
            unsafe {
                PostThreadMessageW(self.thread_id, WM_CONFIGURE, 0, 0);
            }
        }
    }
    pub fn is_installed(&self) -> bool {
        self.thread_id != 0
            && self
                .worker
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|w| !w.is_finished())
    }
    pub fn apply_config(&self, config: HotkeyConfig) {
        self.send(Command::Configure(config));
    }
    pub fn shutdown(&self) {
        let worker = self.worker.lock().unwrap().take();
        if let Some(worker) = worker {
            self.send(Command::Stop);
            if worker.join().is_err() {
                tracing::error!("Keyboard worker failed during shutdown");
            }
        }
    }
}
impl Drop for HotkeyManager {
    fn drop(&mut self) {
        self.shutdown();
    }
}
fn is_injected(flags: u32) -> bool {
    flags & LLKHF_INJECTED != 0
}

/// Consume an accepted shortcut's whole physical press, including repeats and
/// key-up after modifiers/configuration change. Unrelated typing passes through.
fn consume_shortcut(consumed: &mut [bool; 256], vk: u16, down: bool, accepted: bool) -> bool {
    let Some(key) = consumed.get_mut(vk as usize) else {
        return false;
    };
    let swallow = *key || (down && accepted);
    *key = down && swallow;
    swallow
}

unsafe extern "system" fn low_level_keyboard_proc(
    n_code: i32,
    w_param: usize,
    l_param: isize,
) -> LRESULT {
    if n_code >= 0 {
        let kbd = &*(l_param as *const KBDLLHOOKSTRUCT);
        if !is_injected(kbd.flags) {
            let swallow = HOOK.with(|slot| {
                // Avoid reentrant borrow panics across the OS callback boundary.
                let Ok(mut slot) = slot.try_borrow_mut() else {
                    return false;
                };
                let Some(hook) = slot.as_mut() else {
                    return false;
                };
                let vk = physical_key(kbd.vkCode as u16, kbd.flags);
                let down = w_param == WM_KEYDOWN as usize || w_param == WM_SYSKEYDOWN as usize;
                let up = w_param == WM_KEYUP as usize || w_param == WM_SYSKEYUP as usize;
                if !down && !up {
                    return false;
                }
                let required = hook.config.primary_modifiers;
                let ctrl_win = CTRL_WIN.matches(hook.config.primary_vk, required)
                    && matches!(vk, VK_LCONTROL | VK_RCONTROL | VK_LWIN | VK_RWIN);
                if ctrl_win && down && !hook.consumed[vk as usize] {
                    hook.reconcile_ctrl_win(vk, kbd.time, |key| GetAsyncKeyState(key as i32) < 0);
                }
                let repeat = hook.held.get(vk as usize).copied().unwrap_or(false);
                if let Some(held) = hook.held.get_mut(vk as usize) {
                    *held = down;
                }
                if vk == VK_ESCAPE {
                    if down && !repeat {
                        hook.swallow_escape = hook.sessions.can_cancel_now();
                        let _ = hook
                            .sender
                            .send(HotkeyEvent::Action(HotkeyAction::CancelRecording));
                    }
                    let swallow = hook.swallow_escape;
                    if up {
                        hook.swallow_escape = false;
                    }
                    return swallow;
                }
                let primary = match hook.config.primary_vk {
                    VK_RMENU => {
                        vk == VK_RMENU || (vk == VK_MENU && kbd.flags & LLKHF_EXTENDED != 0)
                    }
                    VK_RCONTROL => {
                        vk == VK_RCONTROL || (vk == VK_CONTROL && kbd.flags & LLKHF_EXTENDED != 0)
                    }
                    target => vk == target,
                };
                let modifiers = (if GetAsyncKeyState(VK_CONTROL as i32) < 0 {
                    CTRL
                } else {
                    0
                }) | (if GetAsyncKeyState(VK_MENU as i32) < 0 {
                    ALT
                } else {
                    0
                }) | (if GetAsyncKeyState(VK_SHIFT as i32) < 0 {
                    SHIFT
                } else {
                    0
                }) | (if GetAsyncKeyState(VK_LWIN as i32) < 0
                    || GetAsyncKeyState(VK_RWIN as i32) < 0
                {
                    WIN
                } else {
                    0
                });
                // Win32 timestamps measure physical holds even if hook dispatch was delayed.
                let now = kbd.time;
                if ctrl_win {
                    let (action, swallow) = hook.ctrl_win_event(vk, down, repeat, modifiers, now);
                    if let Some(action) = action {
                        let _ = hook.sender.send(action);
                    }
                    return swallow;
                }
                let action = if primary && (up || required == 0 || modifiers == required) {
                    if up {
                        Some(HotkeyEvent::Release(now))
                    } else if !repeat {
                        Some(HotkeyEvent::Press {
                            shift: required == 0 && modifiers & SHIFT != 0,
                            ctrl: required == 0 && modifiers & CTRL != 0,
                            at: now,
                        })
                    } else {
                        None
                    }
                } else if down && !repeat {
                    hook.config
                        .selection_action(vk, modifiers)
                        .or({
                            if modifiers == ALT | SHIFT && vk == 0x56 {
                                Some(HotkeyAction::RepeatPaste)
                            } else if modifiers == ALT {
                                match vk {
                                    0x51 => Some(HotkeyAction::TranslateSelection),
                                    0x57 => Some(HotkeyAction::PolishSelection),
                                    0x48 => Some(HotkeyAction::HistoryOpen),
                                    0x52 => Some(HotkeyAction::AudioRewind),
                                    _ => None,
                                }
                            } else {
                                None
                            }
                        })
                        .map(HotkeyEvent::Action)
                } else {
                    None
                };
                let accepted = action.is_some();
                if let Some(action) = action {
                    let _ = hook.sender.send(action);
                }
                // Do not forward dictation keys to DefWindowProc/the active app:
                // Alt/F10 would activate menus and can produce a Windows warning.
                consume_shortcut(&mut hook.consumed, vk, down, accepted)
            });
            if swallow {
                return 1;
            }
        }
    }
    CallNextHookEx(std::ptr::null_mut(), n_code, w_param, l_param)
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcuts_consume_repeats_and_release_without_eating_other_keys() {
        let mut consumed = [false; 256];
        for vk in [VK_RMENU, VK_F8, VK_F10, 0x55] {
            assert!(consume_shortcut(&mut consumed, vk, true, true));
            assert!(consume_shortcut(&mut consumed, vk, true, false));
            assert!(!consume_shortcut(&mut consumed, 0x41, true, false));
            // The accepted chord may no longer match after releasing modifiers
            // or applying new settings, but its key-up still belongs to us.
            assert!(consume_shortcut(&mut consumed, vk, false, false));
            assert!(!consume_shortcut(&mut consumed, vk, true, false));
            assert!(!consume_shortcut(&mut consumed, vk, false, true));
        }
    }

    #[test]
    fn selection_shortcut_configuration_is_applied() {
        let mut settings = molvi_core::Settings::default();
        let config = HotkeyConfig::settings(&settings);
        assert_eq!(
            config.selection_action(0x55, 2),
            Some(HotkeyAction::EditSelection)
        );
        settings.selected_text_hotkey = "Alt + Shift + T".into();
        let config = HotkeyConfig::settings(&settings);
        assert_eq!(
            config.selection_action(0x54, 6),
            Some(HotkeyAction::EditSelection)
        );
        assert_eq!(config.selection_action(0x54, 2), None);
        assert_eq!(config.selection_action(0x55, 2), None);
    }
    #[test]
    fn chord_modifiers_are_not_secondary_dictation_actions() {
        let config = HotkeyConfig::from_settings(true, false, "Ctrl+Shift+F12");
        assert_eq!(config.primary_modifiers, 5);
        assert_eq!(config.primary_vk, VK_F12);
        let mut state = HotkeyState::new(config);
        assert_eq!(
            state.down(false, false, 100),
            Some(HotkeyAction::DictationStart)
        );
        assert_eq!(state.up(100), Some(HotkeyAction::DictationStop));
    }
    #[test]
    fn test_primary_vk_from_name() {
        assert_eq!(primary_vk_from_name("Right Alt"), VK_RMENU);
        assert_eq!(primary_vk_from_name("right alt"), VK_RMENU);
        assert_eq!(primary_vk_from_name("Left Ctrl"), VK_LCONTROL);
        assert_eq!(primary_vk_from_name("F8"), VK_F8);
        assert_eq!(primary_vk_from_name("unknown combo"), VK_RMENU);
    }

    #[test]
    fn test_hotkey_config_from_settings() {
        let toggle = HotkeyConfig::from_settings(false, false, "Left Ctrl");
        assert_eq!(toggle.primary_vk, VK_LCONTROL);
        assert_eq!(toggle.mode, DictationMode::Toggle);
        assert!(!toggle.double_tap_toggle);

        let ptt = HotkeyConfig::from_settings(true, true, "Right Alt");
        assert_eq!(ptt.primary_vk, VK_RMENU);
        assert_eq!(ptt.mode, DictationMode::PushToTalk);
        assert!(ptt.double_tap_toggle);

        // The documented PTT default: Right Alt, double-tap enabled, name round-trip.
        let default_ptt = HotkeyConfig::from_settings(true, true, "right alt");
        assert_eq!(default_ptt.primary_vk, primary_vk_from_name("Right Alt"));
        assert_eq!(default_ptt.primary_vk, VK_RMENU);

        let f8 = HotkeyConfig::from_settings(true, false, "F8");
        assert_eq!(f8.primary_vk, VK_F8);
        assert_eq!(f8.mode, DictationMode::PushToTalk);
        assert!(!f8.double_tap_toggle);
    }

    #[test]
    fn test_double_tap_window_is_350_ms() {
        assert_eq!(DOUBLE_TAP_WINDOW_MS, 350);
    }

    #[test]
    fn test_is_injected_uses_llkhf_injected_flag() {
        assert!(!is_injected(0));
        assert!(!is_injected(LLKHF_EXTENDED));
        assert!(!is_injected(LLKHF_EXTENDED | LLKHF_ALTDOWN | LLKHF_UP));
        assert!(is_injected(LLKHF_INJECTED));
        assert!(is_injected(LLKHF_INJECTED | LLKHF_EXTENDED));
        assert!(is_injected(LLKHF_INJECTED | LLKHF_LOWER_IL_INJECTED));
    }
}

#[cfg(test)]
mod state_tests {
    use super::*;

    #[test]
    fn ctrl_win_tap_toggles_and_hold_stops_on_either_key_release() {
        let settings = molvi_core::Settings {
            selected_hotkey: "Ctrl+Win".into(),
            hotkey_hold_or_toggle: true,
            ..molvi_core::Settings::default()
        };
        let config = HotkeyConfig::settings(&settings);
        assert!(CTRL_WIN.matches(config.primary_vk, config.primary_modifiers));
        assert_eq!(config.mode, DictationMode::HoldOrToggle);
        for (first, second) in [
            (VK_LCONTROL, VK_LWIN),
            (VK_LWIN, VK_LCONTROL),
            (VK_RCONTROL, VK_LWIN),
            (VK_LWIN, VK_RCONTROL),
            (VK_LCONTROL, VK_RWIN),
            (VK_RWIN, VK_LCONTROL),
            (VK_RCONTROL, VK_RWIN),
            (VK_RWIN, VK_RCONTROL),
        ] {
            let (sender, _) = mpsc::unbounded_channel();
            let mut hook = HookState {
                config,
                sender,
                sessions: molvi_core::session::SessionCoordinator::default(),
                held: [false; 256],
                consumed: [false; 256],
                ctrl_win_active: false,
                swallow_escape: false,
            };
            let mut state = HotkeyState::new(config);
            let now: u32 = u32::MAX - 200;
            let mut event = |vk, down, ms| {
                let repeat = std::mem::replace(&mut hook.held[usize::from(vk)], down);
                let (event, swallow) =
                    hook.ctrl_win_event(vk, down, repeat, 0, now.wrapping_add(ms));
                (event.and_then(|event| state.action(event)), swallow)
            };
            let swallowed = matches!(second, VK_LWIN | VK_RWIN);
            assert_eq!(event(first, true, 0), (None, false));
            assert_eq!(
                event(second, true, 10),
                (Some(HotkeyAction::DictationStart), swallowed)
            );
            assert_eq!(event(second, true, 20), (None, swallowed));
            assert_eq!(event(second, false, 309), (None, swallowed));
            assert_eq!(event(first, false, 310), (None, false));
            assert_eq!(event(first, true, 320), (None, false));
            assert_eq!(
                event(second, true, 330),
                (Some(HotkeyAction::DictationStop), swallowed)
            );
            assert_eq!(event(second, false, 345), (None, swallowed));
            assert_eq!(event(first, false, 350), (None, false));
            assert_eq!(event(first, true, 355), (None, false));
            assert_eq!(
                event(second, true, 360),
                (Some(HotkeyAction::DictationStart), swallowed)
            );
            assert_eq!(
                event(first, false, 660),
                (Some(HotkeyAction::DictationStop), false)
            );
            assert_eq!(event(second, false, 670), (None, swallowed));
        }
    }

    #[test]
    fn ctrl_win_recovers_from_a_missed_release_without_accepting_other_held_keys() {
        assert_eq!(physical_key(VK_CONTROL, 0), VK_LCONTROL);
        assert_eq!(physical_key(VK_CONTROL, LLKHF_EXTENDED), VK_RCONTROL);
        let (sender, mut rx) = mpsc::unbounded_channel();
        let mut hook = HookState {
            config: HotkeyConfig::default(),
            sender,
            sessions: Default::default(),
            held: [false; 256],
            consumed: [false; 256],
            ctrl_win_active: false,
            swallow_escape: false,
        };
        hook.held[0x41] = true;
        hook.held[VK_LCONTROL as usize] = true;
        hook.reconcile_ctrl_win(VK_LWIN, 100, |key| key == VK_LCONTROL);
        hook.held[VK_LWIN as usize] = true;
        assert!(matches!(
            hook.ctrl_win_event(VK_LWIN, true, false, CTRL, 100).0,
            Some(HotkeyEvent::Press { .. })
        ));
        // A swallowed Win press is absent from the OS state during Ctrl repeat.
        hook.reconcile_ctrl_win(VK_LCONTROL, 200, |key| key == VK_LCONTROL);
        assert!(hook.ctrl_win_active);
        assert!(rx.try_recv().is_err());
        hook.reconcile_ctrl_win(VK_LCONTROL, 500, |_| false);
        assert!(matches!(rx.try_recv(), Ok(HotkeyEvent::Release(500))));
        assert!(!hook.held[VK_LCONTROL as usize]);
        assert!(!hook.consumed[VK_LWIN as usize]);
        hook.held[VK_LCONTROL as usize] = true;
        assert!(hook
            .ctrl_win_event(VK_LCONTROL, true, false, 0, 501)
            .0
            .is_none());
    }

    #[test]
    fn ctrl_win_requires_a_clean_press_and_only_releases_when_a_modifier_is_gone() {
        let (sender, _) = mpsc::unbounded_channel();
        let mut hook = HookState {
            config: HotkeyConfig::default(),
            sender,
            sessions: Default::default(),
            held: [false; 256],
            consumed: [false; 256],
            ctrl_win_active: false,
            swallow_escape: false,
        };
        let mut step = |vk, down| {
            let repeat = std::mem::replace(&mut hook.held[usize::from(vk)], down);
            if matches!(vk, VK_LCONTROL | VK_RCONTROL | VK_LWIN | VK_RWIN) {
                hook.ctrl_win_event(vk, down, repeat, 0, 100).0
            } else {
                None
            }
        };
        step(VK_LCONTROL, true);
        step(0x41, true);
        assert!(step(VK_LWIN, true).is_none());
        assert!(step(VK_LWIN, false).is_none());
        step(0x41, false);
        assert!(matches!(
            step(VK_LWIN, true),
            Some(HotkeyEvent::Press { .. })
        ));
        assert!(step(VK_RCONTROL, true).is_none());
        assert!(step(VK_LCONTROL, false).is_none());
        assert!(matches!(
            step(VK_RCONTROL, false),
            Some(HotkeyEvent::Release(_))
        ));
        assert!(step(VK_LWIN, false).is_none());
    }

    #[test]
    fn island_stop_cancel_and_rejected_starts_leave_no_stale_toggle() {
        let mut state = HotkeyState::new(HotkeyConfig {
            mode: DictationMode::HoldOrToggle,
            ..HotkeyConfig::default()
        });
        let now: u32 = u32::MAX - 200;
        let press = |ms| HotkeyEvent::Press {
            shift: false,
            ctrl: false,
            at: now.wrapping_add(ms),
        };
        let release = |ms| HotkeyEvent::Release(now.wrapping_add(ms));
        assert_eq!(
            state.handle(press(0), false),
            Some(HotkeyAction::DictationStart)
        );
        assert_eq!(state.handle(release(100), true), None);
        // The island confirmed the recording between presses.
        assert_eq!(
            state.handle(press(400), false),
            Some(HotkeyAction::DictationStart)
        );
        // An unsuccessful or rejected capture never latches the shortcut.
        assert_eq!(state.handle(release(500), false), None);
        // A recording opened by the island can be confirmed with the shortcut.
        assert_eq!(
            state.handle(press(600), true),
            Some(HotkeyAction::DictationStop)
        );
        assert_eq!(state.handle(release(700), false), None);
        assert_eq!(
            state.handle(press(800), false),
            Some(HotkeyAction::DictationStart)
        );
        assert_eq!(
            state.handle(HotkeyEvent::Action(HotkeyAction::CancelRecording), true),
            Some(HotkeyAction::CancelRecording)
        );
        assert_eq!(state.handle(release(1200), false), None);
        assert_eq!(
            state.handle(press(1400), false),
            Some(HotkeyAction::DictationStart)
        );
    }

    #[test]
    fn autorepeat_cannot_stop_toggle_recording() {
        let mut state = HotkeyState::new(HotkeyConfig {
            mode: DictationMode::Toggle,
            ..HotkeyConfig::default()
        });
        let now: u32 = u32::MAX - 200;
        assert_eq!(
            state.down(false, false, now),
            Some(HotkeyAction::DictationStart)
        );
        assert_eq!(state.down(false, false, now), None);
        assert_eq!(state.up(now), None);
        assert_eq!(
            state.down(false, false, now),
            Some(HotkeyAction::DictationStop)
        );
    }
    #[test]
    fn release_retains_original_action_and_reconfigure_stops_recording() {
        let mut state = HotkeyState::new(HotkeyConfig::default());
        assert_eq!(
            state.down(true, false, 100),
            Some(HotkeyAction::TranslateStart)
        );
        assert_eq!(state.up(100), Some(HotkeyAction::TranslateStop));
        state.down(false, true, 100);
        assert_eq!(
            state.configure(HotkeyConfig::default()),
            Some(HotkeyAction::AskAiStop)
        );
        assert!(!state.recording);
    }
}
