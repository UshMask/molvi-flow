//! One foreground operation at a time, with immutable settings and stale-result fencing.
use crate::Settings;
use std::sync::{Arc, Mutex};
use tokio::sync::watch;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    Preparing,
    Snapshotting,
    Recording,
    Stopping,
    Transcribing,
    Processing,
    Polishing,
    Translating,
    Outputting,
    Complete,
    Cancelled,
    Error,
}

impl SessionState {
    fn terminal(self) -> bool {
        matches!(self, Self::Complete | Self::Cancelled | Self::Error)
    }

    fn cancelable(self) -> bool {
        !self.terminal() && self != Self::Outputting
    }

    fn permits(self, next: Self) -> bool {
        use SessionState::*;
        matches!(
            (self, next),
            (Preparing, Recording | Snapshotting)
                | (Preparing | Recording, Stopping)
                | (Snapshotting | Stopping, Transcribing)
                | (Transcribing, Processing)
                | (Processing, Polishing | Translating | Outputting)
                | (Polishing, Translating | Outputting)
                | (Translating, Polishing | Outputting)
                | (Outputting, Complete)
        ) || (!self.terminal() && next == Error)
    }
}

#[derive(Default, Debug, Clone, Copy)]
pub struct Latencies {
    pub ready_ms: Option<u64>,
    pub draft_ms: Option<u64>,
    pub final_ms: Option<u64>,
    pub stop_ms: Option<u64>,
    /// Includes model_wait_ms when the local inference lane is in use.
    pub recognition_ms: Option<u64>,
    pub model_wait_ms: Option<u64>,
    pub processing_ms: Option<u64>,
    /// Until the OS output call returns, not until another app renders the text.
    pub output_ms: Option<u64>,
}

struct ActiveSession {
    start: std::time::Instant,
    stopped: Option<std::time::Instant>,
    phase_start: std::time::Instant,
    timings: Latencies,
    id: u64,
    state: SessionState,
    cancel: watch::Sender<bool>,
}

#[derive(Default)]
struct Sessions {
    next_id: u64,
    active: Option<ActiveSession>,
    selection: Option<u64>,
}

#[derive(Clone, Default)]
pub struct SessionCoordinator(Arc<Mutex<Sessions>>);

/// Exclusive ownership of selection capture, HUD interaction and output.
/// Keep this guard alive through asynchronous clipboard cleanup/output.
pub struct SelectionLease {
    id: u64,
    owner: SessionCoordinator,
}

impl Drop for SelectionLease {
    fn drop(&mut self) {
        let mut sessions = self.owner.0.lock().unwrap_or_else(|e| e.into_inner());
        if sessions.selection == Some(self.id) {
            sessions.selection = None;
        }
    }
}

#[derive(Clone)]
pub struct SessionTicket {
    pub style_slot: Option<usize>,
    pub id: u64,
    pub settings: Arc<Settings>,
    pub scenario: Option<crate::scenario::Scenario>,
    owner: SessionCoordinator,
    cancel: watch::Receiver<bool>,
}

impl SessionCoordinator {
    pub fn is_capturing(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active
            .as_ref()
            .is_some_and(|s| matches!(s.state, SessionState::Preparing | SessionState::Recording))
    }

    /// Called by the Windows keyboard hook. Never wait on the session lock there.
    pub fn can_cancel_now(&self) -> bool {
        self.0.try_lock().is_ok_and(|sessions| {
            sessions
                .active
                .as_ref()
                .is_some_and(|s| s.state.cancelable())
        })
    }

    pub fn is_busy(&self) -> bool {
        let sessions = self.0.lock().unwrap_or_else(|e| e.into_inner());
        sessions.selection.is_some()
            || sessions
                .active
                .as_ref()
                .is_some_and(|s| !s.state.terminal())
    }

    pub fn begin_selection(&self) -> Option<SelectionLease> {
        let mut sessions = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if sessions.selection.is_some()
            || sessions
                .active
                .as_ref()
                .is_some_and(|s| !s.state.terminal())
        {
            return None;
        }
        sessions.next_id = sessions.next_id.checked_add(1)?;
        let id = sessions.next_id;
        sessions.selection = Some(id);
        Some(SelectionLease {
            id,
            owner: self.clone(),
        })
    }
    /// Busy starts are rejected instead of resetting a live recording or output operation.
    pub fn begin(&self, settings: Settings) -> Option<SessionTicket> {
        self.begin_scenario(settings, None)
    }

    pub fn begin_scenario(
        &self,
        settings: Settings,
        scenario: Option<crate::scenario::Scenario>,
    ) -> Option<SessionTicket> {
        let mut sessions = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if sessions.selection.is_some()
            || sessions
                .active
                .as_ref()
                .is_some_and(|s| !s.state.terminal())
        {
            return None;
        }
        sessions.next_id = sessions.next_id.checked_add(1)?;
        let id = sessions.next_id;
        let (cancel, rx) = watch::channel(false);
        sessions.active = Some(ActiveSession {
            start: std::time::Instant::now(),
            stopped: None,
            phase_start: std::time::Instant::now(),
            timings: Latencies::default(),
            id,
            state: SessionState::Preparing,
            cancel,
        });
        Some(SessionTicket {
            style_slot: None,
            id,
            settings: Arc::new(settings),
            scenario,
            owner: self.clone(),
            cancel: rx,
        })
    }

