//! Molviflow Mobile Library
//! C-ABI and JNI shared library for Android, iOS, and mobile Slint touch applications.

pub mod ffi;
pub mod jni_bridge;

#[cfg(feature = "slint-ui")]
slint::include_modules!();

pub use ffi::*;
