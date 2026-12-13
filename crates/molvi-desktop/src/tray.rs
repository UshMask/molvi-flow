//! Native Windows System Tray integration with a context menu.
//!
//! The tray owns a hidden message-only window: Windows delivers the tray icon
//! events there, so the app can offer a restore path for the island (which the
//! user may hide from Settings), plus quick access to Settings/History and Quit.

#[cfg(target_os = "windows")]
pub use imp::{SystemTray, TrayCallbacks};

#[cfg(not(target_os = "windows"))]
pub use stub::{SystemTray, TrayCallbacks};

#[cfg(target_os = "windows")]
mod imp {
    use std::cell::{Cell, RefCell};
    use std::sync::Arc;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Shell::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    const WM_TRAY_CALLBACK: u32 = WM_USER + 1;
    const CMD_TOGGLE_ISLAND: usize = 1;
    const CMD_SETTINGS: usize = 2;
    const CMD_HISTORY: usize = 3;
    const CMD_QUIT: usize = 4;
    const TRAY_ICON_ID: u32 = 1001;
    const APP_ICON_RESOURCE_ID: usize = 1; // app-icon.rc

    /// Actions the tray menu can trigger. They run on the main (Slint) thread.
    pub struct TrayCallbacks {
        pub toggle_island: Arc<dyn Fn()>,
        pub open_settings: Arc<dyn Fn()>,
        pub open_history: Arc<dyn Fn()>,
        pub quit: Arc<dyn Fn()>,
    }

    thread_local! {
        static CALLBACKS: RefCell<Option<TrayCallbacks>> = const { RefCell::new(None) };
    }

    fn dispatch(action: fn(&TrayCallbacks) -> Arc<dyn Fn()>) {
        let callback = CALLBACKS.with(|cell| {
            cell.borrow()
                .as_ref()
                .map(|callbacks| Arc::clone(&action(callbacks)))
        });
        if let Some(callback) = callback {
            callback();
        }
    }

    fn toggle_island_cb(callbacks: &TrayCallbacks) -> Arc<dyn Fn()> {
        Arc::clone(&callbacks.toggle_island)
    }
    fn open_settings_cb(callbacks: &TrayCallbacks) -> Arc<dyn Fn()> {
        Arc::clone(&callbacks.open_settings)
    }
    fn open_history_cb(callbacks: &TrayCallbacks) -> Arc<dyn Fn()> {
        Arc::clone(&callbacks.open_history)
    }
    fn quit_cb(callbacks: &TrayCallbacks) -> Arc<dyn Fn()> {
        Arc::clone(&callbacks.quit)
    }

