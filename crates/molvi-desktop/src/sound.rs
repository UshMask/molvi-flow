//! Sound cues for dictation start/stop events

#[cfg(target_os = "windows")]
#[link(name = "user32")]
extern "system" {
    fn MessageBeep(uType: u32) -> i32;
}

// Manual dictation is intentionally silent. MessageBeep plays the user's OS
// notification/error sound, not a dedicated recording cue. Visual feedback is
// provided by the island; do not emit a system warning for ordinary shortcuts.
pub fn play_start_cue() {}

pub fn play_stop_cue() {}

/// Distinct two-tone cue when recording after a wake word is ready.
#[cfg(target_os = "windows")]
pub fn play_wake_cue() {
    std::thread::spawn(|| {
        unsafe {
            MessageBeep(0x00000040); // MB_ICONASTERISK
            std::thread::sleep(std::time::Duration::from_millis(90));
            MessageBeep(0); // MB_OK
        }
    });
}

#[cfg(not(target_os = "windows"))]
pub fn play_wake_cue() {}
