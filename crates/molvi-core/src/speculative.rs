//! Speculative execution engine for the Text Selection HUD.
//!
//! The HUD has to show something useful almost instantly, while the cloud refinement takes seconds.
//! This engine runs two producers concurrently:
//! 1. an instant deterministic draft computed locally with TextRules::apply_full;
//! 2. an injected async Refiner (LLM or translation) that produces the final text.
//!
//! The draft is emitted only while no terminal update exists — the Final always wins, and a draft
//! that would arrive late is never sent. If the refiner fails or times out, a Failed update with an
//! actionable Russian message takes its place. The caller never blocks: run() returns a handle
//! immediately and the work runs on a tokio task. Dropping or cancelling the handle stops the
//! updates and aborts the refiner.
//!
//! Note on the draft deadline: the local draft is deterministic and fast, so draft_timeout is an
//! SLA guard, not a delay. A draft whose computation finished past the deadline is dropped. A zero
//! deadline means "the deadline is already missed" and therefore disables the draft entirely.

use crate::pipeline::BoxFuture;
use crate::text_rules::{TextRuleOptions, TextRules};
use anyhow::{anyhow, Result};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot, watch};

const NO_REFINER_MESSAGE: &str =
    "Облачный обработчик не настроен. Добавьте ключ API в настройках, чтобы получить улучшенный текст.";
const TIMEOUT_MESSAGE: &str =
    "Не удалось получить улучшенный текст: превышено время ожидания. Проверьте подключение к сети и повторите попытку.";
const JOIN_MESSAGE: &str =
    "Не удалось получить улучшенный текст: обработчик завершился с ошибкой. Повторите действие.";
const CANCELLED_MESSAGE: &str = "Операция отменена";

/// One button of the Text Selection HUD toolbar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HudAction {
    Translate,
    FixAndPolish,
    MakeProfessional,
    Summarize,
    AskAi,
}

impl HudAction {
    /// Russian label shown in the HUD toolbar.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Translate => "Перевести",
            Self::FixAndPolish => "Исправить",
            Self::MakeProfessional => "Деловой стиль",
            Self::Summarize => "Кратко",
            Self::AskAi => "Спросить ИИ",
        }
    }

    /// Instant deterministic draft from the selected text, computed without any network.
    ///
    /// Translate and AskAi cannot produce a real result offline, so they show a documented
    /// best-effort placeholder: the selected text run through the deterministic text rules
    /// (fillers, terms, quotes). The refiner replaces that placeholder with the real answer.
    /// Summarize shows the first sentence plus an ellipsis.
    pub fn local_draft(&self, text: &str) -> String {
        match self {
            Self::Summarize => first_sentence_draft(text),
            Self::Translate | Self::AskAi | Self::FixAndPolish | Self::MakeProfessional => {
                deterministic_cleanup(text)
            }
        }
    }
}

fn deterministic_cleanup(text: &str) -> String {
    crate::code_protection::map_prose(text, |part| {
        TextRules::apply_full(part, TextRuleOptions::default(), "")
    })
}

fn first_sentence_draft(text: &str) -> String {
    let cleaned = deterministic_cleanup(text);
    let trimmed = cleaned.trim();
    let mut end = trimmed.len();
    for (index, ch) in trimmed.char_indices() {
        if matches!(ch, '.' | '!' | '?' | '\u{2026}') {
            end = index;
            break;
        }
    }
    let sentence = trimmed[..end].trim();
    if sentence.is_empty() {
        String::new()
    } else {
        format!("{sentence}\u{2026}")
    }
}

/// Typed stream of HUD updates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpeculativeUpdate {
    Draft { text: String },
    Final { text: String },
    Failed { message: String },
}

/// Injected cloud (or local-model) refinement step. Tests use a fake implementation, so the engine
/// is fully offline-testable.
pub trait Refiner: Send + Sync {
    fn refine<'a>(&'a self, action: HudAction, text: &'a str) -> BoxFuture<'a, Result<String>>;
}

