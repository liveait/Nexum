//! The error-propagation barrier.
//!
//! Upstream librqbit 9.1.0 reaches a piece-completion storage failure only as far as a
//! `debug!` log line (`src/torrent_state/live/mod.rs`, `on_piece_completed`), then continues
//! with piece bookkeeping. A transfer whose durable write failed therefore still completes.
//!
//! [`CompletionGate`] keeps that failure outside the engine's path: the wrapper latches it
//! when it sees it, and [`CompletionGate::completion_verdict`] is the only way this crate
//! reports a transfer as finished.

use std::sync::{Mutex, MutexGuard};

/// The first piece-completion storage failure the wrapper observed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LatchedFailure {
    /// Zero-based index of the piece whose completion callback failed.
    pub piece_index: u32,
    /// Full `anyhow` chain of the failure, formatted.
    pub message: String,
}

/// Latches piece-completion failures so completion can be refused afterwards.
///
/// Only the first failure is kept, so the recorded cause stays the original one rather than
/// whatever later pieces happen to report.
#[derive(Default)]
pub struct CompletionGate {
    failure: Mutex<Option<LatchedFailure>>,
}

impl CompletionGate {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records `error` for `piece_index` unless a failure is already latched.
    ///
    /// Takes a plain `u32` rather than `ValidPieceIndex`: that type has no public
    /// constructor, so accepting it here would make the gate untestable on its own.
    pub fn latch(&self, piece_index: u32, error: &anyhow::Error) {
        let recorded = LatchedFailure {
            piece_index,
            message: format!("{error:#}"),
        };
        let mut guard = self.lock();
        if guard.is_none() {
            *guard = Some(recorded);
        }
    }

    /// The latched failure, if any.
    pub fn failure(&self) -> Option<LatchedFailure> {
        self.lock().clone()
    }

    /// `true` when no piece-completion failure was latched.
    pub fn is_clean(&self) -> bool {
        self.lock().is_none()
    }

    /// The barrier: `Ok(())` only when nothing failed during piece completion.
    ///
    /// This is what callers must consult instead of the engine's own completion signal.
    pub fn completion_verdict(&self) -> anyhow::Result<()> {
        match self.lock().as_ref() {
            Some(failure) => anyhow::bail!(
                "refusing completion: piece {} storage failure: {}",
                failure.piece_index,
                failure.message
            ),
            None => Ok(()),
        }
    }
}

impl CompletionGate {
    /// Recovers poisoned contents rather than propagating: a panic elsewhere in the harness
    /// must not discard a failure that was already latched.
    fn lock(&self) -> MutexGuard<'_, Option<LatchedFailure>> {
        self.failure
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_gate_allows_completion() {
        let gate = CompletionGate::new();
        assert!(gate.is_clean());
        assert!(gate.failure().is_none());
        gate.completion_verdict()
            .expect("clean gate allows completion");
    }

    #[test]
    fn latched_failure_blocks_completion() {
        let gate = CompletionGate::new();
        gate.latch(3, &anyhow::anyhow!("disk on fire"));

        let failure = gate.failure().expect("failure latched");
        assert_eq!(failure.piece_index, 3);
        assert!(failure.message.contains("disk on fire"));
        assert!(!gate.is_clean());

        let error = gate
            .completion_verdict()
            .expect_err("latched failure must block completion");
        assert!(error.to_string().contains("piece 3"));
        assert!(error.to_string().contains("disk on fire"));
    }

    #[test]
    fn first_failure_is_the_one_recorded() {
        let gate = CompletionGate::new();
        gate.latch(1, &anyhow::anyhow!("first"));
        gate.latch(7, &anyhow::anyhow!("second"));

        let failure = gate.failure().expect("failure latched");
        assert_eq!(failure.piece_index, 1);
        assert!(failure.message.contains("first"));
        assert!(!failure.message.contains("second"));
    }
}
