//! Application completion boundary shared by dictation and Audio Rewind.
//! Owns state transitions, processing, output and history, without window dependencies.
use crate::{context::ActiveAppContext, coordinator};
use molvi_core::{
    session::{SessionState, SessionTicket},
    storage::NewHistoryEntry,
    target::TargetWindow,
    HistoryStore, LocalEngine,
};
use std::sync::Arc;

pub struct ApplicationCoordinator {
    pub history: Arc<HistoryStore>,
    pub local: Arc<Option<LocalEngine>>,
}

pub struct Completion {
    pub message: String,
    pub success: bool,
}

async fn deliver_to_target(
    ticket: &SessionTicket,
    text: &str,
    target: Option<TargetWindow>,
) -> anyhow::Result<Option<molvi_core::output::OutputResult>> {
    let Some(target) = target else {
        return Ok(None);
    };
    molvi_core::output::deliver(
        text,
        ticket.settings.output_mode,
        ticket.settings.keep_clipboard,
        target,
    )
    .await
    .map(Some)
}

impl ApplicationCoordinator {
    pub async fn complete_audio(
        &self,
        ticket: &SessionTicket,
        samples: Vec<f32>,
        mode: &str,
        context: &ActiveAppContext,
        target: Option<TargetWindow>,
    ) -> Option<Completion> {
        let trial = if ticket.state() == Some(SessionState::Stopping)
            && ticket.settings.history_enabled
            && ticket.settings.use_local_engine
            && samples.len() <= 480000
            && !molvi_core::context::excluded(&ticket.settings, &context.process_name)
        {
            self.history
                .trial_generation()
                .map(|g| (g, Arc::<[f32]>::from(samples.as_slice())))
        } else {
            None
        };
        if !ticket.transition(SessionState::Transcribing) {
            return None;
        }
        let sample_count = samples.len();
        let result = self
            .run(ticket, samples, mode, context, target, trial)
            .await;
        if !ticket.is_current() {
            return None;
        }
        let completion = match result {
            Ok(completion) => completion,
            Err(error) => {
                // Preflight rejects and cancelled sessions do not create empty history entries.
                if sample_count >= 4000 && !error.is::<coordinator::NoSpeech>() {
                    let metadata = molvi_core::storage::HistoryMetadata {
                        local_only: ticket.scenario.as_ref().is_some_and(|s| s.local_only),
                        scene: ticket
                            .scenario
                            .as_ref()
                            .map(|s| s.name.clone())
                            .unwrap_or_default(),
                        error: error.to_string().chars().take(500).collect(),
                        ..Default::default()
                    };
                    if let Err(history_error) = self.history.record(
                        ticket.settings.history_enabled,
                        NewHistoryEntry {
                            raw_text: "",
                            final_text: "",
                            mode,
                            target_app: &context.process_name,
                            duration_seconds: sample_count as f32
                                / molvi_core::TARGET_SAMPLE_RATE as f32,
                            outcome: "Ошибка обработки",
                        },
                        &metadata,
                    ) {
                        tracing::warn!("Failed to record processing failure: {history_error}");
                    }
                }
                Completion {
                    message: format!("Ошибка: {error}"),
                    success: false,
                }
            }
        };
        if !ticket.transition(if completion.success {
            SessionState::Complete
        } else {
            SessionState::Error
        }) {
            return None;
        }
        Some(completion)
    }