/// Timings of the speculative run.
#[derive(Debug, Clone, Copy)]
pub struct SpeculativeConfig {
    /// How long the deterministic draft may take before it is considered too late.
    pub draft_timeout: Duration,
    /// Hard limit for the async refinement.
    pub refine_timeout: Duration,
}

impl Default for SpeculativeConfig {
    fn default() -> Self {
        Self {
            draft_timeout: Duration::from_millis(150),
            refine_timeout: Duration::from_secs(30),
        }
    }
}

/// Speculative engine; cheap to clone (the refiner is shared through an Arc).
#[derive(Clone)]
pub struct SpeculativeEngine {
    config: SpeculativeConfig,
    refiner: Option<Arc<dyn Refiner>>,
}

impl SpeculativeEngine {
    pub fn new(config: SpeculativeConfig) -> Self {
        Self {
            config,
            refiner: None,
        }
    }

    pub fn with_refiner(mut self, refiner: Arc<dyn Refiner>) -> Self {
        self.refiner = Some(refiner);
        self
    }

    /// Starts a speculative run. Returns immediately; the work runs on a tokio task.
    ///
    /// An empty (or whitespace-only) selection is rejected here, before any task is spawned, so a
    /// HUD hotkey on nothing costs nothing.
    pub fn run(&self, action: HudAction, text: String) -> Result<SpeculativeRun> {
        if text.trim().is_empty() {
            return Err(anyhow!("Текст не выделен"));
        }
        if tokio::runtime::Handle::try_current().is_err() {
            return Err(anyhow!("SpeculativeEngine::run требует tokio runtime"));
        }

        let (updates_tx, updates_rx) = mpsc::unbounded_channel::<SpeculativeUpdate>();
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let (final_tx, final_rx) = oneshot::channel::<Result<String>>();
        let started_at = Instant::now();

        tokio::spawn(
            self.clone()
                .drive(action, text, updates_tx, cancel_rx, final_tx, started_at),
        );

        Ok(SpeculativeRun {
            updates: Mutex::new(Some(updates_rx)),
            cancel_tx,
            final_rx: Mutex::new(Some(final_rx)),
        })
    }

    async fn drive(
        self,
        action: HudAction,
        text: String,
        updates_tx: mpsc::UnboundedSender<SpeculativeUpdate>,
        mut cancel_rx: watch::Receiver<bool>,
        final_tx: oneshot::Sender<Result<String>>,
        started_at: Instant,
    ) {
        let Self { config, refiner } = self;
        if *cancel_rx.borrow() {
            return;
        }

        // No refiner at all: still show the instant draft, then an actionable failure.
        let Some(refiner) = refiner else {
            if let Some(draft) = draft_text(&config, action, &text, started_at) {
                let _ = updates_tx.send(SpeculativeUpdate::Draft { text: draft });
            }
            let message = NO_REFINER_MESSAGE.to_string();
            let _ = updates_tx.send(SpeculativeUpdate::Failed {
                message: message.clone(),
            });
            let _ = final_tx.send(Err(anyhow!(message)));
            return;
        };

        let refiner_text = text.clone();
        let mut refine_handle =
            tokio::spawn(async move { refiner.refine(action, &refiner_text).await });

        // Give the refiner a chance to run before the draft is sent: when the answer is instant the
        // HUD must show the final text only, without flashing a draft first.
        tokio::task::yield_now().await;
        if *cancel_rx.borrow() {
            refine_handle.abort();
            return;
        }
        if refine_handle.is_finished() {
            let outcome = match refine_handle.await {
                Ok(result) => result.map_err(|error| anyhow!(refiner_error_message(&error))),
                Err(_) => Err(anyhow!(JOIN_MESSAGE)),
            };
            send_terminal(&updates_tx, final_tx, outcome);
            return;
        }

        if let Some(draft) = draft_text(&config, action, &text, started_at) {
            let allowed = !refine_handle.is_finished() && !*cancel_rx.borrow();
            let sent = allowed
                && updates_tx
                    .send(SpeculativeUpdate::Draft { text: draft })
                    .is_ok();
            if allowed && !sent {
                // The updates receiver is gone, so nobody wants the result any more.
                refine_handle.abort();
                return;
            }
        }

        enum Completion {
            Refined(Result<String>),
            Cancelled,
        }

        let completion = tokio::select! {
            joined = &mut refine_handle => {
                let outcome = match joined {
                    Ok(result) => result.map_err(|error| anyhow!(refiner_error_message(&error))),
                    Err(_) => Err(anyhow!(JOIN_MESSAGE)),
                };
                Completion::Refined(outcome)
            }
            _ = tokio::time::sleep(config.refine_timeout) => {
                Completion::Refined(Err(anyhow!(TIMEOUT_MESSAGE)))
            }
            _ = wait_for_cancel(&mut cancel_rx) => {
                Completion::Cancelled
            }
        };
        refine_handle.abort();

        if let Completion::Refined(outcome) = completion {
            send_terminal(&updates_tx, final_tx, outcome);
        }
    }
}

