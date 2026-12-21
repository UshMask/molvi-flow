//! Floating island runtime for Windows.
//!
//! Ports the behaviour of the old Voica overlay onto the current simple capsule:
//! * live dragging with mouse capture (no system modal move loop),
//! * a 90° rotation around the microphone when the island approaches a side
//!   edge — the microphone centre (the "pivot") stays under the cursor,
//! * clamping to the monitor work area and corner placement,
//! * automatic edge docking: pushing the island flush against an edge turns it
//!   into a protruding tab that hides and slides out again on hover.
//!
//! All geometry maths is pure and unit-tested; the Win32 part only feeds it
//! screen coordinates and applies the resulting window rectangles.

use molvi_core::{HistoryStore, Settings};
use slint::{ComponentHandle, Weak};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::IslandWindow;

/// Docking edge codes stored in the settings database.
pub const EDGE_NONE: i32 = 0;
pub const EDGE_LEFT: i32 = 1;
pub const EDGE_RIGHT: i32 = 2;
pub const EDGE_TOP: i32 = 3;
pub const EDGE_BOTTOM: i32 = 4;

/// How close to a side edge the capsule has to get before it turns 90°.
const ROTATE_REACH: i32 = 40;
/// "Прижатие вплотную": distance in px that counts as touching the edge.
const DOCK_FLUSH: i32 = 2;
/// Magnetic snap distance: the capsule sticks to an edge/corner this early.
const SNAP_DISTANCE: i32 = 26;
/// Dragging the pointer into this margin of a work-area edge pushes the capsule
/// flush against that edge (so it can dock even when the grab point is off-centre).
const CURSOR_EDGE_PUSH: i32 = 14;
/// Delay before a docked island hides itself again after the pointer left it.
const DOCK_COLLAPSE_DELAY: Duration = Duration::from_millis(650);

const TAB_LONG: i32 = 64;
const TAB_THIN: i32 = 14;

