//! Molviflow v2 Modular Pipeline Architecture (DAG)
//!
//! Any user action is structured as a Directed Acyclic Graph connecting 4 core interfaces:
//! 1. `ITrigger`: Initiation event (Global Hotkey, Text Selection, Wake Word, VAD audio activity).
//! 2. `IInputProvider`: Source provider (Microphone 16kHz mono, WASAPI Loopback, Clipboard selection capture, Screen OCR).
//! 3. `ITransformer`: Processing service (STT GigaAM/Whisper, Speculative Router & Fallback, LLM Rewrite, Translator).
//! 4. `IOutputSink`: Consumption destination (Atomic SendInput injection, Floating HUD, Subtitles overlay, TTS voice).

use crate::clipboard::ClipboardKeeper;
use crate::llm::LlmClient;
use crate::translator::Translator;
use anyhow::{anyhow, Result};
use std::fmt::Debug;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// 1. Trigger Interface & Event Definitions
#[derive(Debug, Clone, PartialEq)]
pub enum TriggerEvent {
    Hotkey { name: String, is_toggle: bool },
    TextSelected { char_count: usize },
    WakeWordDetected { keyword: String, confidence: f32 },
    VoiceActivityDetected { is_speaking: bool },
}

pub trait ITrigger: Send + Sync {
    fn name(&self) -> &str;
}

/// 2. Input Provider Interface & Data Payloads
#[derive(Debug, Clone)]
pub enum InputData {
    AudioSamples {
        samples: Vec<f32>,
        sample_rate: u32,
    },
    TextSelection {
        text: String,
        source_process: String,
    },
    LoopbackAudio {
        samples: Vec<f32>,
        sample_rate: u32,
    },
    ScreenImage {
        bytes: Vec<u8>,
        width: u32,
        height: u32,
    },
    Empty,
}

pub trait IInputProvider: Send + Sync {
    fn name(&self) -> &str;
    fn provide_input<'a>(&'a self) -> BoxFuture<'a, Result<InputData>>;
}

/// Input provider capturing currently selected text via ClipboardKeeper without stealing focus.
pub struct SelectionInputProvider {
    pub timeout_ms: u64,
    pub source_process: String,
}

impl SelectionInputProvider {
    pub fn new(source_process: String) -> Self {
        Self {
            timeout_ms: 180,
            source_process,
        }
    }
}

impl IInputProvider for SelectionInputProvider {
    fn name(&self) -> &str {
        "SelectionInputProvider"
    }

    fn provide_input<'a>(&'a self) -> BoxFuture<'a, Result<InputData>> {
        Box::pin(async move {
            let (_keeper, text) = ClipboardKeeper::capture_selection(self.timeout_ms).await?;
            Ok(InputData::TextSelection {
                text,
                source_process: self.source_process.clone(),
            })
        })
    }
}

/// Input provider capturing the last N seconds of system sound via AudioRewindBuffer.
pub struct LoopbackRewindInputProvider {
    pub rewind_buffer: Arc<Mutex<crate::audio::AudioRewindBuffer>>,
    pub seconds: usize,
}

impl LoopbackRewindInputProvider {
    pub fn new(rewind_buffer: Arc<Mutex<crate::audio::AudioRewindBuffer>>, seconds: usize) -> Self {
        Self {
            rewind_buffer,
            seconds,
        }
    }
}

impl IInputProvider for LoopbackRewindInputProvider {
    fn name(&self) -> &str {
        "LoopbackRewindInputProvider"
    }

    fn provide_input<'a>(&'a self) -> BoxFuture<'a, Result<InputData>> {
        Box::pin(async move {
            let samples = {
                let guard = self.rewind_buffer.lock().unwrap_or_else(|e| e.into_inner());
                guard.snapshot(self.seconds)
            };
            Ok(InputData::LoopbackAudio {
                samples,
                sample_rate: crate::audio::TARGET_SAMPLE_RATE,
            })
        })
    }
}

/// 3. Transformer Interface & Processing Payloads
#[derive(Debug, Clone)]
pub enum TransformedData {
    Text(String),
    SpeculativeDraft { draft: String, final_text: String },
    AudioVoice(Vec<u8>),
}

impl TransformedData {
    pub fn as_str(&self) -> &str {
        match self {
            Self::Text(s) => s.as_str(),
            Self::SpeculativeDraft { final_text, .. } => final_text.as_str(),
            Self::AudioVoice(_) => "",
        }
    }
}

pub trait ITransformer: Send + Sync {
    fn name(&self) -> &str;
    fn transform<'a>(
        &'a self,
        input: &'a InputData,
        context_guidance: Option<&'a str>,
    ) -> BoxFuture<'a, Result<TransformedData>>;
}

/// Transformer for translating selected or transcribed text
pub struct TranslateTransformer {
    pub translator: Arc<Translator>,
    pub target_lang: Option<String>,
}

impl TranslateTransformer {
    pub fn new(translator: Arc<Translator>, target_lang: Option<String>) -> Self {
        Self {
            translator,
            target_lang,
        }
    }
}

impl ITransformer for TranslateTransformer {
    fn name(&self) -> &str {
        "TranslateTransformer"
    }

    fn transform<'a>(
        &'a self,
        input: &'a InputData,
        _context: Option<&'a str>,
    ) -> BoxFuture<'a, Result<TransformedData>> {
        Box::pin(async move {
            match input {
                InputData::TextSelection { text, .. } => {
                    let draft = Translator::speculative_draft(text);
                    let translated = self
                        .translator
                        .translate(text, self.target_lang.as_deref())
                        .await?;
                    Ok(TransformedData::SpeculativeDraft {
                        draft,
                        final_text: translated,
                    })
                }
                _ => Err(anyhow!("TranslateTransformer expects TextSelection input")),
            }
        })
    }
}