    async fn run(
        &self,
        ticket: &SessionTicket,
        samples: Vec<f32>,
        mode: &str,
        context: &ActiveAppContext,
        target: Option<TargetWindow>,
        trial: Option<(u64, Arc<[f32]>)>,
    ) -> anyhow::Result<Completion> {
        anyhow::ensure!(
            samples.len() >= 4000,
            "Недостаточно звука для распознавания. Нужен фрагмент длиннее четверти секунды."
        );
        let duration = samples.len() as f32 / molvi_core::TARGET_SAMPLE_RATE as f32;
        // Validate rules before any provider sees audio. The snapshot itself
        // is only needed for a prompt or a title-dependent application profile.
        let rules = if ticket.settings.context_app
            && !molvi_core::context::excluded(&ticket.settings, &context.process_name)
        {
            Some(molvi_core::app_profile::parse_rules(
                &ticket.settings.app_rules,
            )?)
        } else {
            None
        };
        let mut profile_name = "General".to_string();
        let profile = &mut profile_name;
        let transcript = match coordinator::process_with_context(
            ticket,
            samples,
            mode,
            crate::context::AppCategory::General.prompt_guidance(),
            self.local.clone(),
            coordinator::Vocabulary::ForApplication(&self.history, &context.process_name),
            move |prompt| async move {
                let title = ticket.settings.context_title && ticket.settings.context_title_cloud;
                let mut snapshot = if prompt || (title && rules.is_some()) {
                    context.window_snapshot().await
                } else {
                    Default::default()
                };
                if let Some(rules) = rules {
                    let (family, style) = molvi_core::app_profile::resolve(
                        &rules,
                        &context.process_name,
                        title.then_some(snapshot.title.as_str()),
                        None,
                    );
                    *profile = format!("{family:?}");
                    snapshot.profile = format!("{} {}", family.guidance(), style);
                }
                if !snapshot.diagnostic.is_empty() {
                    tracing::info!(diagnostic=%snapshot.diagnostic, "Window context completed");
                }
                snapshot
            },
        )
        .await
        {
            Ok(transcript) => transcript,
            Err(error) => {
                if let Some(retained) = error.downcast_ref::<coordinator::RecognizedText>() {
                    anyhow::ensure!(ticket.is_current(), "Операция отменена");
                    return Ok(self.retain_processing_failure(
                        ticket,
                        retained,
                        mode,
                        &context.process_name,
                        duration,
                        &profile_name,
                    ));
                }
                return Err(error);
            }
        };
        // Even a declined or failed launch is a command, never text for the
        // clipboard, history, cloud LLM or the repeat-paste buffer.
        if let Some(command) = transcript.windows_command {
            return Ok(crate::windows_commands::execute(ticket.clone(), command).await);
        }
        anyhow::ensure!(
            ticket.transition(SessionState::Outputting),
            "Операция отменена"
        );
        // A button-initiated dictation stays in the app, even if focus changes.
        let output = deliver_to_target(ticket, &transcript.text, target).await;
        if target.is_some() {
            ticket.output_finished();
        }
        let completion = self.finish_output(
            ticket,
            transcript,
            output,
            mode,
            &context.process_name,
            duration,
            &profile_name,
            trial,
        );
        Ok(completion)
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_output(
        &self,
        ticket: &SessionTicket,
        transcript: coordinator::Transcript,
        output: anyhow::Result<Option<molvi_core::output::OutputResult>>,
        mode: &str,
        app: &str,
        duration: f32,
        profile_name: &str,
        trial: Option<(u64, Arc<[f32]>)>,
    ) -> Completion {
        let outcome = match &output {
            Ok(None) => "В Molvi Flow",
            Ok(Some(molvi_core::output::OutputResult::InputSent)) => "Ввод отправлен",
            Ok(Some(molvi_core::output::OutputResult::Copied)) => "Скопировано",
            Ok(Some(molvi_core::output::OutputResult::CopiedFallback(_))) => {
                "Требуется ручная вставка"
            }
            Ok(Some(molvi_core::output::OutputResult::PartiallyInserted { .. })) => {
                "Частичная вставка"
            }
            Err(_) => "Ошибка вывода",
        };
        let mut output_detail = match &output {
            Ok(Some(molvi_core::output::OutputResult::CopiedFallback(reason)))
            | Ok(Some(molvi_core::output::OutputResult::PartiallyInserted { reason, .. })) => {
                reason.clone()
            }
            Err(error) => error.to_string(),
            _ => String::new(),
        };
        let mut completion = match &output {
            Ok(Some(molvi_core::output::OutputResult::CopiedFallback(reason))) => Completion {
                message: format!("{reason}\n{}", transcript.text),
                success: false,
            },
            Ok(Some(molvi_core::output::OutputResult::PartiallyInserted { reason, .. })) => {
                Completion {
                    message: format!("{reason}\n{}", transcript.text),
                    success: false,
                }
            }
            Ok(_) => Completion {
                message: transcript.text.clone(),
                success: true,
            },
            Err(error) => Completion {
                message: format!(
                    "Ошибка вставки: {error}\nТекст в разделе «Диктовка». Если поле пустое, повторите вставку через Alt + Shift + V.\n{}",
                    transcript.text
                ),
                success: false,
            },
        };
        let fallback_outcome;
        let outcome = if let Some(failure) = transcript.fallback {
            let reason = failure.label();
            let status = match &output {
                Ok(Some(molvi_core::output::OutputResult::Copied)) => "Оригинал в буфере",
                Ok(Some(molvi_core::output::OutputResult::InputSent)) => "Отправлен оригинал",
                _ => outcome,
            };
            fallback_outcome = format!("{reason} · {status}");
            if output_detail.is_empty() {
                output_detail = reason.to_string();
            } else {
                output_detail = format!("{reason}. {output_detail}");
            }
            // Force a visible warning even if the draft was folded. Only the
            // untouched speech goes into delivery, repeat paste and history.
            completion.message = format!("{fallback_outcome}\n{}", completion.message);
            completion.success = false;
            fallback_outcome.as_str()
        } else {
            outcome
        };
        let style = ticket
            .style_slot
            .filter(|_| transcript.polished)
            .and_then(|i| {
                ticket
                    .settings
                    .dictation_styles
                    .iter()
                    .filter(|s| s.pinned)
                    .nth(i)
            });
        let metadata = molvi_core::storage::HistoryMetadata {
            local_only: ticket.scenario.as_ref().is_some_and(|s| s.local_only),
            style_icon: style.map(|s| s.icon.clone()).unwrap_or_default(),
            style_badge: style.map(|s| s.badge.clone()).unwrap_or_default(),
            stt_provider: transcript.stt_provider,
            llm_provider: transcript.llm_provider,
            profile: profile_name.into(),
            scene: ticket
                .scenario
                .as_ref()
                .map(|s| s.name.clone())
                .unwrap_or_else(|| "Legacy".into()),
            error: output_detail,
        };
        let saved = self.history.record(
            ticket.settings.history_enabled,
            NewHistoryEntry {
                raw_text: &transcript.raw,
                final_text: &transcript.text,
                mode,
                target_app: app,
                duration_seconds: duration,
                outcome,
            },
            &metadata,
        );
        crate::recovery::remember_linked(
            saved.as_ref().ok().copied().flatten(),
            &transcript.text,
            &transcript.raw,
            outcome,
            match &output {
                Ok(Some(molvi_core::output::OutputResult::PartiallyInserted { .. })) => {
                    crate::recovery::Delivery::Partial
                }
                _ if completion.success => crate::recovery::Delivery::Complete,
                _ => crate::recovery::Delivery::Failed,
            },
            app,
            ticket.scenario.as_ref().is_some_and(|s| s.local_only),
        );
        match saved {
            Ok(Some(id)) => {
                if let Some((generation, audio)) = trial {
                    self.history.trial_store(generation, id, audio);
                }
            }
            Ok(None) => {}
            Err(error) => {
                tracing::error!("History write failed: {error}");
                completion.message = format!(
                    "{}\nНе удалось сохранить историю: {error}",
                    completion.message
                );
            }
        }
        completion
    }

    /// No clipboard or target-window side effects on non-recoverable failures. Keep
    /// raw STT recoverable in history (when enabled) and in the result message.
    fn retain_processing_failure(
        &self,
        ticket: &SessionTicket,
        retained: &coordinator::RecognizedText,
        mode: &str,
        app: &str,
        duration: f32,
        profile: &str,
    ) -> Completion {
        let outcome = "Ошибка обработки; распознавание сохранено";
        let metadata = molvi_core::storage::HistoryMetadata {
            local_only: ticket.scenario.as_ref().is_some_and(|s| s.local_only),
            stt_provider: retained.stt_provider.clone(),
            profile: profile.into(),
            scene: ticket
                .scenario
                .as_ref()
                .map(|s| s.name.clone())
                .unwrap_or_else(|| "Legacy".into()),
            error: outcome.into(),
            ..Default::default()
        };
        let saved = self.history.record(
            ticket.settings.history_enabled,
            NewHistoryEntry {
                raw_text: &retained.raw,
                final_text: &retained.raw,
                mode,
                target_app: app,
                duration_seconds: duration,
                outcome,
            },
            &metadata,
        );
        crate::recovery::remember_linked(
            saved.as_ref().ok().copied().flatten(),
            &retained.raw,
            &retained.raw,
            "Обработка не завершена",
            crate::recovery::Delivery::Failed,
            app,
            ticket.scenario.as_ref().is_some_and(|s| s.local_only),
        );
        let mut message = format!(
            "Речь распознана, но последующая обработка не завершена. Проверьте настройки обработки/LLM. Автоматическая вставка не выполнена.\n{}",
            retained.raw,
        );
        if let Err(error) = saved {
            tracing::error!("Failed to retain recognized text: {error}");
            message.push_str(
                "\nНе удалось сохранить историю. Скопируйте исходный текст из этого сообщения.",
            );
        } else if ticket.settings.history_enabled {
            message.push_str("\nИсходный текст сохранён в истории.");
        }
        Completion {
            message,
            success: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn home_never_uses_external_delivery() {
        let sessions = molvi_core::session::SessionCoordinator::default();
        for output_mode in [
            molvi_core::OutputMode::Paste,
            molvi_core::OutputMode::ClipboardOnly,
        ] {
            let ticket = sessions
                .begin(molvi_core::Settings {
                    output_mode,
                    ..Default::default()
                })
                .unwrap();
            assert!(deliver_to_target(&ticket, "Проверка", None)
                .await
                .unwrap()
                .is_none());
            sessions.cancel();
        }
    }

    #[tokio::test]
    async fn muted_dictation_skips_providers_output_and_history_and_allows_retry() {
        let service = ApplicationCoordinator {
            history: Arc::new(HistoryStore::open_in_memory().unwrap()),
            local: Arc::new(None),
        };
        let sessions = molvi_core::session::SessionCoordinator::default();
        let ticket = sessions.begin(molvi_core::Settings::default()).unwrap();
        assert!(ticket.transition(SessionState::Stopping));
        let mut context = ActiveAppContext::for_process(0);
        // Keep a stalled helper alive: silence should never wait for it.
        let (_tx, rx) = tokio::sync::watch::channel(None);
        context.snapshot = Some(rx);
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            service.complete_audio(
                &ticket,
                vec![0.0; 16000],
                "RU",
                &context,
                Some(TargetWindow::default()),
            ),
        )
        .await
        .expect("silence waited for the context helper")
        .unwrap();
        assert!(!result.success);
        assert!(result.message.contains("Речь не обнаружена"));
        assert!(service.history.get_recent(1).unwrap().is_empty());
        assert!(sessions.begin(molvi_core::Settings::default()).is_some());
    }

    #[test]
    fn failed_transform_delivers_raw_once_with_visible_status_and_respects_history() {
        use coordinator::ProcessingFailure::*;
        use molvi_core::output::OutputResult;
        for (stage, output, status, enabled) in [
            (
                Translation,
                OutputResult::InputSent,
                "Отправлен оригинал",
                true,
            ),
            (Editing, OutputResult::Copied, "Оригинал в буфере", false),
            (
                Editing,
                OutputResult::CopiedFallback("Вставьте вручную".into()),
                "Требуется ручная вставка",
                true,
            ),
        ] {
            let service = ApplicationCoordinator {
                history: Arc::new(HistoryStore::open_in_memory().unwrap()),
                local: Arc::new(None),
            };
            let sessions = molvi_core::session::SessionCoordinator::default();
            let ticket = sessions
                .begin(molvi_core::Settings {
                    history_enabled: enabled,
                    ..Default::default()
                })
                .unwrap();
            let raw = "Письмо для коллег
без изменений";
            let result = service.finish_output(
                &ticket,
                coordinator::Transcript {
                    polished: false,
                    fallback: Some(stage),
                    windows_command: None,
                    raw: raw.into(),
                    text: raw.into(),
                    llm_provider: String::new(),
                    stt_provider: "GigaAM".into(),
                },
                Ok(Some(output)),
                "RU",
                "test",
                1.0,
                "General",
                None,
            );
            assert!(!result.success);
            assert!(result.message.starts_with(stage.label()));
            assert!(result.message.contains(status));
            assert!(result.message.ends_with(raw));
            let entries = service.history.get_recent(10).unwrap();
            assert_eq!(entries.len(), usize::from(enabled));
            if let Some(entry) = entries.first() {
                assert_eq!(entry.raw_text, raw);
                assert_eq!(entry.final_text, raw);
                assert!(entry.metadata.error.starts_with(stage.label()));
            }
        }
    }

    #[test]
    fn failed_processing_keeps_raw_history_and_reports_failure_without_delivery() {
        let coordinator = ApplicationCoordinator {
            history: Arc::new(HistoryStore::open_in_memory().unwrap()),
            local: Arc::new(None),
        };
        let sessions = molvi_core::session::SessionCoordinator::default();
        let settings = molvi_core::Settings {
            history_enabled: true,
            ..Default::default()
        };
        let ticket = sessions.begin(settings).unwrap();
        let retained = coordinator::RecognizedText {
            raw: "ну как бы исходный текст".into(),
            stt_provider: "GigaAM".into(),
        };
        let completion =
            coordinator.retain_processing_failure(&ticket, &retained, "RU", "test", 1.0, "General");
        assert!(!completion.success);
        assert!(completion.message.contains(&retained.raw));
        let history = coordinator.history.get_recent(10).unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].raw_text, retained.raw);
        assert_eq!(history[0].final_text, retained.raw);
        assert!(!history[0].metadata.error.is_empty());
    }