fn draft_text(
    config: &SpeculativeConfig,
    action: HudAction,
    text: &str,
    started_at: Instant,
) -> Option<String> {
    if config.draft_timeout.is_zero() {
        return None;
    }
    let draft = action.local_draft(text);
    if started_at.elapsed() < config.draft_timeout {
        Some(draft)
    } else {
        None
    }
}

fn refiner_error_message(error: &anyhow::Error) -> String {
    // The underlying error usually ends with a full stop; avoid "...ключ.. Проверьте".
    let reason = error.to_string();
    let reason = reason.trim_end_matches(|c: char| c.is_whitespace() || c == '.');
    format!(
        "Не удалось получить улучшенный текст: {reason}. Проверьте подключение к сети и ключ API в настройках."
    )
}

fn send_terminal(
    updates_tx: &mpsc::UnboundedSender<SpeculativeUpdate>,
    final_tx: oneshot::Sender<Result<String>>,
    outcome: Result<String>,
) {
    match &outcome {
        Ok(text) => {
            let _ = updates_tx.send(SpeculativeUpdate::Final { text: text.clone() });
        }
        Err(error) => {
            let _ = updates_tx.send(SpeculativeUpdate::Failed {
                message: error.to_string(),
            });
        }
    }
    let _ = final_tx.send(outcome);
}

async fn wait_for_cancel(cancel_rx: &mut watch::Receiver<bool>) {
    loop {
        if *cancel_rx.borrow() {
            return;
        }
        if cancel_rx.changed().await.is_err() {
            return;
        }
    }
}

/// Handle to a running speculative execution. Dropping it cancels the run.
pub struct SpeculativeRun {
    updates: Mutex<Option<mpsc::UnboundedReceiver<SpeculativeUpdate>>>,
    cancel_tx: watch::Sender<bool>,
    final_rx: Mutex<Option<oneshot::Receiver<Result<String>>>>,
}

impl SpeculativeRun {
    /// Takes the update stream. Calling this twice returns an already-closed stream.
    pub fn updates(&self) -> mpsc::UnboundedReceiver<SpeculativeUpdate> {
        let mut slot = self
            .updates
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        slot.take().unwrap_or_else(|| {
            let (sender, receiver) = mpsc::unbounded_channel::<SpeculativeUpdate>();
            drop(sender);
            receiver
        })
    }

    /// Stops the run: no further updates are produced and the refiner is aborted.
    pub fn cancel(&self) {
        let _ = self.cancel_tx.send(true);
    }

    /// Waits for the terminal result: the refined text, or an error when the run failed or was
    /// cancelled. Consuming self is intentional — after the final there is nothing else to observe.
    pub async fn wait_final(mut self) -> Result<String> {
        let receiver = match self.final_rx.get_mut() {
            Ok(slot) => slot.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        };
        let Some(receiver) = receiver else {
            return Err(anyhow!(CANCELLED_MESSAGE));
        };
        match receiver.await {
            Ok(result) => result,
            Err(_) => Err(anyhow!(CANCELLED_MESSAGE)),
        }
    }
}