/// Transformer for rewriting, grammar fixing, or styling text via LLM
pub struct RewriteTransformer {
    pub llm: Arc<LlmClient>,
    pub action_kind: RewriteActionKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RewriteActionKind {
    FixAndPolish,
    MakeProfessional,
    Summarize,
}

impl RewriteTransformer {
    pub fn new(llm: Arc<LlmClient>, action_kind: RewriteActionKind) -> Self {
        Self { llm, action_kind }
    }
}

impl ITransformer for RewriteTransformer {
    fn name(&self) -> &str {
        "RewriteTransformer"
    }

    fn transform<'a>(
        &'a self,
        input: &'a InputData,
        context: Option<&'a str>,
    ) -> BoxFuture<'a, Result<TransformedData>> {
        Box::pin(async move {
            let text = match input {
                InputData::TextSelection { text, .. } => text,
                _ => return Err(anyhow!("RewriteTransformer expects TextSelection input")),
            };

            let result = match self.action_kind {
                RewriteActionKind::FixAndPolish => {
                    let ctx = context.unwrap_or("Общий текст");
                    self.llm.fix_and_polish(text, ctx).await?
                }
                RewriteActionKind::MakeProfessional => self.llm.make_professional(text).await?,
                RewriteActionKind::Summarize => self.llm.summarize_text(text).await?,
            };

            Ok(TransformedData::Text(result))
        })
    }
}

/// 4. Output Sink Interface & Targets
#[derive(Debug, Clone)]
pub enum OutputPayload {
    Text(String),
    Audio(Vec<u8>),
}

pub trait IOutputSink: Send + Sync {
    fn name(&self) -> &str;
    fn output<'a>(&'a self, payload: &'a OutputPayload) -> BoxFuture<'a, Result<()>>;
}

/// Atomic Paste Output Sink replacing selection in focused window
pub struct AtomicPasteSink;

impl IOutputSink for AtomicPasteSink {
    fn name(&self) -> &str {
        "AtomicPasteSink"
    }

    fn output<'a>(&'a self, payload: &'a OutputPayload) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            match payload {
                OutputPayload::Text(text) => {
                    let keeper = ClipboardKeeper::new();
                    keeper.replace_selection(text).await
                }
                _ => Err(anyhow!("AtomicPasteSink requires text payload")),
            }
        })
    }
}

/// Complete pipeline orchestrator linking IInputProvider -> ITransformer -> IOutputSink
pub struct TextActionPipeline {
    pub input_provider: Arc<dyn IInputProvider>,
    pub transformer: Arc<dyn ITransformer>,
    pub output_sink: Arc<dyn IOutputSink>,
}

impl TextActionPipeline {
    pub fn new(
        input_provider: Arc<dyn IInputProvider>,
        transformer: Arc<dyn ITransformer>,
        output_sink: Arc<dyn IOutputSink>,
    ) -> Self {
        Self {
            input_provider,
            transformer,
            output_sink,
        }
    }

    /// Executes the pipeline end-to-end: input -> transform -> sink
    pub async fn run(&self, context: Option<&str>) -> Result<TransformedData> {
        let input = self.input_provider.provide_input().await?;
        let transformed = self.transformer.transform(&input, context).await?;
        let payload = OutputPayload::Text(transformed.as_str().to_string());
        self.output_sink.output(&payload).await?;
        Ok(transformed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct MockInputProvider {
        text: String,
    }

    impl IInputProvider for MockInputProvider {
        fn name(&self) -> &str {
            "MockInputProvider"
        }

        fn provide_input<'a>(&'a self) -> BoxFuture<'a, Result<InputData>> {
            Box::pin(async move {
                Ok(InputData::TextSelection {
                    text: self.text.clone(),
                    source_process: "test.exe".into(),
                })
            })
        }
    }

    struct MockTransformer;

    impl ITransformer for MockTransformer {
        fn name(&self) -> &str {
            "MockTransformer"
        }

        fn transform<'a>(
            &'a self,
            input: &'a InputData,
            _context: Option<&'a str>,
        ) -> BoxFuture<'a, Result<TransformedData>> {
            Box::pin(async move {
                match input {
                    InputData::TextSelection { text, .. } => {
                        Ok(TransformedData::Text(format!("PROCESSED: {}", text)))
                    }
                    _ => Err(anyhow!("Unexpected input")),
                }
            })
        }
    }

    struct MockOutputSink {
        received: Arc<Mutex<Vec<String>>>,
    }

    impl IOutputSink for MockOutputSink {
        fn name(&self) -> &str {
            "MockOutputSink"
        }

        fn output<'a>(&'a self, payload: &'a OutputPayload) -> BoxFuture<'a, Result<()>> {
            let received = Arc::clone(&self.received);
            Box::pin(async move {
                if let OutputPayload::Text(s) = payload {
                    received.lock().unwrap().push(s.clone());
                }
                Ok(())
            })
        }
    }

    #[tokio::test]
    async fn test_text_action_pipeline_run() {
        let received = Arc::new(Mutex::new(Vec::new()));
        let pipeline = TextActionPipeline::new(
            Arc::new(MockInputProvider {
                text: "hello pipeline".into(),
            }),
            Arc::new(MockTransformer),
            Arc::new(MockOutputSink {
                received: Arc::clone(&received),
            }),
        );

        let output = pipeline.run(None).await.expect("pipeline execution failed");
        assert_eq!(output.as_str(), "PROCESSED: hello pipeline");

        let sink_entries = received.lock().unwrap();
        assert_eq!(sink_entries.as_slice(), &["PROCESSED: hello pipeline"]);
    }
}