    #[test]
    fn failed_processing_respects_disabled_history_but_exposes_recovery_text() {
        let coordinator = ApplicationCoordinator {
            history: Arc::new(HistoryStore::open_in_memory().unwrap()),
            local: Arc::new(None),
        };
        let sessions = molvi_core::session::SessionCoordinator::default();
        let settings = molvi_core::Settings {
            history_enabled: false,
            ..Default::default()
        };
        let ticket = sessions.begin(settings).unwrap();
        let retained = coordinator::RecognizedText {
            raw: "исходный текст".into(),
            stt_provider: "GigaAM".into(),
        };
        let completion =
            coordinator.retain_processing_failure(&ticket, &retained, "RU", "test", 1.0, "General");
        assert!(!completion.success);
        assert!(completion.message.contains(&retained.raw));
        assert!(coordinator.history.get_recent(10).unwrap().is_empty());
    }

    #[tokio::test]
    async fn short_audio_fails_without_model_output_or_history_and_allows_retry() {
        let coordinator = ApplicationCoordinator {
            history: Arc::new(HistoryStore::open_in_memory().unwrap()),
            local: Arc::new(None),
        };
        let sessions = molvi_core::session::SessionCoordinator::default();
        let ticket = sessions.begin(molvi_core::Settings::default()).unwrap();
        assert!(ticket.transition(SessionState::Stopping));
        let context = ActiveAppContext {
            snapshot: None,
            process_name: "test".into(),
            category: crate::context::AppCategory::General,
        };
        let result = coordinator
            .complete_audio(
                &ticket,
                vec![],
                "RAW",
                &context,
                Some(TargetWindow::default()),
            )
            .await
            .unwrap();
        assert!(!result.success);
        assert_eq!(ticket.state(), Some(SessionState::Error));
        assert!(sessions.begin(molvi_core::Settings::default()).is_some());
        assert!(coordinator
            .complete_audio(
                &ticket,
                vec![],
                "RAW",
                &context,
                Some(TargetWindow::default())
            )
            .await
            .is_none());
    }
}