const ISLAND_TITLE: &str = "Molviflow Island";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PointI {
    pub x: i32,
    pub y: i32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RectI {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl RectI {
    pub fn width(self) -> i32 {
        self.right - self.left
    }

    pub fn height(self) -> i32 {
        self.bottom - self.top
    }
}

/// Size of the horizontal capsule (idle / recording / processing), scaled by the
/// island scale factor (island_scale / 100).
pub fn horizontal_size(listening: bool, processing: bool, scale: f32) -> (i32, i32) {
    let width = if listening {
        236.0
    } else if processing {
        252.0
    } else {
        208.0
    };
    (
        (width * scale).round() as i32,
        (38.0 * scale).round().max(1.0) as i32,
    )
}

/// Size of the vertical capsule (rotated 90° around the microphone).
pub fn vertical_size(listening: bool, processing: bool, scale: f32) -> (i32, i32) {
    let (width, height) = horizontal_size(listening, processing, scale);
    (height, width)
}

/// The island turns vertical as soon as the horizontal capsule gets close to
/// the left or right work-area edge — but only if the vertical capsule fits.
pub fn decide_vertical(
    pivot: PointI,
    work: RectI,
    horizontal: (i32, i32),
    vertical: (i32, i32),
) -> bool {
    let (width, _) = horizontal;
    let (_, vertical_height) = vertical;
    let half_width = width / 2;
    let near_left = pivot.x - work.left < half_width + ROTATE_REACH;
    let near_right = work.right - pivot.x < half_width + ROTATE_REACH;
    let vertical_fits =
        pivot.y - work.top >= vertical_height / 2 && work.bottom - pivot.y >= vertical_height / 2;
    (near_left || near_right) && vertical_fits
}

/// Keeps the capsule fully inside the work area, never moving further than the
/// capsule allows (if the capsule is bigger than the area it gets centred).
pub fn clamp_pivot(pivot: PointI, work: RectI, size: (i32, i32)) -> PointI {
    let (width, height) = size;
    let min_x = work.left + width / 2;
    let max_x = work.right - width / 2;
    let min_y = work.top + height / 2;
    let max_y = work.bottom - height / 2;
    let x = if min_x > max_x {
        (work.left + work.right) / 2
    } else {
        pivot.x.clamp(min_x, max_x)
    };
    let y = if min_y > max_y {
        (work.top + work.bottom) / 2
    } else {
        pivot.y.clamp(min_y, max_y)
    };
    PointI { x, y }
}

/// Magnetically pulls the capsule to screen edges and corners, so that pushing
/// it "into" the border always ends with the window exactly flush (and can dock).
pub fn snap_pivot(pivot: PointI, work: RectI, size: (i32, i32), snap: i32) -> PointI {
    let (width, height) = size;
    let mut x = pivot.x;
    let mut y = pivot.y;
    if pivot.x - work.left - width / 2 <= snap {
        x = work.left + width / 2;
    }
    if work.right - (pivot.x + width / 2) <= snap {
        x = work.right - width / 2;
    }
    if pivot.y - work.top - height / 2 <= snap {
        y = work.top + height / 2;
    }
    if work.bottom - (pivot.y + height / 2) <= snap {
        y = work.bottom - height / 2;
    }
    PointI { x, y }
}

/// Pointer-driven edge push: when the cursor reaches the screen border the capsule
/// is pushed flush against that border. This is what makes "прижал вплотную"
/// work no matter where on the capsule the drag started.
pub fn push_pivot_to_edges(
    pivot: PointI,
    cursor: PointI,
    work: RectI,
    size: (i32, i32),
    margin: i32,
) -> PointI {
    let (width, height) = size;
    let mut result = pivot;
    if cursor.x <= work.left + margin {
        result.x = work.left + width / 2;
    }
    if cursor.x >= work.right - margin {
        result.x = work.right - width / 2;
    }
    if cursor.y <= work.top + margin {
        result.y = work.top + height / 2;
    }
    if cursor.y >= work.bottom - margin {
        result.y = work.bottom - height / 2;
    }
    result
}

/// Top-left corner that puts the capsule on the pivot (microphone is the centre).
pub fn floating_position(pivot: PointI, size: (i32, i32)) -> PointI {
    PointI {
        x: pivot.x - size.0 / 2,
        y: pivot.y - size.1 / 2,
    }
}

/// Which edge (if any) the capsule is pressed flush against.
pub fn dock_edge_at(
    pivot: PointI,
    work: RectI,
    size: (i32, i32),
    tolerance: i32,
    vertical: bool,
) -> i32 {
    let position = floating_position(pivot, size);
    let (width, height) = size;
    // Side edges first: those are the ones the capsule rotates along.
    if position.x <= work.left + tolerance && vertical {
        return EDGE_LEFT;
    }
    if position.x + width >= work.right - tolerance && vertical {
        return EDGE_RIGHT;
    }
    if position.y <= work.top + tolerance {
        return EDGE_TOP;
    }
    if position.y + height >= work.bottom - tolerance {
        return EDGE_BOTTOM;
    }
    EDGE_NONE
}

/// Size of a docked island: a small tab when hidden, a full capsule when shown.
#[allow(dead_code)]
pub fn docked_size(
    edge: i32,
    expanded: bool,
    scale: f32,
    horizontal: (i32, i32),
    vertical: (i32, i32),
) -> (i32, i32) {
    let vertical_edge = matches!(edge, EDGE_LEFT | EDGE_RIGHT);
    if !expanded {
        let thin = ((TAB_THIN as f32) * scale).round().max(6.0) as i32;
        let long = ((TAB_LONG as f32) * scale).round().max(24.0) as i32;
        return if vertical_edge {
            (thin, long)
        } else {
            (long, thin)
        };
    }
    let shoulders = (24.0 * scale).round() as i32;
    let depth = (4.0 * scale).round() as i32;
    if vertical_edge {
        (vertical.0 + depth, vertical.1 + shoulders)
    } else {
        (horizontal.0 + shoulders, horizontal.1 + depth)
    }
}

/// Top-left corner for a docked island: flush against the edge, centred on the
/// pivot along the edge itself.
pub fn docked_position(edge: i32, work: RectI, size: (i32, i32), pivot: PointI) -> PointI {
    let (width, height) = size;
    match edge {
        EDGE_LEFT => PointI {
            x: work.left,
            y: (pivot.y - height / 2).clamp(work.top, work.bottom - height),
        },
        EDGE_RIGHT => PointI {
            x: work.right - width,
            y: (pivot.y - height / 2).clamp(work.top, work.bottom - height),
        },
        EDGE_TOP => PointI {
            x: (pivot.x - width / 2).clamp(work.left, work.right - width),
            y: work.top,
        },
        EDGE_BOTTOM => PointI {
            x: (pivot.x - width / 2).clamp(work.left, work.right - width),
            y: work.bottom - height,
        },
        _ => floating_position(pivot, size),
    }
}

pub fn is_dock_edge(edge: i32) -> bool {
    matches!(edge, EDGE_LEFT | EDGE_RIGHT | EDGE_TOP | EDGE_BOTTOM)
}

/// Applies the island appearance settings (scale / theme / opacity) plus the
/// "show island" toggle to the Slint window and the geometry controller.
pub fn apply_settings(
    window: &Weak<IslandWindow>,
    settings: &Settings,
    controller: &Rc<RefCell<IslandController>>,
) {
    controller
        .borrow_mut()
        .set_scale(settings.island_scale as f32);
    if let Some(w) = window.upgrade() {
        let styles: Vec<_> = settings
            .dictation_styles
            .iter()
            .filter(|s| s.pinned)
            .collect();
        let compact = settings.compact_island && styles.is_empty();
        controller.borrow_mut().slot_delta = if compact {
            -1
        } else {
            styles.len().saturating_sub(1) as i32
        };
        w.set_compact_island(settings.compact_island);
        w.set_tools_open(false);
        w.set_style_slot(0);
        let options = w.get_style_options();
        let buttons: Vec<_> = styles
            .iter()
            .map(|s| crate::StyleButton {
                name: s.name.as_str().into(),
                badge: s.badge.as_str().into(),
                icon: crate::styles::icon(&options, &s.icon),
            })
            .collect();
        w.set_style_buttons(slint::ModelRc::from(buttons.as_slice()));
        w.set_history_enabled(settings.history_enabled);
        w.set_open_on_hover(settings.history_hover);
        w.set_ui_scale(settings.island_scale as f32 / 100.0);
        w.set_ui_light(island_is_light(settings.island_theme));
        w.set_ui_opacity(settings.island_opacity as f32);
        w.set_auto_collapse(settings.collapse_island);
        w.set_is_pinned(settings.pin_island);
        set_visible(&w, settings.show_island);
    }
}

pub fn set_visible(window: &IslandWindow, visible: bool) {
    let visible = session_visible(
        visible,
        window.get_is_pinned(),
        window.get_is_preparing(),
        window.get_is_listening(),
        window.get_is_processing(),
        window.get_is_done(),
    );
    if window.window().is_visible() == visible {
        return;
    }
    let result = if visible {
        window.show()
    } else {
        window.hide()
    };
    if let Err(err) = result {
        tracing::warn!("Could not change island visibility: {err}");
    }
    #[cfg(target_os = "windows")]
    if visible {
        crate::make_overlay_nonactivating(win::find_island_hwnd(ISLAND_TITLE) as _, 0);
    }
}

/// A hidden idle island is still needed as the anchor and cancel/stop control
/// during a session. The user's resting visibility preference is not persisted over.
pub fn session_visible(
    preferred: bool,
    pinned: bool,
    preparing: bool,
    recording: bool,
    processing: bool,
    done: bool,
) -> bool {
    preferred || pinned || preparing || recording || processing || done
}

/// Place a bubble beside its actual anchor in physical pixels. Prefer above a
/// horizontal island, inward beside a vertical one, and never cover the island
/// when another side fits. Work-area coordinates may be negative (extra monitors).
pub fn preview_position(anchor: RectI, work: RectI, size: (i32, i32), gap: i32) -> PointI {
    let (width, height) = size;
    let above = PointI {
        x: (anchor.left + anchor.right - width) / 2,
        y: anchor.top - height - gap,
    };
    let below = PointI {
        x: above.x,
        y: anchor.bottom + gap,
    };
    let right = PointI {
        x: anchor.right + gap,
        y: (anchor.top + anchor.bottom - height) / 2,
    };
    let left = PointI {
        x: anchor.left - width - gap,
        y: right.y,
    };
    let candidates = if anchor.height() > anchor.width() {
        [right, left, above, below]
    } else {
        [above, below, right, left]
    };
    // Clamp only the orthogonal axis when looking for a side that fits.
    for (index, candidate) in candidates.iter().enumerate() {
        let side = if anchor.height() > anchor.width() {
            index < 2
        } else {
            index >= 2
        };
        if (side && candidate.x >= work.left && candidate.x + width <= work.right)
            || (!side && candidate.y >= work.top && candidate.y + height <= work.bottom)
        {
            return PointI {
                x: candidate
                    .x
                    .clamp(work.left, (work.right - width).max(work.left)),
                y: candidate
                    .y
                    .clamp(work.top, (work.bottom - height).max(work.top)),
            };
        }
    }
    PointI {
        x: above
            .x
            .clamp(work.left, (work.right - width).max(work.left)),
        y: above
            .y
            .clamp(work.top, (work.bottom - height).max(work.top)),
    }
}

/// Maps `island_theme` (0 = follow Windows, 1 = dark, 2 = light) to a light flag.
pub fn island_is_light(theme: u8) -> bool {
    match theme {
        2 => true,
        1 => false,
        _ => system_uses_light_theme(),
    }
}

#[cfg(target_os = "windows")]
fn system_uses_light_theme() -> bool {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    let sub_key: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize\0"
        .encode_utf16()
        .collect();
    let value_name: Vec<u16> = "AppsUseLightTheme\0".encode_utf16().collect();
    let mut value: u32 = 1;
    let mut size: u32 = std::mem::size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            sub_key.as_ptr(),
            value_name.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            &mut value as *mut u32 as *mut _,
            &mut size,
        )
    };
    status == 0 && value != 0
}

