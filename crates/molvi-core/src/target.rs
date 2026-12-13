//! Local-only identity of the insertion target. Titles and contents are never collected.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TargetWindow {
    window: usize,
    process: u32,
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
        if !self.is_external() || Self::current().process != std::process::id() {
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
                GetForegroundWindow, GetWindowThreadProcessId,
            };
            let window = GetForegroundWindow();
            let mut process = 0;
            GetWindowThreadProcessId(window, &mut process);
            Self {
                window: window as usize,
                process,
            }
        }
        #[cfg(not(target_os = "windows"))]
        Self::default()
    }

    pub fn matches(self, other: Self) -> bool {
        self.window != 0 && self.process != 0 && self == other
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
        };
        let editor = TargetWindow {
            window: 2,
            process: std::process::id().wrapping_add(1),
        };
        let other = TargetWindow {
            window: 3,
            process: std::process::id().wrapping_add(2),
        };
        assert_eq!(history.observe(own), TargetWindow::default());
        assert_eq!(history.observe(editor), editor);
        assert_eq!(history.observe(own), editor);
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
        };
        assert!(a.matches(a));
        assert!(!a.matches(TargetWindow {
            window: 11,
            process: 20
        }));
        assert!(!a.matches(TargetWindow {
            window: 10,
            process: 21
        }));
        assert!(!TargetWindow::default().matches(TargetWindow::default()));
    }
}
