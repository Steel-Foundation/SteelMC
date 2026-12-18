//! Shared vocabulary for multi-part saves (`/save-all`, autosave, shutdown).

use std::{fmt::Display, io};

/// How far a save pushes its data before it reports completion.
///
/// Both levels wait for every write to finish, so a reported success always means the
/// data reached the OS. Vanilla's non-flush save only queues writes; Steel saves off the
/// tick thread, so waiting costs no tick time and lets failures be reported.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveDurability {
    /// Written to the OS: survives a server crash, not a power loss.
    Written,
    /// Also fsynced: survives a power loss. Used by `/save-all flush` and shutdown.
    Synced,
}

impl SaveDurability {
    /// Returns whether open files must be fsynced.
    #[must_use]
    pub const fn syncs(self) -> bool {
        matches!(self, Self::Synced)
    }
}

/// Tracks whether every part of a save succeeded.
///
/// Each part fails independently so one broken subsystem cannot stop the others from saving.
#[must_use]
#[derive(Debug, Default)]
pub struct SaveOutcome {
    failed: bool,
}

impl SaveOutcome {
    /// Logs a failed `result` for `what` and returns the success value.
    pub fn record<T>(&mut self, what: impl Display, result: io::Result<T>) -> Option<T> {
        match result {
            Ok(value) => Some(value),
            Err(error) => {
                tracing::error!("Failed to save {what}: {error}");
                self.failed = true;
                None
            }
        }
    }

    /// Folds another outcome into this one.
    pub const fn merge(&mut self, other: Self) {
        self.failed |= other.failed;
    }

    /// Marks this save outcome as failed when the error was already logged upstream.
    pub const fn mark_failed(&mut self) {
        self.failed = true;
    }

    /// Returns whether every recorded part succeeded.
    #[must_use]
    pub const fn succeeded(&self) -> bool {
        !self.failed
    }
}