    /// Output is a short commit phase: once admitted it cannot be overtaken by a new session.
    pub fn cancel(&self) -> bool {
        let mut sessions = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let Some(active) = sessions.active.as_mut() else {
            return false;
        };
        if !active.state.cancelable() {
            return false;
        }
        active.state = SessionState::Cancelled;
        active.cancel.send_replace(true);
        true
    }
}

impl SessionTicket {
    pub fn is_current(&self) -> bool {
        self.state()
            .is_some_and(|state| state != SessionState::Cancelled)
    }

    pub fn state(&self) -> Option<SessionState> {
        self.owner
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active
            .as_ref()
            .filter(|s| s.id == self.id)
            .map(|s| s.state)
    }

    pub fn transition(&self, next: SessionState) -> bool {
        let mut sessions = self.owner.0.lock().unwrap_or_else(|e| e.into_inner());
        let Some(active) = sessions.active.as_mut() else {
            return false;
        };
        if active.id != self.id || !active.state.permits(next) {
            return false;
        }
        let now = std::time::Instant::now();
        let phase_ms = now.duration_since(active.phase_start).as_millis() as u64;
        match next {
            SessionState::Recording => {
                active.timings.ready_ms = Some(active.start.elapsed().as_millis() as u64)
            }
            SessionState::Stopping => active.stopped = Some(now),
            SessionState::Transcribing => {
                if active.stopped.is_some() {
                    active.timings.stop_ms = Some(phase_ms);
                }
            }
            SessionState::Processing => active.timings.recognition_ms = Some(phase_ms),
            SessionState::Outputting => active.timings.processing_ms = Some(phase_ms),
            SessionState::Complete => {
                active.timings.final_ms = active.stopped.map(|t| t.elapsed().as_millis() as u64)
            }
            _ => {}
        }
        // Translation and polish belong to the same processing interval.
        if !matches!(next, SessionState::Polishing | SessionState::Translating) {
            active.phase_start = now;
        }
        active.state = next;
        true
    }

    pub fn model_acquired(&self, waited: std::time::Duration) {
        let mut sessions = self.owner.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(active) = sessions
            .active
            .as_mut()
            .filter(|s| s.id == self.id && s.state == SessionState::Transcribing)
        {
            active.timings.model_wait_ms = Some(waited.as_millis() as u64);
        }
    }

    pub fn output_finished(&self) {
        let mut sessions = self.owner.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(active) = sessions
            .active
            .as_mut()
            .filter(|s| s.id == self.id && s.state == SessionState::Outputting)
        {
            active.timings.output_ms = Some(active.phase_start.elapsed().as_millis() as u64);
        }
    }

    /// Record the first draft actually delivered to the UI, never the text or audio.
    pub fn first_draft(&self) {
        let mut sessions = self.owner.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(active) = sessions
            .active
            .as_mut()
            .filter(|s| s.id == self.id && s.state == SessionState::Recording)
        {
            active
                .timings
                .draft_ms
                .get_or_insert_with(|| active.start.elapsed().as_millis() as u64);
        }
    }

    pub fn latencies(&self) -> Option<Latencies> {
        self.owner
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active
            .as_ref()
            .filter(|s| s.id == self.id)
            .map(|s| s.timings)
    }

