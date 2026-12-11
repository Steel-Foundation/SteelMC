use std::sync::Arc;

use tokio::sync::Notify;

use steel_utils::locks::SyncMutex;

#[derive(Default)]
struct GateState {
    active_loot: usize,
    active_saves: usize,
    waiting_saves: usize,
}

#[derive(Default)]
struct GateInner {
    state: SyncMutex<GateState>,
    loot_ready: Notify,
    save_ready: Notify,
}

/// Permit held while a loot operation is in flight.
///
/// Multiple loot operations may hold permits concurrently, while save barriers wait for all
/// active loot permits to finish.
pub(crate) struct LootPermit {
    inner: Arc<GateInner>,
}

impl Drop for LootPermit {
    fn drop(&mut self) {
        let wake_saves = {
            let mut state = self.inner.state.lock();
            state.active_loot = state.active_loot.saturating_sub(1);
            state.active_loot == 0 && state.waiting_saves > 0
        };
        if wake_saves {
            self.inner.save_ready.notify_waiters();
        }
    }
}

/// Barrier held while taking a save snapshot.
///
/// Multiple saves may hold barriers concurrently, while loot operations are mutually excluded
/// from active and waiting save barriers.
pub(crate) struct SaveBarrier {
    inner: Arc<GateInner>,
}

impl Drop for SaveBarrier {
    fn drop(&mut self) {
        let wake_loot = {
            let mut state = self.inner.state.lock();
            state.active_saves = state.active_saves.saturating_sub(1);
            state.active_saves == 0 && state.waiting_saves == 0
        };
        if wake_loot {
            self.inner.loot_ready.notify_waiters();
        }
    }
}

struct WaitingSaveGuard {
    inner: Arc<GateInner>,
    armed: bool,
}

impl Drop for WaitingSaveGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let wake_loot = {
            let mut state = self.inner.state.lock();
            state.waiting_saves = state.waiting_saves.saturating_sub(1);
            state.active_saves == 0 && state.waiting_saves == 0
        };
        if wake_loot {
            self.inner.loot_ready.notify_waiters();
        }
    }
}

/// Admission gate separating live loot operations from save snapshots.
///
/// Multiple loot operations may run concurrently with each other, and multiple save snapshots
/// may run concurrently with each other, while loot and saves remain mutually exclusive.
#[derive(Default)]
pub(crate) struct LootLifecycle {
    inner: Arc<GateInner>,
}

impl LootLifecycle {
    pub(crate) async fn enter(&self) -> LootPermit {
        loop {
            let notified = self.inner.loot_ready.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut state = self.inner.state.lock();
                if state.active_saves == 0 && state.waiting_saves == 0 {
                    state.active_loot += 1;
                    return LootPermit {
                        inner: Arc::clone(&self.inner),
                    };
                }
            }
            notified.await;
        }
    }

    pub(crate) async fn save_barrier(&self) -> SaveBarrier {
        let mut waiting_guard = {
            let mut state = self.inner.state.lock();
            if state.active_loot == 0 {
                state.active_saves += 1;
                return SaveBarrier {
                    inner: Arc::clone(&self.inner),
                };
            }
            state.waiting_saves += 1;
            WaitingSaveGuard {
                inner: Arc::clone(&self.inner),
                armed: true,
            }
        };

        loop {
            let notified = self.inner.save_ready.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut state = self.inner.state.lock();
                if state.active_loot == 0 {
                    state.waiting_saves = state.waiting_saves.saturating_sub(1);
                    state.active_saves += 1;
                    waiting_guard.armed = false;
                    return SaveBarrier {
                        inner: Arc::clone(&self.inner),
                    };
                }
            }
            notified.await;
        }
    }

    /// Tick callbacks defer snapshotting instead of waiting for in-flight loot.
    pub(crate) fn try_save_barrier(&self) -> Option<SaveBarrier> {
        let mut state = self.inner.state.lock();
        if state.active_loot > 0 {
            return None;
        }
        state.active_saves += 1;
        Some(SaveBarrier {
            inner: Arc::clone(&self.inner),
        })
    }
}
