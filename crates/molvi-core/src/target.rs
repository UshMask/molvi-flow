//! Local-only identity of the insertion target. Titles and contents are never collected.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TargetWindow {
    window: usize,
    process: u32,
    // Distinguish native inputs in a single window. Some apps, including
    // browsers, can still reuse one HWND for multiple logical fields.
    focus: usize,
}

#[derive(Default)]
pub struct TargetHistory {
    last_external: TargetWindow,
}

impl TargetHistory {
    pub fn observe(&mut self, current: TargetWindow) -> TargetWindow {
        if current.is_external() {
            self.last_external = current;
        }
        if current.process == std::process::id() {
            self.last_external
        } else {
            current
        }
    }
}

impl TargetWindow {
    pub fn native_handle(self) -> usize {
        self.window
    }
    pub fn process_id(self) -> u32 {
        self.process
    }

    pub fn is_external(self) -> bool {
        self.window != 0 && self.process != 0 && self.process != std::process::id()
    }

    /// Only undo activation of our own UI. Never steal focus from another application.
    pub fn restore_from_own_ui(self) -> bool {
        if self.is_foreground() {
            return true;
        }
        if !self.is_external() || self.focus == 0 || Self::current().process != std::process::id() {
            return false;
        }
        #[cfg(target_os = "windows")]
        unsafe {
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                GetWindowThreadProcessId, IsWindow, SetForegroundWindow,
            };
            let hwnd = self.window as windows_sys::Win32::Foundation::HWND;
            let mut process = 0;
            GetWindowThreadProcessId(hwnd, &mut process);
            if IsWindow(hwnd) == 0 || process != self.process {
                return false;
            }
            SetForegroundWindow(hwnd);
        }
        self.is_foreground()
    }

    pub fn current() -> Self {
        #[cfg(target_os = "windows")]
        unsafe {
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId, GUITHREADINFO,
            };
            let window = GetForegroundWindow();
            let mut process = 0;
            let thread = GetWindowThreadProcessId(window, &mut process);
            let mut info: GUITHREADINFO = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<GUITHREADINFO>() as u32;
            // During an activation transition these handles can disagree.
            // Preserve the process for routing, but never guess an input target.
            let focus = if thread != 0
                && GetGUIThreadInfo(thread, &mut info) != 0
                && info.hwndActive == window
                && GetForegroundWindow() == window
            {
                info.hwndFocus as usize
            } else {
                0
            };
            Self {
                window: window as usize,
                process,
                focus,
            }
        }
        #[cfg(not(target_os = "windows"))]
        Self::default()
    }

    pub fn matches(self, other: Self) -> bool {
        self.window != 0 && self.process != 0 && self.focus != 0 && self == other
    }

    pub fn is_foreground(self) -> bool {
        self.matches(Self::current())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn own_controls_preserve_target_but_external_switch_replaces_it() {
        let mut history = TargetHistory::default();
        let own = TargetWindow {
            window: 1,
            process: std::process::id(),
            focus: 11,
        };
        let editor = TargetWindow {
            window: 2,
            process: std::process::id().wrapping_add(1),
            focus: 22,
        };
        let other = TargetWindow {
            window: 3,
            process: std::process::id().wrapping_add(2),
            focus: 33,
        };
        assert_eq!(history.observe(own), TargetWindow::default());
        assert_eq!(history.observe(editor), editor);
        assert_eq!(history.observe(own), editor);
        let next_field = TargetWindow {
            focus: 23,
            ..editor
        };
        assert_eq!(history.observe(next_field), next_field);
        assert!(!editor.matches(history.observe(own)));
        assert_eq!(history.observe(other), other);
        assert_eq!(history.observe(own), other);
        assert_eq!(
            history.observe(TargetWindow::default()),
            TargetWindow::default()
        );
    }
    #[test]
    fn target_identity_fails_closed() {
        let a = TargetWindow {
            window: 10,
            process: 20,
            focus: 30,
        };
        assert!(a.matches(a));
        assert!(!a.matches(TargetWindow { window: 11, ..a }));
        assert!(!a.matches(TargetWindow { process: 21, ..a }));
        assert!(!a.matches(TargetWindow { focus: 31, ..a }));
        let unknown = TargetWindow { focus: 0, ..a };
        assert!(!a.matches(unknown));
        assert!(!unknown.matches(unknown));
        assert!(!TargetWindow::default().matches(TargetWindow::default()));
    }
}