    pub async fn cancelled(&self) {
        let mut rx = self.cancel.clone();
        let _ = rx.wait_for(|cancelled| *cancelled).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn breakdown_is_scoped_to_the_current_phase_and_session() {
        let sessions = SessionCoordinator::default();
        let ticket = sessions.begin(Settings::default()).unwrap();
        assert!(ticket.transition(SessionState::Stopping));
        assert!(ticket.transition(SessionState::Transcribing));
        ticket.model_acquired(std::time::Duration::from_millis(17));
        assert!(ticket.transition(SessionState::Processing));
        assert!(ticket.transition(SessionState::Polishing));
        assert!(ticket.transition(SessionState::Outputting));
        ticket.output_finished();
        assert!(ticket.transition(SessionState::Complete));
        let t = ticket.latencies().unwrap();
        assert_eq!(t.model_wait_ms, Some(17));
        assert!(
            t.stop_ms.is_some()
                && t.recognition_ms.is_some()
                && t.processing_ms.is_some()
                && t.output_ms.is_some()
        );
        let next = sessions.begin(Settings::default()).unwrap();
        ticket.output_finished();
        ticket.model_acquired(std::time::Duration::ZERO);
        assert!(next.latencies().unwrap().model_wait_ms.is_none());
        assert!(next.latencies().unwrap().output_ms.is_none());
    }

    #[test]
    fn timings_are_per_session_and_ignore_late_drafts() {
        let sessions = SessionCoordinator::default();
        let ticket = sessions.begin(Settings::default()).unwrap();
        assert!(ticket.transition(SessionState::Recording));
        assert!(ticket.latencies().unwrap().ready_ms.is_some());
        ticket.first_draft();
        let first = ticket.latencies().unwrap().draft_ms.unwrap();
        for state in [
            SessionState::Stopping,
            SessionState::Transcribing,
            SessionState::Processing,
            SessionState::Outputting,
            SessionState::Complete,
        ] {
            assert!(ticket.transition(state));
        }
        ticket.first_draft();
        assert_eq!(ticket.latencies().unwrap().draft_ms, Some(first));
        assert!(ticket.latencies().unwrap().final_ms.is_some());
        let next = sessions.begin(Settings::default()).unwrap();
        assert!(ticket.latencies().is_none());
        assert!(next.latencies().unwrap().draft_ms.is_none());
    }
    #[test]
    fn selection_owns_foreground_until_last_async_user_finishes() {
        let c = SessionCoordinator::default();
        let lease = Arc::new(c.begin_selection().unwrap());
        let output = lease.clone();
        assert!(c.is_busy());
        assert!(c.begin(Settings::default()).is_none());
        assert!(c.begin_selection().is_none());
        assert!(
            !c.cancel(),
            "recording cancel must not release HUD ownership"
        );
        drop(lease);
        assert!(c.begin(Settings::default()).is_none());
        drop(output);
        let recording = c.begin(Settings::default()).unwrap();
        assert!(c.begin_selection().is_none());
        assert!(recording.transition(SessionState::Snapshotting));
        assert!(c.begin_selection().is_none());
        assert!(c.cancel());
        assert!(c.begin_selection().is_some());
    }
    #[test]
    fn rewind_skips_recording_but_respects_cancellation_and_exclusivity() {
        let coordinator = SessionCoordinator::default();
        let ticket = coordinator.begin(Settings::default()).unwrap();
        assert!(coordinator.begin(Settings::default()).is_none());
        assert!(ticket.transition(SessionState::Snapshotting));
        assert!(!ticket.transition(SessionState::Stopping));
        assert!(ticket.transition(SessionState::Transcribing));
        assert!(!ticket.transition(SessionState::Recording));
        assert!(coordinator.cancel());
        assert!(!ticket.transition(SessionState::Processing));
        assert!(coordinator.begin(Settings::default()).is_some());
    }
    #[test]
    fn rejects_duplicate_start_stop_and_output() {
        let c = SessionCoordinator::default();
        let t = c.begin(Settings::default()).unwrap();
        assert!(c.begin(Settings::default()).is_none());
        assert!(!t.transition(SessionState::Outputting));
        for state in [
            SessionState::Recording,
            SessionState::Stopping,
            SessionState::Transcribing,
            SessionState::Processing,
            SessionState::Outputting,
        ] {
            assert!(t.transition(state));
            assert!(!t.transition(state));
        }
        assert!(!c.cancel());
        assert!(c.begin(Settings::default()).is_none());
        assert!(t.transition(SessionState::Complete));
        assert!(c.begin(Settings::default()).is_some());
        assert!(!t.is_current());
    }

    #[tokio::test]
    async fn cancel_wakes_waiters_and_fences_old_results() {
        let c = SessionCoordinator::default();
        let old = c.begin(Settings::default()).unwrap();
        assert!(c.cancel());
        tokio::time::timeout(std::time::Duration::from_millis(100), old.cancelled())
            .await
            .unwrap();
        let new = c.begin(Settings::default()).unwrap();
        assert!(!old.is_current());
        assert!(!old.transition(SessionState::Error));
        assert!(new.is_current());
    }

    #[test]
    fn stop_during_preparation_cannot_be_reopened_by_late_start_callback() {
        let coordinator = SessionCoordinator::default();
        let ticket = coordinator.begin(Settings::default()).unwrap();
        assert!(ticket.transition(SessionState::Stopping));
        assert!(!ticket.transition(SessionState::Recording));
        assert!(!ticket.transition(SessionState::Stopping));
        assert!(ticket.transition(SessionState::Transcribing));
        assert!(coordinator.cancel());
        assert!(!ticket.transition(SessionState::Processing));
    }

    #[test]
    fn settings_are_snapshotted_and_failure_is_terminal() {
        let c = SessionCoordinator::default();
        let mut settings = Settings::default();
        let t = c.begin(settings.clone()).unwrap();
        settings.ai_polish_enabled = !settings.ai_polish_enabled;
        assert_ne!(settings.ai_polish_enabled, t.settings.ai_polish_enabled);
        assert!(t.transition(SessionState::Error));
        assert!(!t.transition(SessionState::Recording));
        assert!(c.begin(settings).is_some());
    }
}
