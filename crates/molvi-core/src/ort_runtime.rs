//! Process-wide ONNX Runtime environment.
//!
//! ort 2.0.0-rc.15 allows exactly ONE environment per process: a second call to
//! ort::init().build() fails with "only one environment is allowed per process",
//! and the failure is permanent because the crate keeps a OnceLock marker even
//! after the environment is dropped. Every molviflow component that creates
//! sessions (Silero VAD, openWakeWord cascade, GigaAM local STT) must therefore
//! obtain the environment from this module instead of calling ort::init() itself.

use anyhow::{anyhow, Result};
use ort::environment::Environment;
use std::sync::{Mutex, OnceLock};

static ENVIRONMENT: OnceLock<Environment> = OnceLock::new();
static INIT_LOCK: Mutex<()> = Mutex::new(());

/// Returns the single shared ONNX Runtime environment, initializing it once.
///
/// Thread-safe: concurrent first calls are serialized so only one environment
/// is ever created.
pub fn shared_environment() -> Result<Environment> {
    if let Some(env) = ENVIRONMENT.get() {
        return Ok(env.clone());
    }

    let _guard = INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(env) = ENVIRONMENT.get() {
        return Ok(env.clone());
    }

    let env = ort::init()
        .with_name("Molviflow")
        .with_telemetry(false)
        .build()
        .map_err(|e| anyhow!("Failed to initialize ONNX Runtime environment: {e}"))?;
    let _ = ENVIRONMENT.set(env);
    ENVIRONMENT
        .get()
        .cloned()
        .ok_or_else(|| anyhow!("ONNX Runtime environment initialization raced"))
}

/// Whether the shared environment has already been initialized.
pub fn is_initialized() -> bool {
    ENVIRONMENT.get().is_some()
}