impl Drop for SpeculativeRun {
    fn drop(&mut self) {
        let _ = self.cancel_tx.send(true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_TIMEOUT: Duration = Duration::from_secs(2);

    struct DelayedRefiner {
        delay: Duration,
    }

    impl Refiner for DelayedRefiner {
        fn refine<'a>(
            &'a self,
            _action: HudAction,
            text: &'a str,
        ) -> BoxFuture<'a, Result<String>> {
            let delay = self.delay;
            let text = text.to_string();
            Box::pin(async move {
                tokio::time::sleep(delay).await;
                Ok(format!("FINAL: {text}"))
            })
        }
    }

    struct InstantRefiner;

    impl Refiner for InstantRefiner {
        fn refine<'a>(
            &'a self,
            _action: HudAction,
            text: &'a str,
        ) -> BoxFuture<'a, Result<String>> {
            let text = text.to_string();
            Box::pin(async move { Ok(format!("FINAL: {text}")) })
        }
    }

    struct DelayedFail {
        delay: Duration,
    }

    impl Refiner for DelayedFail {
        fn refine<'a>(
            &'a self,
            _action: HudAction,
            _text: &'a str,
        ) -> BoxFuture<'a, Result<String>> {
            let delay = self.delay;
            Box::pin(async move {
                tokio::time::sleep(delay).await;
                Err(anyhow!("backend is unreachable"))
            })
        }
    }

    struct RecordingRefiner {
        action: Arc<Mutex<Option<HudAction>>>,
    }

    impl Refiner for RecordingRefiner {
        fn refine<'a>(&'a self, action: HudAction, text: &'a str) -> BoxFuture<'a, Result<String>> {
            let slot = Arc::clone(&self.action);
            let text = text.to_string();
            Box::pin(async move {
                *slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(action);
                Ok(format!("FINAL: {text}"))
            })
        }
    }

    fn delayed_engine(delay: Duration) -> SpeculativeEngine {
        SpeculativeEngine::new(SpeculativeConfig::default())
            .with_refiner(Arc::new(DelayedRefiner { delay }))
    }

    async fn next_update(
        updates: &mut mpsc::UnboundedReceiver<SpeculativeUpdate>,
    ) -> SpeculativeUpdate {
        tokio::time::timeout(TEST_TIMEOUT, updates.recv())
            .await
            .expect("timed out waiting for an update")
            .expect("updates channel closed unexpectedly")
    }

    #[tokio::test]
    async fn draft_before_final_ordering() {
        let run = delayed_engine(Duration::from_millis(40))
            .run(HudAction::FixAndPolish, "на расте".to_string())
            .expect("run must start");
        let mut updates = run.updates();

        match next_update(&mut updates).await {
            SpeculativeUpdate::Draft { text } => assert_eq!(text, "на Rust"),
            other => panic!("expected the deterministic draft first, got {other:?}"),
        }
        match next_update(&mut updates).await {
            SpeculativeUpdate::Final { text } => assert_eq!(text, "FINAL: на расте"),
            other => panic!("expected the refiner result second, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn fast_refiner_emits_final_only() {
        let run = SpeculativeEngine::new(SpeculativeConfig::default())
            .with_refiner(Arc::new(InstantRefiner))
            .run(HudAction::Translate, "привет".to_string())
            .expect("run must start");
        let mut updates = run.updates();

        let first = next_update(&mut updates).await;
        assert!(
            matches!(first, SpeculativeUpdate::Final { .. }),
            "a fast refiner must win before any draft, got {first:?}"
        );
        assert!(
            updates.recv().await.is_none(),
            "the update stream must close after the final"
        );
    }

    #[tokio::test]
    async fn draft_is_emitted_within_the_150ms_sla() {
        let started = Instant::now();
        let run = delayed_engine(Duration::from_millis(500))
            .run(
                HudAction::Summarize,
                "Первое предложение. Второе предложение.".to_string(),
            )
            .expect("run must start");
        let mut updates = run.updates();

        match next_update(&mut updates).await {
            SpeculativeUpdate::Draft { text } => assert_eq!(text, "Первое предложение\u{2026}"),
            other => panic!("expected a draft, got {other:?}"),
        }
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_millis(150),
            "the draft must arrive within 150 ms, took {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn draft_deadline_missed_still_delivers_the_final() {
        let config = SpeculativeConfig {
            draft_timeout: Duration::ZERO,
            refine_timeout: Duration::from_secs(1),
        };
        let engine = SpeculativeEngine::new(config).with_refiner(Arc::new(DelayedRefiner {
            delay: Duration::from_millis(10),
        }));
        let run = engine
            .run(HudAction::FixAndPolish, "на расте".to_string())
            .expect("run must start");
        let mut updates = run.updates();

        let first = next_update(&mut updates).await;
        assert!(
            matches!(first, SpeculativeUpdate::Final { .. }),
            "an expired draft deadline must drop the draft, got {first:?}"
        );
        assert_eq!(
            run.wait_final().await.expect("final text"),
            "FINAL: на расте"
        );
    }

    #[tokio::test]
    async fn refiner_error_emits_an_actionable_failed_update() {
        let engine = SpeculativeEngine::new(SpeculativeConfig::default()).with_refiner(Arc::new(
            DelayedFail {
                delay: Duration::from_millis(20),
            },
        ));
        let run = engine
            .run(HudAction::MakeProfessional, "текст".to_string())
            .expect("run must start");
        let mut updates = run.updates();

        assert!(matches!(
            next_update(&mut updates).await,
            SpeculativeUpdate::Draft { .. }
        ));
        match next_update(&mut updates).await {
            SpeculativeUpdate::Failed { message } => {
                assert!(message.contains("Не удалось получить улучшенный текст"));
                assert!(message.contains("Проверьте подключение"));
                assert!(message.contains("backend is unreachable"));
            }
            other => panic!("expected a failed update, got {other:?}"),
        }
        let error = run.wait_final().await.expect_err("wait_final must fail");
        assert!(error
            .to_string()
            .contains("Не удалось получить улучшенный текст"));
    }

    #[tokio::test]
    async fn refiner_timeout_emits_failed_and_is_bounded() {
        let config = SpeculativeConfig {
            draft_timeout: Duration::from_millis(150),
            refine_timeout: Duration::from_millis(20),
        };
        let engine = SpeculativeEngine::new(config).with_refiner(Arc::new(DelayedRefiner {
            delay: Duration::from_secs(5),
        }));
        let started = Instant::now();
        let run = engine
            .run(HudAction::AskAi, "вопрос".to_string())
            .expect("run must start");
        let mut updates = run.updates();

        assert!(matches!(
            next_update(&mut updates).await,
            SpeculativeUpdate::Draft { .. }
        ));
        match next_update(&mut updates).await {
            SpeculativeUpdate::Failed { message } => {
                assert!(message.contains("время ожидания"));
                assert!(message.contains("Проверьте подключение"));
            }
            other => panic!("expected a timeout failure, got {other:?}"),
        }
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "the timeout must be honoured promptly, took {:?}",
            started.elapsed()
        );
        assert!(run.wait_final().await.is_err());
    }

    #[tokio::test]
    async fn empty_selection_is_rejected_without_spawning() {
        let engine = SpeculativeEngine::new(SpeculativeConfig::default());
        for text in ["", "   ", "\n\t"] {
            match engine.run(HudAction::Translate, text.to_string()) {
                Err(error) => assert!(
                    error.to_string().contains("Текст не выделен"),
                    "unexpected error message: {error}"
                ),
                Ok(_) => panic!("an empty selection must not spawn speculative work"),
            }
        }
    }

    #[tokio::test]
    async fn cancel_stops_updates() {
        let run = delayed_engine(Duration::from_millis(500))
            .run(HudAction::FixAndPolish, "текст".to_string())
            .expect("run must start");
        let mut updates = run.updates();
        assert!(matches!(
            next_update(&mut updates).await,
            SpeculativeUpdate::Draft { .. }
        ));

        run.cancel();
        let next = tokio::time::timeout(TEST_TIMEOUT, updates.recv())
            .await
            .expect("cancel must not hang the update stream");
        assert!(
            next.is_none(),
            "no update may follow a cancel, got {next:?}"
        );
        assert!(run.wait_final().await.is_err());
    }

    #[tokio::test]
    async fn drop_stops_updates() {
        let run = delayed_engine(Duration::from_millis(500))
            .run(HudAction::FixAndPolish, "текст".to_string())
            .expect("run must start");
        let mut updates = run.updates();
        drop(run);

        tokio::time::timeout(TEST_TIMEOUT, async {
            while updates.recv().await.is_some() {}
        })
        .await
        .expect("dropping the run must stop the update stream");
    }

    #[test]
    fn local_draft_applies_the_deterministic_rules() {
        assert_eq!(
            HudAction::FixAndPolish.local_draft("на расте и гитхаб"),
            "на Rust и GitHub"
        );
        assert_eq!(
            HudAction::MakeProfessional.local_draft("на расте"),
            "на Rust"
        );
        // Translate and AskAi have no offline result: their placeholder is the cleaned source.
        assert_eq!(HudAction::Translate.local_draft("на расте"), "на Rust");
        assert_eq!(HudAction::AskAi.local_draft("на расте"), "на Rust");
        assert_eq!(
            HudAction::Summarize.local_draft("Первое предложение. Второе."),
            "Первое предложение\u{2026}"
        );
        assert_eq!(
            HudAction::Summarize.local_draft("Без точки"),
            "Без точки\u{2026}"
        );
    }

    #[test]
    fn labels_are_non_empty_and_distinct() {
        let labels = [
            HudAction::Translate.label(),
            HudAction::FixAndPolish.label(),
            HudAction::MakeProfessional.label(),
            HudAction::Summarize.label(),
            HudAction::AskAi.label(),
        ];
        let mut seen: Vec<&str> = Vec::new();
        for label in labels {
            assert!(!label.is_empty(), "HUD label must not be empty");
            assert!(
                !seen.contains(&label),
                "HUD labels must be distinct: {label}"
            );
            seen.push(label);
        }
    }

    #[tokio::test]
    async fn wait_final_returns_the_refined_text() {
        let run = delayed_engine(Duration::from_millis(10))
            .run(HudAction::Summarize, "исходный текст".to_string())
            .expect("run must start");
        let refined = run.wait_final().await.expect("final text");
        assert_eq!(refined, "FINAL: исходный текст");
    }

    #[tokio::test]
    async fn action_is_forwarded_to_the_refiner() {
        let slot = Arc::new(Mutex::new(None));
        let engine = SpeculativeEngine::new(SpeculativeConfig::default()).with_refiner(Arc::new(
            RecordingRefiner {
                action: Arc::clone(&slot),
            },
        ));
        let run = engine
            .run(HudAction::MakeProfessional, "текст".to_string())
            .expect("run must start");
        assert_eq!(run.wait_final().await.expect("final text"), "FINAL: текст");
        assert_eq!(
            *slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner()),
            Some(HudAction::MakeProfessional)
        );
    }

    #[tokio::test]
    async fn no_refiner_emits_the_draft_then_an_actionable_failure() {
        let run = SpeculativeEngine::new(SpeculativeConfig::default())
            .run(HudAction::FixAndPolish, "на расте".to_string())
            .expect("run must start");
        let mut updates = run.updates();

        match next_update(&mut updates).await {
            SpeculativeUpdate::Draft { text } => assert_eq!(text, "на Rust"),
            other => panic!("expected the draft first, got {other:?}"),
        }
        match next_update(&mut updates).await {
            SpeculativeUpdate::Failed { message } => {
                assert!(
                    message.contains("не настроен"),
                    "unexpected message: {message}"
                );
            }
            other => panic!("expected an actionable failure, got {other:?}"),
        }
        assert!(run.wait_final().await.is_err());
    }

    #[test]
    fn run_outside_a_tokio_runtime_is_an_error_not_a_panic() {
        let engine = SpeculativeEngine::new(SpeculativeConfig::default());
        match engine.run(HudAction::FixAndPolish, "текст".to_string()) {
            Err(error) => assert!(error.to_string().contains("tokio runtime")),
            Ok(_) => panic!("run must refuse to spawn outside a tokio runtime"),
        }
    }
}
