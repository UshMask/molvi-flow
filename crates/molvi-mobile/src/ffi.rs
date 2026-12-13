//! C-ABI Foreign Function Interface (FFI) for iOS Swift / Objective-C and Native Embedders.

use molvi_core::{LocalEngine, TextRules};
use std::ffi::{CStr, CString};
use std::os::raw::c_char;
use std::sync::OnceLock;

static LOCAL_ENGINE: OnceLock<Option<LocalEngine>> = OnceLock::new();

fn get_engine() -> Option<&'static LocalEngine> {
    LOCAL_ENGINE
        .get_or_init(|| LocalEngine::new().ok())
        .as_ref()
}

/// Returns the library semantic version string.
///
/// # Safety
/// Release the returned pointer exactly once with `molvi_free_string`.
#[no_mangle]
pub unsafe extern "C" fn molvi_version() -> *mut c_char {
    let s = CString::new(env!("CARGO_PKG_VERSION")).unwrap();
    s.into_raw()
}

/// Frees a string previously allocated by this library.
///
/// # Safety
/// Pass null or a live string returned by this ABI, with its original length.
/// All borrows must have ended. Do not use the pointer after freeing it.
#[no_mangle]
pub unsafe extern "C" fn molvi_free_string(ptr: *mut c_char) {
    if !ptr.is_null() {
        drop(unsafe { CString::from_raw(ptr) });
    }
}

/// Cleans Russian text using fast deterministic rules (removes fillers, fixes technical terms, balances quotes).
///
/// # Safety
/// Input must be null or a readable, NUL-terminated string within one allocation,
/// unchanged for the duration of this call. Free non-null output with `molvi_free_string`.
#[no_mangle]
pub unsafe extern "C" fn molvi_clean_text(input_ptr: *const c_char) -> *mut c_char {
    if input_ptr.is_null() {
        return std::ptr::null_mut();
    }
    let input = match unsafe { CStr::from_ptr(input_ptr) }.to_str() {
        Ok(s) => s,
        Err(_) => return std::ptr::null_mut(),
    };
    let cleaned = TextRules::apply(input);
    CString::new(cleaned).unwrap_or_default().into_raw()
}

/// Transcribes 16 kHz mono float32 audio samples using the local offline engine.
///
/// # Safety
/// For a non-null, aligned pointer and a representable nonzero length, provide
/// `count` initialized samples in one readable allocation, unchanged throughout
/// this call. Free non-null output with `molvi_free_string`.
#[no_mangle]
pub unsafe extern "C" fn molvi_transcribe_local(
    samples_ptr: *const f32,
    count: usize,
) -> *mut c_char {
    if samples_ptr.is_null()
        || !samples_ptr.is_aligned()
        || count == 0
        || count > isize::MAX as usize / std::mem::size_of::<f32>()
    {
        return std::ptr::null_mut();
    }
    let samples = unsafe { std::slice::from_raw_parts(samples_ptr, count) };
    let engine = match get_engine() {
        Some(e) => e,
        None => {
            return CString::new("Error: Local STT engine is not available")
                .unwrap_or_default()
                .into_raw();
        }
    };

    match engine.transcribe_samples(samples) {
        Ok(text) => CString::new(text).unwrap_or_default().into_raw(),
        Err(e) => CString::new(format!("Error: {e}"))
            .unwrap_or_default()
            .into_raw(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_molvi_version_ffi() {
        unsafe {
            let ver_ptr = molvi_version();
            assert!(!ver_ptr.is_null());
            let ver_str = CStr::from_ptr(ver_ptr).to_str().unwrap();
            assert_eq!(ver_str, env!("CARGO_PKG_VERSION"));
            molvi_free_string(ver_ptr);
        }
    }

    #[test]
    fn rejects_invalid_inputs_before_engine_initialization() {
        let sample = 0.0f32;
        unsafe {
            molvi_free_string(std::ptr::null_mut());
            assert!(molvi_clean_text(std::ptr::null()).is_null());
            assert!(molvi_clean_text(c"\xff".as_ptr()).is_null());
            assert!(molvi_transcribe_local(std::ptr::null(), 1).is_null());
            assert!(molvi_transcribe_local(&sample, 0).is_null());
            assert!(molvi_transcribe_local(&sample, usize::MAX).is_null());
        }
    }

    #[test]
    fn test_molvi_clean_text_ffi() {
        unsafe {
            let input = CString::new("ну типа мы пишем на расте и коммитим в гитхаб").unwrap();
            let res_ptr = molvi_clean_text(input.as_ptr());
            assert!(!res_ptr.is_null());
            let res_str = CStr::from_ptr(res_ptr).to_str().unwrap();
            assert!(res_str.contains("Rust"));
            assert!(res_str.contains("GitHub"));
            molvi_free_string(res_ptr);
        }
    }
}