    unsafe extern "system" fn tray_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_TRAY_CALLBACK => {
                let event = (lparam & 0xFFFF) as u32;
                match event {
                    WM_LBUTTONUP => dispatch(toggle_island_cb),
                    WM_RBUTTONUP => show_context_menu(hwnd),
                    _ => {}
                }
                0
            }
            WM_COMMAND => {
                let command = wparam & 0xFFFF;
                match command {
                    CMD_TOGGLE_ISLAND => dispatch(toggle_island_cb),
                    CMD_SETTINGS => dispatch(open_settings_cb),
                    CMD_HISTORY => dispatch(open_history_cb),
                    CMD_QUIT => dispatch(quit_cb),
                    _ => {}
                }
                0
            }
            WM_DESTROY => 0,
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }

    unsafe fn show_context_menu(hwnd: HWND) {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        let toggle = wide("Показать / скрыть островок");
        AppendMenuW(menu, MF_STRING, CMD_TOGGLE_ISLAND, toggle.as_ptr());
        let settings = wide("Настройки");
        AppendMenuW(menu, MF_STRING, CMD_SETTINGS, settings.as_ptr());
        let history = wide("История диктовок");
        AppendMenuW(menu, MF_STRING, CMD_HISTORY, history.as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        let quit = wide("Выход");
        AppendMenuW(menu, MF_STRING, CMD_QUIT, quit.as_ptr());

        let mut point: POINT = std::mem::zeroed();
        GetCursorPos(&mut point);
        // Required for the menu to dismiss correctly when clicking elsewhere.
        SetForegroundWindow(hwnd);
        let command = TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
            point.x,
            point.y,
            0,
            hwnd,
            std::ptr::null(),
        ) as usize;
        DestroyMenu(menu);
        PostMessageW(hwnd, WM_NULL, 0, 0);

        match command {
            CMD_TOGGLE_ISLAND => dispatch(toggle_island_cb),
            CMD_SETTINGS => dispatch(open_settings_cb),
            CMD_HISTORY => dispatch(open_history_cb),
            CMD_QUIT => dispatch(quit_cb),
            _ => {}
        }
    }

    fn build_notify_data(hwnd: HWND, icon: HICON) -> NOTIFYICONDATAW {
        unsafe {
            let mut data: NOTIFYICONDATAW = std::mem::zeroed();
            data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
            data.hWnd = hwnd;
            data.uID = TRAY_ICON_ID;
            data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
            data.uCallbackMessage = WM_TRAY_CALLBACK;
            data.hIcon = icon;
            let tip = wide("Molviflow — голосовой ввод и перевод");
            let copy_len = tip.len().min(data.szTip.len());
            data.szTip[..copy_len].copy_from_slice(&tip[..copy_len]);
            data
        }
    }

    /// Owns the hidden message window and the notification icon.
    pub struct SystemTray {
        hwnd: HWND,
        icon: HICON,
        installed: Cell<bool>,
    }

    impl SystemTray {
        pub fn new() -> Self {
            unsafe {
                let instance = GetModuleHandleW(std::ptr::null());
                // LR_SHARED keeps the executable resource alive for the process lifetime.
                let icon = LoadImageW(
                    instance,
                    APP_ICON_RESOURCE_ID as *const u16,
                    IMAGE_ICON,
                    GetSystemMetrics(SM_CXSMICON),
                    GetSystemMetrics(SM_CYSMICON),
                    LR_SHARED,
                );
                if icon.is_null() {
                    tracing::warn!("Failed to load the embedded Molvi Flow icon");
                }
                let class_name = wide("MolviflowTrayWindow");
                let mut window_class: WNDCLASSW = std::mem::zeroed();
                window_class.lpfnWndProc = Some(tray_wnd_proc);
                window_class.hInstance = instance;
                window_class.lpszClassName = class_name.as_ptr();
                RegisterClassW(&window_class);

                let hwnd = CreateWindowExW(
                    0,
                    class_name.as_ptr(),
                    std::ptr::null(),
                    0,
                    0,
                    0,
                    0,
                    0,
                    HWND_MESSAGE,
                    std::ptr::null_mut(),
                    instance,
                    std::ptr::null(),
                );
                if hwnd.is_null() {
                    tracing::warn!("Failed to create the tray message window");
                }
                Self {
                    hwnd,
                    icon,
                    installed: Cell::new(false),
                }
            }
        }

        pub fn set_callbacks(&self, callbacks: TrayCallbacks) {
            CALLBACKS.with(|cell| *cell.borrow_mut() = Some(callbacks));
        }

        /// Registers the notification icon (call once the app is up).
        pub fn install(&self) {
            if self.hwnd.is_null() || self.installed.get() {
                return;
            }
            let data = build_notify_data(self.hwnd, self.icon);
            let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &data) };
            self.installed.set(ok != 0);
            if self.installed.get() {
                tracing::info!("System tray icon registered (with context menu)");
            } else {
                tracing::warn!("Shell_NotifyIconW(NIM_ADD) failed");
            }
        }
    }

    impl Drop for SystemTray {
        fn drop(&mut self) {
            if self.hwnd.is_null() {
                return;
            }
            if self.installed.get() {
                let data = build_notify_data(self.hwnd, self.icon);
                unsafe {
                    Shell_NotifyIconW(NIM_DELETE, &data);
                    DestroyWindow(self.hwnd);
                }
            }
        }
    }
}

#[cfg(not(target_os = "windows"))]
mod stub {
    use std::sync::Arc;

    pub struct TrayCallbacks {
        pub toggle_island: Arc<dyn Fn()>,
        pub open_settings: Arc<dyn Fn()>,
        pub open_history: Arc<dyn Fn()>,
        pub quit: Arc<dyn Fn()>,
    }

    pub struct SystemTray;

    impl SystemTray {
        pub fn new() -> Self {
            Self
        }
        pub fn set_callbacks(&self, _callbacks: TrayCallbacks) {}
        pub fn install(&self) {}
    }
}