#[cfg(not(target_os = "windows"))]
fn system_uses_light_theme() -> bool {
    false
}

// ---------------------------------------------------------------------------
// Win32 layer
// ---------------------------------------------------------------------------

#[cfg(target_os = "windows")]
pub(crate) mod win {
    use super::{PointI, RectI};
    use windows_sys::Win32::Foundation::{POINT, RECT};
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, ReleaseCapture, SetCapture, VK_LBUTTON,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowRect, SetWindowPos, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
    };

    pub fn find_island_hwnd(title: &str) -> isize {
        crate::find_hwnd_by_title(title) as isize
    }

    pub fn cursor() -> PointI {
        use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;
        let mut point: POINT = unsafe { std::mem::zeroed() };
        unsafe { GetCursorPos(&mut point) };
        PointI {
            x: point.x,
            y: point.y,
        }
    }

    pub fn left_button_down() -> bool {
        unsafe { (GetAsyncKeyState(VK_LBUTTON as i32) as u16 & 0x8000) != 0 }
    }

    pub fn window_rect(hwnd: isize) -> Option<RectI> {
        let mut rect: RECT = unsafe { std::mem::zeroed() };
        let ok = unsafe { GetWindowRect(hwnd as _, &mut rect) };
        if ok == 0 {
            return None;
        }
        Some(RectI {
            left: rect.left,
            top: rect.top,
            right: rect.right,
            bottom: rect.bottom,
        })
    }

    pub fn work_area_at(point: PointI) -> Option<RectI> {
        let raw = POINT {
            x: point.x,
            y: point.y,
        };
        let monitor = unsafe { MonitorFromPoint(raw, MONITOR_DEFAULTTONEAREST) };
        if monitor.is_null() {
            return None;
        }
        let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
            return None;
        }
        let work = info.rcWork;
        Some(RectI {
            left: work.left,
            top: work.top,
            right: work.right,
            bottom: work.bottom,
        })
    }

    // Winit submits a size change before the next positioning timer. Anchor
    // that same native transaction so no intermediate frame drifts off-edge.
    pub fn anchor_resize(hwnd: isize, edge: i32) {
        use windows_sys::Win32::UI::Shell::{RemoveWindowSubclass, SetWindowSubclass};
        unsafe {
            if edge == super::EDGE_NONE {
                RemoveWindowSubclass(hwnd as _, Some(align_resize), 1);
            } else {
                SetWindowSubclass(hwnd as _, Some(align_resize), 1, edge as usize);
            }
        }
    }

    unsafe extern "system" fn align_resize(
        hwnd: windows_sys::Win32::Foundation::HWND,
        msg: u32,
        wp: usize,
        lp: isize,
        _: usize,
        edge: usize,
    ) -> isize {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SWP_NOMOVE, WINDOWPOS, WM_WINDOWPOSCHANGING,
        };
        if msg == WM_WINDOWPOSCHANGING && lp != 0 {
            let change = unsafe { &mut *(lp as *mut WINDOWPOS) };
            if change.flags & SWP_NOSIZE == 0 && change.cx > 0 && change.cy > 0 {
                if let Some(old) = window_rect(hwnd as _) {
                    let pivot = PointI {
                        x: old.left + old.width() / 2,
                        y: old.top + old.height() / 2,
                    };
                    if let Some(work) = work_area_at(pivot) {
                        if change.cx <= work.width() && change.cy <= work.height() {
                            let pos = super::docked_position(
                                edge as i32,
                                work,
                                (change.cx, change.cy),
                                pivot,
                            );
                            change.x = pos.x;
                            change.y = pos.y;
                            change.flags &= !SWP_NOMOVE;
                        }
                    }
                }
            }
        }
        unsafe { windows_sys::Win32::UI::Shell::DefSubclassProc(hwnd, msg, wp, lp) }
    }

    pub fn move_window(hwnd: isize, position: PointI) {
        if let Some(rect) = window_rect(hwnd) {
            if rect.left == position.x && rect.top == position.y {
                return;
            }
        }
        unsafe {
            SetWindowPos(
                hwnd as _,
                std::ptr::null_mut(),
                position.x,
                position.y,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    pub fn capture_mouse(hwnd: isize) {
        unsafe {
            SetCapture(hwnd as _);
        }
    }

    pub fn release_mouse() {
        unsafe {
            ReleaseCapture();
        }
    }
}

/// Default resting place: bottom centre of the primary monitor work area.
fn default_pivot() -> PointI {
    #[cfg(target_os = "windows")]
    {
        if let Some(work) = win::work_area_at(PointI { x: 0, y: 0 }) {
            return PointI {
                x: (work.left + work.right) / 2,
                y: work.bottom - 60,
            };
        }
    }
    PointI { x: 200, y: 200 }
}

// ---------------------------------------------------------------------------
// Runtime controller
// ---------------------------------------------------------------------------

/// HWND of the island window (0 while it does not exist yet).
#[cfg(target_os = "windows")]
pub fn island_hwnd() -> isize {
    win::find_island_hwnd(ISLAND_TITLE)
}

pub struct IslandController {
    slot_delta: i32,
    scale: f32,
    pivot: PointI,
    vertical: bool,
    dock: i32,
    expanded: bool,
    dragging: bool,
    grab: PointI,
    collapse_at: Option<Instant>,
    booted: bool,
}

impl Default for IslandController {
    fn default() -> Self {
        Self {
            slot_delta: 0,
            scale: 1.0,
            pivot: PointI::default(),
            vertical: false,
            dock: EDGE_NONE,
            expanded: false,
            dragging: false,
            grab: PointI::default(),
            collapse_at: None,
            booted: false,
        }
    }
}

impl IslandController {
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the island scale from the settings (75..200 %).
    pub fn set_scale(&mut self, scale_percent: f32) {
        self.scale = (scale_percent / 100.0).clamp(0.5, 3.0);
    }

    fn horizontal(&self, listening: bool, processing: bool) -> (i32, i32) {
        let (width, height) = horizontal_size(listening, processing, self.scale);
        (width + self.extra_length(listening, processing), height)
    }

    fn extra_length(&self, listening: bool, processing: bool) -> i32 {
        if listening || processing {
            0
        } else {
            // Round once, just as Slint does for the entire capsule.
            ((208.0 + 32.0 * self.slot_delta as f32) * self.scale).round() as i32
                - horizontal_size(false, false, self.scale).0
        }
    }

    fn vertical(&self, listening: bool, processing: bool) -> (i32, i32) {
        let (width, height) = vertical_size(listening, processing, self.scale);
        (width, height + self.extra_length(listening, processing))
    }

    fn settings_pivot_boot(&self, store: &Arc<HistoryStore>) -> (PointI, bool) {
        let read = |key: &str| store.get_setting(key).ok().flatten();
        let x = read("island_x").and_then(|v| v.parse::<i32>().ok());
        let y = read("island_y").and_then(|v| v.parse::<i32>().ok());
        let vertical = read("island_vertical").as_deref() == Some("1");
        let pivot_mode = read("island_pivot").as_deref() == Some("1");

        let (mut pivot, mut vertical) = match (x, y) {
            (Some(x), Some(y)) => {
                if pivot_mode {
                    (PointI { x, y }, vertical)
                } else {
                    // Legacy format: top-left corner of the reference capsule.
                    let size = if vertical {
                        self.vertical(false, false)
                    } else {
                        self.horizontal(false, false)
                    };
                    (
                        PointI {
                            x: x + size.0 / 2,
                            y: y + size.1 / 2,
                        },
                        vertical,
                    )
                }
            }
            _ => (default_pivot(), vertical),
        };

        // A monitor can disappear or change resolution between runs: keep the
        // pivot on an existing work area.
        #[cfg(target_os = "windows")]
        {
            use windows_sys::Win32::Foundation::{POINT, RECT};
            use windows_sys::Win32::Graphics::Gdi::{
                GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
            };
            let fallback = {
                let raw = POINT {
                    x: pivot.x,
                    y: pivot.y,
                };
                let monitor = unsafe { MonitorFromPoint(raw, MONITOR_DEFAULTTONEAREST) };
                let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
                info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
                if monitor.is_null() || unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
                    None
                } else {
                    let work: RECT = info.rcWork;
                    Some(RectI {
                        left: work.left,
                        top: work.top,
                        right: work.right,
                        bottom: work.bottom,
                    })
                }
            };
            if let Some(work) = fallback {
                let size = if vertical {
                    self.vertical(false, false)
                } else {
                    self.horizontal(false, false)
                };
                let clamped = clamp_pivot(pivot, work, size);
                pivot = clamped;
                vertical = vertical
                    && decide_vertical(
                        pivot,
                        work,
                        self.horizontal(false, false),
                        self.vertical(false, false),
                    );
            }
        }

        (pivot, vertical)
    }

    /// Reads the persisted state, applies it to the Slint window and places the
    /// window on screen. Safe to call more than once (the HWND may not exist on
    /// the very first timer tick).
    pub fn boot(&mut self, window: &Weak<IslandWindow>, store: &Arc<HistoryStore>) {
        #[cfg(target_os = "windows")]
        {
            let hwnd = win::find_island_hwnd(ISLAND_TITLE);
            if hwnd == 0 {
                return;
            }
            crate::make_overlay_nonactivating(hwnd as _, 0);
            let (pivot, vertical) = self.settings_pivot_boot(store);
            self.pivot = pivot;
            let dock = store
                .get_setting("island_dock")
                .ok()
                .flatten()
                .and_then(|v| v.parse::<i32>().ok())
                .unwrap_or(EDGE_NONE);
            self.dock = if is_dock_edge(dock) { dock } else { EDGE_NONE };
            self.expanded = false;
            self.vertical = if self.dock != EDGE_NONE {
                matches!(self.dock, EDGE_LEFT | EDGE_RIGHT)
            } else {
                vertical
            };

            if let Some(w) = window.upgrade() {
                win::anchor_resize(hwnd, self.dock);
                self.expanded =
                    self.dock != EDGE_NONE && (w.get_is_pinned() || !w.get_auto_collapse());
                w.set_is_vertical(self.vertical);
                w.set_dock_edge(self.dock);
                w.set_dock_expanded(self.expanded);
            }
            self.place();
            self.persist(store);
            self.booted = true;
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (window, store);
        }
    }

    /// Called by the island UI when the user starts dragging the capsule.
    pub fn start_drag(
        &mut self,
        window: &Weak<IslandWindow>,
        store: &Arc<HistoryStore>,
        dx: f32,
        dy: f32,
    ) {
        #[cfg(target_os = "windows")]
        {
            if !self.booted {
                self.boot(window, store);
            }
            if !self.booted {
                return;
            }
            let Some(w) = window.upgrade() else { return };
            let dpi = w.window().scale_factor();
            let hwnd = win::find_island_hwnd(ISLAND_TITLE);
            let rect = match win::window_rect(hwnd) {
                Some(rect) => rect,
                None => return,
            };
            let cursor = win::cursor();
            let center = PointI {
                x: (rect.left + rect.right) / 2,
                y: (rect.top + rect.bottom) / 2,
            };
            self.pivot = center;
            // The UI already crossed its click threshold. Keep the original
            // grab point, including motion before the first timer tick.
            self.grab = PointI {
                x: cursor.x - center.x - (dx * dpi).round() as i32,
                y: cursor.y - center.y - (dy * dpi).round() as i32,
            };
            if self.dock != EDGE_NONE {
                self.dock = EDGE_NONE;
                self.expanded = false;
                win::anchor_resize(hwnd, EDGE_NONE);
                w.set_dock_edge(EDGE_NONE);
                w.set_dock_expanded(false);
            }
            self.dragging = true;
            self.collapse_at = None;
            win::capture_mouse(hwnd);
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (window, store, dx, dy);
        }
    }

    /// Called by the protruding tab when it is clicked.
    pub fn expand_dock(&mut self, window: &Weak<IslandWindow>) {
        if self.dock == EDGE_NONE || self.expanded {
            return;
        }
        self.expanded = true;
        self.collapse_at = None;
        if let Some(w) = window.upgrade() {
            w.set_dock_expanded(true);
        }
    }

    /// Main-thread tick: dragged pulsing, dock anchoring and hover collapse.
    pub fn tick(&mut self, window: &Weak<IslandWindow>, store: &Arc<HistoryStore>) {
        #[cfg(target_os = "windows")]
        {
            if !self.booted {
                self.boot(window, store);
                if !self.booted {
                    return;
                }
            }
            let hwnd = win::find_island_hwnd(ISLAND_TITLE);
            if hwnd == 0 {
                self.booted = false;
                return;
            }

            let cursor = win::cursor();
            let (listening, processing, pinned) = match window.upgrade() {
                Some(w) => (
                    w.get_is_listening() || w.get_is_preparing(),
                    w.get_is_processing(),
                    w.get_is_pinned()
                        || w.get_is_done()
                        || w.get_history_open()
                        || !w.get_auto_collapse(),
                ),
                None => return,
            };

            if self.dragging {
                // A short drag can finish between two ticks.
                self.drag_to(window, cursor, listening, processing);
                if !win::left_button_down() {
                    self.finish_drag(window, store, listening, processing);
                }
                return;
            }

            if self.dock != EDGE_NONE {
                self.docked_tick(hwnd, window, cursor, pinned || listening || processing);
            } else {
                // Re-centre every tick: Slint animates the window size on its own,
                // so settling here keeps the rotation exactly around the microphone.
                self.place_window(hwnd);
            }
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (window, store);
        }
    }

    #[cfg(target_os = "windows")]
    fn drag_to(
        &mut self,
        window: &Weak<IslandWindow>,
        cursor: PointI,
        listening: bool,
        processing: bool,
    ) {
        let desired = PointI {
            x: cursor.x - self.grab.x,
            y: cursor.y - self.grab.y,
        };
        let work = match win::work_area_at(desired) {
            Some(work) => work,
            None => return,
        };
        let horizontal = self.horizontal(listening, processing);
        let vertical_size_target = self.vertical(listening, processing);
        let vertical = decide_vertical(desired, work, horizontal, vertical_size_target);
        if vertical != self.vertical {
            self.vertical = vertical;
            if let Some(w) = window.upgrade() {
                w.set_is_vertical(vertical);
            }
        }
        let size = if vertical {
            self.vertical(listening, processing)
        } else {
            self.horizontal(listening, processing)
        };
        let snapped = snap_pivot(clamp_pivot(desired, work, size), work, size, SNAP_DISTANCE);
        let pushed = push_pivot_to_edges(snapped, cursor, work, size, CURSOR_EDGE_PUSH);
        self.pivot = pushed;
        self.place();
    }

    #[cfg(target_os = "windows")]
    fn finish_drag(
        &mut self,
        window: &Weak<IslandWindow>,
        store: &Arc<HistoryStore>,
        listening: bool,
        processing: bool,
    ) {
        self.dragging = false;
        win::release_mouse();
        let work = win::work_area_at(self.pivot);
        if let Some(work) = work {
            let size = if self.vertical {
                self.vertical(listening, processing)
            } else {
                self.horizontal(listening, processing)
            };
            let edge = dock_edge_at(self.pivot, work, size, DOCK_FLUSH, self.vertical);
            if edge != EDGE_NONE {
                self.dock = edge;
                // Keep the controls under the pointer until the normal leave delay.
                self.expanded = true;
                self.vertical = matches!(edge, EDGE_LEFT | EDGE_RIGHT);
                self.pivot = clamp_pivot(
                    self.pivot,
                    work,
                    if self.vertical {
                        self.vertical(listening, processing)
                    } else {
                        self.horizontal(listening, processing)
                    },
                );
            } else {
                self.dock = EDGE_NONE;
            }
        }
        win::anchor_resize(win::find_island_hwnd(ISLAND_TITLE), self.dock);
        if let Some(w) = window.upgrade() {
            w.set_dock_edge(self.dock);
            w.set_dock_expanded(self.expanded);
            w.set_is_vertical(self.vertical);
        }
        self.collapse_at = None;
        self.place();
        self.persist(store);
    }

    #[cfg(target_os = "windows")]
    fn docked_tick(
        &mut self,
        hwnd: isize,
        window: &Weak<IslandWindow>,
        cursor: PointI,
        keep_open: bool,
    ) {
        let work = match win::work_area_at(self.pivot) {
            Some(work) => work,
            None => return,
        };
        let rect = win::window_rect(hwnd).unwrap_or_default();

        let inside = cursor.x >= rect.left - 4
            && cursor.x <= rect.right + 4
            && cursor.y >= rect.top - 4
            && cursor.y <= rect.bottom + 4;

        if !self.expanded {
            if inside || keep_open {
                self.expanded = true;
                self.collapse_at = None;
                if let Some(w) = window.upgrade() {
                    w.set_dock_expanded(true);
                }
            }
        } else if inside || keep_open {
            self.collapse_at = None;
        } else {
            match self.collapse_at {
                None => self.collapse_at = Some(Instant::now() + DOCK_COLLAPSE_DELAY),
                Some(deadline) if Instant::now() >= deadline => {
                    self.expanded = false;
                    self.collapse_at = None;
                    if let Some(w) = window.upgrade() {
                        w.set_dock_expanded(false);
                    }
                }
                Some(_) => {}
            }
        }

        // Anchor the growing/shrinking capsule to the screen edge. The size
        // itself is animated by Slint, so always use the real window rectangle.
        let size = (rect.width().max(1), rect.height().max(1));
        let position = docked_position(self.dock, work, size, self.pivot);
        win::move_window(hwnd, position);
        let placed = win::window_rect(hwnd).unwrap_or(rect);
        if placed.height() > 0 && placed.width() > 0 {
            match self.dock {
                EDGE_LEFT | EDGE_RIGHT => self.pivot.y = placed.top + placed.height() / 2,
                _ => self.pivot.x = placed.left + placed.width() / 2,
            }
        }
    }

    #[cfg(target_os = "windows")]
    fn place(&self) {
        self.place_window(win::find_island_hwnd(ISLAND_TITLE));
    }

    #[cfg(target_os = "windows")]
    fn place_window(&self, hwnd: isize) {
        let rect = match win::window_rect(hwnd) {
            Some(rect) => rect,
            None => return,
        };
        if rect.width() <= 0 || rect.height() <= 0 {
            return;
        }
        if self.dock != EDGE_NONE {
            if let Some(work) = win::work_area_at(self.pivot) {
                let position =
                    docked_position(self.dock, work, (rect.width(), rect.height()), self.pivot);
                win::move_window(hwnd, position);
            }
            return;
        }
        // Rotation happens around the microphone: keep the window centre (which
        // is the microphone centre in both layouts) on the pivot while the size
        // animates.
        let pivot = win::work_area_at(self.pivot)
            .map(|work| clamp_pivot(self.pivot, work, (rect.width(), rect.height())))
            .unwrap_or(self.pivot);
        let position = PointI {
            x: pivot.x - rect.width() / 2,
            y: pivot.y - rect.height() / 2,
        };
        win::move_window(hwnd, position);
    }

    #[cfg(not(target_os = "windows"))]
    fn place(&self) {}

    fn persist(&self, store: &Arc<HistoryStore>) {
        let _ = store.set_setting("island_pivot", "1");
        let _ = store.set_setting("island_x", &self.pivot.x.to_string());
        let _ = store.set_setting("island_y", &self.pivot.y.to_string());
        let _ = store.set_setting("island_vertical", if self.vertical { "1" } else { "0" });
        let _ = store.set_setting("island_dock", &self.dock.to_string());
        let _ = store.set_setting(
            "island_dock_expanded",
            if self.expanded { "1" } else { "0" },
        );
    }
}

pub(crate) fn connect_preview(window: &IslandWindow, preview: &crate::PreviewWindow) {
    preview.set_motion(window.get_motion());
    let layout = preview.as_weak();
    preview.on_layout_lines(move |prefix, suffix| {
        if let Some(p) = layout.upgrade() {
            let lines = crate::live_preview::preview_lines(&prefix, &suffix, |s| {
                p.invoke_fits_line(s.into())
            });
            p.set_lines(slint::ModelRc::new(slint::VecModel::from(lines)));
        }
    });
    let island = window.as_weak();
    let bubble = preview.as_weak();
    window.on_toggle_preview(move || {
        let (Some(w), Some(p)) = (island.upgrade(), bubble.upgrade()) else {
            return;
        };
        if !w.get_preview_enabled()
            || !(w.get_is_preparing() || w.get_is_listening() || w.get_is_processing())
        {
            return;
        }
        let restore = w.get_preview_folded();
        let result = if restore { p.show() } else { p.hide() };
        if let Err(error) = result {
            tracing::warn!("Could not toggle dictation preview: {error}");
            return;
        }
        w.set_preview_folded(!restore);
        #[cfg(all(target_os = "windows", not(test)))]
        if restore {
            crate::position_preview_above_island(crate::PREVIEW_TITLE, crate::ISLAND_TITLE);
        }
    });
}

pub(crate) fn sync_preview_level(window: &IslandWindow, preview: &crate::PreviewWindow) {
    let active =
        window.get_is_listening() && window.get_preview_enabled() && !window.get_preview_folded();
    if preview.get_listening() != active {
        preview.set_listening(active);
    }
    if active {
        preview.set_level(window.get_audio_level());
    }
}

/// Isolated visual regression mode: no microphone, network, hooks or user DB.
pub fn run_preview_demo(auto_close: bool) -> anyhow::Result<()> {
    let window = IslandWindow::new()?;
    window.set_motion(crate::interface_motion_enabled());
    let preview = crate::PreviewWindow::new()?;
    connect_preview(&window, &preview);
    window.set_preview_enabled(true);
    let store = Arc::new(HistoryStore::open_in_memory()?);
    let controller = Rc::new(RefCell::new(IslandController::new()));
    window.set_is_listening(true);
    window.set_is_ai_polish_active(false);
    window.on_cancel_recording(|| {
        let _ = slint::quit_event_loop();
    });
    window.on_toggle_recording(|| {
        let _ = slint::quit_event_loop();
    });
    apply_settings(&window.as_weak(), &Settings::default(), &controller);
    preview.set_ui_light(window.get_ui_light());
    preview.set_status("Слушаю диктовку…".into());
    preview.show()?;
    window.on_start_drag({
        let controller = controller.clone();
        let store = store.clone();
        let window = window.as_weak();
        move |dx, dy| controller.borrow_mut().start_drag(&window, &store, dx, dy)
    });
    let timer = slint::Timer::default();
    let started = Instant::now();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(16), {
        let window = window.as_weak();
        let preview = preview.as_weak();
        let mut phase = 0;
        move || {
            let elapsed = started.elapsed();
            if let Some(w) = window.upgrade() {
                w.set_audio_level((elapsed.as_secs_f32() * 4.0).sin().abs());
                if let Some(p) = preview.upgrade() {
                    sync_preview_level(&w, &p);
                }
                w.set_duration_text(format!("00:{:02}", elapsed.as_secs() % 60).into());
            }
            let next_phase = match elapsed.as_secs() { 0..=2 => 0, 3..=6 => 1, _ => 2 };
            if phase != next_phase {
                phase = next_phase;
                if phase == 2 {
                    if let Some(w) = window.upgrade() {
                        w.set_is_listening(false);
                        w.set_is_processing(true);
                    }
                }
                if let Some(p) = preview.upgrade() {
                    if phase == 2 {
                        p.set_tone(crate::PreviewTone::Working);
                    }
                    p.set_status(if phase == 1 { "" } else { "Распознаю…" }.into());
                    if phase == 1 {
                        p.invoke_show_revision("Запиши, пожалуйста,".into(), " время встречи.".into());
                    } else {
                        p.invoke_show_text(
                        "Запиши, пожалуйста, время встречи. В четверг обсудим первую версию приложения и решим, какие исправления войдут в ближайшую сборку. Я проверю запись и отправлю коллегам заметки после встречи. Последняя фраза должна оставаться видимой.".into());
                    }
                }
            }
            controller.borrow_mut().tick(&window, &store);
            #[cfg(target_os = "windows")]
            crate::position_preview_above_island(crate::PREVIEW_TITLE, ISLAND_TITLE);
            if auto_close && elapsed >= Duration::from_secs(30) {
                let _ = slint::quit_event_loop();
            }
        }
    });
    slint::run_event_loop()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn work() -> RectI {
        RectI {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        }
    }

    fn idle_sizes() -> ((i32, i32), (i32, i32)) {
        (
            horizontal_size(false, false, 1.0),
            vertical_size(false, false, 1.0),
        )
    }

    fn vertical_at(pivot: PointI, work: RectI) -> bool {
        let (horizontal, vertical) = idle_sizes();
        decide_vertical(pivot, work, horizontal, vertical)
    }

    #[test]
    fn session_keeps_hidden_island_visible_without_changing_preference() {
        assert!(!session_visible(false, false, false, false, false, false));
        assert!(session_visible(true, false, false, false, false, false));
        // Cancel clears all session flags. Pinning must still win when idle is hidden.
        assert!(session_visible(false, true, false, false, false, false));
        for state in 0..4 {
            assert!(session_visible(
                false,
                false,
                state == 0,
                state == 1,
                state == 2,
                state == 3
            ));
        }
    }

    #[test]
    fn bubble_prefers_above_but_flips_below_a_top_dock() {
        let anchor = RectI {
            left: 842,
            top: 970,
            right: 1078,
            bottom: 1008,
        };
        assert_eq!(
            preview_position(anchor, work(), (472, 110), 6),
            PointI { x: 724, y: 854 }
        );
        let top = RectI {
            top: 0,
            bottom: 38,
            ..anchor
        };
        assert_eq!(
            preview_position(top, work(), (472, 110), 6),
            PointI { x: 724, y: 44 }
        );
    }

    #[test]
    fn vertical_bubble_stays_inward_on_both_edges() {
        let left = RectI {
            left: 0,
            top: 400,
            right: 38,
            bottom: 636,
        };
        assert_eq!(
            preview_position(left, work(), (472, 110), 6),
            PointI { x: 44, y: 463 }
        );
        let right = RectI {
            left: 1882,
            right: 1920,
            ..left
        };
        assert_eq!(
            preview_position(right, work(), (472, 110), 6),
            PointI { x: 1404, y: 463 }
        );
    }

    #[test]
    fn bubble_uses_physical_dpi_size_and_negative_monitor_coordinates() {
        let work = RectI {
            left: -2560,
            top: -200,
            right: 0,
            bottom: 1240,
        };
        let anchor = RectI {
            left: -200,
            top: 1100,
            right: -10,
            bottom: 1157,
        };
        let position = preview_position(anchor, work, (708, 165), 9);
        assert_eq!(position, PointI { x: -708, y: 926 });
        let tiny = RectI {
            left: 0,
            top: 0,
            right: 300,
            bottom: 100,
        };
        assert_eq!(
            preview_position(anchor, tiny, (472, 110), 6),
            PointI { x: 0, y: 0 }
        );
    }

    #[test]
    fn island_turns_vertical_near_a_side_edge_only() {
        let center = PointI { x: 960, y: 600 };
        assert!(!vertical_at(center, work()));
        assert!(vertical_at(PointI { x: 90, y: 600 }, work()));
        assert!(vertical_at(PointI { x: 1830, y: 600 }, work()));
    }

    #[test]
    fn vertical_requires_enough_vertical_room() {
        let tiny = RectI {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 100,
        };
        assert!(!vertical_at(PointI { x: 20, y: 50 }, tiny));
    }

    #[test]
    fn clamp_keeps_the_whole_capsule_on_screen() {
        let clamped = clamp_pivot(PointI { x: -500, y: 5000 }, work(), (176, 38));
        assert_eq!(clamped, PointI { x: 88, y: 1021 });
        let clamped = clamp_pivot(PointI { x: -500, y: 5000 }, work(), (38, 176));
        assert_eq!(clamped, PointI { x: 19, y: 952 });
    }

    #[test]
    fn rotation_keeps_the_microphone_pivot_centred() {
        let position = floating_position(PointI { x: 400, y: 500 }, (176, 38));
        assert_eq!(position, PointI { x: 312, y: 481 });
        let position = floating_position(PointI { x: 400, y: 500 }, (38, 176));
        assert_eq!(position, PointI { x: 381, y: 412 });
    }

    #[test]
    fn flush_against_the_left_edge_docks_to_the_left() {
        let edge = dock_edge_at(
            PointI { x: 19, y: 500 },
            work(),
            (38, 176),
            DOCK_FLUSH,
            true,
        );
        assert_eq!(edge, EDGE_LEFT);
        let edge = dock_edge_at(
            PointI { x: 960, y: 500 },
            work(),
            (176, 38),
            DOCK_FLUSH,
            false,
        );
        assert_eq!(edge, EDGE_NONE);
    }

    #[test]
    fn flush_against_the_bottom_edge_docks_to_the_bottom() {
        let edge = dock_edge_at(
            PointI { x: 960, y: 1021 },
            work(),
            (176, 38),
            DOCK_FLUSH,
            false,
        );
        assert_eq!(edge, EDGE_BOTTOM);
    }

    #[test]
    fn docked_tab_has_a_small_visible_lip() {
        let (horizontal, vertical) = idle_sizes();
        assert_eq!(
            docked_size(EDGE_LEFT, false, 1.0, horizontal, vertical),
            (14, 64)
        );
        assert_eq!(
            docked_size(EDGE_BOTTOM, false, 1.0, horizontal, vertical),
            (64, 14)
        );
        assert_eq!(
            docked_size(EDGE_LEFT, true, 1.0, horizontal, vertical),
            (42, 232)
        );
        assert_eq!(
            docked_size(EDGE_BOTTOM, true, 1.0, horizontal, vertical),
            (232, 42)
        );
    }

    #[test]
    fn island_scale_scales_the_capsule_and_the_docked_tab() {
        // 150 % -> idle capsule 312x57, vertical capsule 57x312.
        assert_eq!(horizontal_size(false, false, 1.5), (312, 57));
        assert_eq!(vertical_size(false, false, 1.5), (57, 312));
        // 200 % -> the docked tab grows with the capsule as well.
        assert_eq!(
            docked_size(
                EDGE_LEFT,
                false,
                2.0,
                horizontal_size(false, false, 2.0),
                vertical_size(false, false, 2.0)
            ),
            (28, 128)
        );
        // 75 % -> still a usable tab.
        assert_eq!(
            docked_size(
                EDGE_BOTTOM,
                false,
                0.75,
                horizontal_size(false, false, 0.75),
                vertical_size(false, false, 0.75)
            ),
            (48, 11)
        );
    }

    #[test]
    fn compact_and_pinned_styles_resize_only_idle_controls() {
        for delta in [-1, 0, 1, 4] {
            for scale in [0.75, 1.0, 1.13, 1.25, 1.5, 2.0] {
                let controller = IslandController {
                    slot_delta: delta,
                    scale,
                    ..Default::default()
                };
                let expected = ((208.0 + 32.0 * delta as f32) * scale).round() as i32;
                assert_eq!(controller.horizontal(false, false).0, expected);
                assert_eq!(controller.vertical(false, false).1, expected);
                assert_eq!(
                    controller.horizontal(true, false),
                    horizontal_size(true, false, scale)
                );
                assert_eq!(
                    controller.vertical(false, true),
                    vertical_size(false, true, scale)
                );
            }
        }
    }

    #[test]
    fn scaled_capsule_turns_vertical_a_bit_later() {
        let (horizontal, vertical) = (
            horizontal_size(false, false, 2.0),
            vertical_size(false, false, 2.0),
        );
        // Unscaled threshold is 104 + 40 = 144 px; at 200 % it is 208 + 40 = 248 px.
        assert!(!decide_vertical(
            PointI { x: 260, y: 600 },
            work(),
            horizontal,
            vertical
        ));
        assert!(decide_vertical(
            PointI { x: 200, y: 600 },
            work(),
            horizontal,
            vertical
        ));
    }

    #[test]
    fn magnetic_snap_puts_the_capsule_flush_against_edges_and_corners() {
        let left = snap_pivot(PointI { x: 70, y: 500 }, work(), (176, 38), SNAP_DISTANCE);
        assert_eq!(left.x, 88);
        let corner = snap_pivot(PointI { x: 70, y: 30 }, work(), (176, 38), SNAP_DISTANCE);
        assert_eq!(corner, PointI { x: 88, y: 19 });
        let free = snap_pivot(PointI { x: 500, y: 500 }, work(), (176, 38), SNAP_DISTANCE);
        assert_eq!(free, PointI { x: 500, y: 500 });
    }

    #[test]
    fn pointer_pushing_into_the_border_puts_the_capsule_flush() {
        // Grab point was left of the capsule centre: the cursor can reach the
        // border while the capsule itself is still 34 px away from it.
        let pushed = push_pivot_to_edges(
            PointI { x: 53, y: 500 },
            PointI { x: 2, y: 500 },
            work(),
            (38, 176),
            CURSOR_EDGE_PUSH,
        );
        assert_eq!(pushed.x, 19);
        let free = push_pivot_to_edges(
            PointI { x: 53, y: 500 },
            PointI { x: 300, y: 500 },
            work(),
            (38, 176),
            CURSOR_EDGE_PUSH,
        );
        assert_eq!(free, PointI { x: 53, y: 500 });
    }

    #[test]
    fn docked_position_stays_flush_after_growing() {
        let hidden = docked_position(EDGE_LEFT, work(), (14, 64), PointI { x: 7, y: 500 });
        assert_eq!(hidden.x, 0);
        let shown = docked_position(EDGE_LEFT, work(), (38, 176), PointI { x: 7, y: 500 });
        assert_eq!(shown.x, 0);
        let bottom = docked_position(EDGE_BOTTOM, work(), (176, 38), PointI { x: 960, y: 1021 });
        assert_eq!(bottom.y, 1040 - 38);
    }
}
