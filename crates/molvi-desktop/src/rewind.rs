use molvi_core::{
    capture::{CaptureReply, CaptureService},
    AudioLevelState, AudioSource, Settings,
};
use std::sync::{Arc, Mutex};

/// System audio has its own source, but exactly the same capture owner and bounded buffers.
#[derive(Clone)]
pub struct RewindService {
    capture: CaptureService,
    state: Arc<Mutex<(u64, String)>>,
}
impl RewindService {
    pub fn new() -> anyhow::Result<Self> {
        Ok(Self {
            capture: CaptureService::new_with_source(
                AudioLevelState::new(),
                AudioSource::SystemLoopback,
            )?,
            state: Arc::new(Mutex::new((0, "Audio Rewind выключен".into()))),
        })
    }
    pub fn configure(&self, settings: &Settings) {
        let seconds = if settings.rewind_enabled {
            settings.rewind_seconds as usize
        } else {
            0
        };
        let generation = {
            let mut state = self.state.lock().unwrap();
            state.0 += 1;
            state.1 = if seconds > 0 {
                "Подключение системного звука…"
            } else {
                "Очистка буфера…"
            }
            .into();
            state.0
        };
        let result = self.capture.set_rewind(seconds);
        let state = self.state.clone();
        tokio::spawn(async move {
            let result = match result {
                Ok(reply) => reply.wait().await,
                Err(e) => Err(e),
            };
            let mut state = state.lock().unwrap();
            if state.0 != generation {
                return;
            }
            state.1 = match result {
                Ok(()) if seconds > 0 => {
                    format!("Системный звук: последние {seconds} с в памяти · Alt+R")
                }
                Ok(()) => "Audio Rewind выключен · буфер очищен".into(),
                Err(error) => format!("Audio Rewind: {error}"),
            };
        });
    }
    pub fn capture(&self) -> CaptureService {
        self.capture.clone()
    }
    pub fn status(&self) -> String {
        self.state.lock().unwrap().1.clone()
    }
    pub fn snapshot(&self, seconds: usize) -> anyhow::Result<CaptureReply<Vec<f32>>> {
        self.capture.snapshot(seconds)
    }
}
