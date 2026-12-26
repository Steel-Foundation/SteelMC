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
struct LootLifecycleGate {
    state: SyncMutex<GateState>,
    loot_notify: Notify,
    save_notify: Notify,
}

pub(crate) struct LootAdmissionGuard(Arc<LootLifecycleGate>);

impl Drop for LootAdmissionGuard {
    fn drop(&mut self) {
        let wake_saves = {
            let mut state = self.0.state.lock();
            state.active_loot -= 1;
            state.active_loot == 0 && state.waiting_saves > 0
        };
        if wake_saves {
            self.0.save_notify.notify_waiters();
        }
    }
}

pub(crate) struct SaveBarrierGuard(Arc<LootLifecycleGate>);

impl Drop for SaveBarrierGuard {
    fn drop(&mut self) {
        let wake_loot = {
            let mut state = self.0.state.lock();
            state.active_saves -= 1;
            state.active_saves == 0 && state.waiting_saves == 0
        };
        if wake_loot {
            self.0.loot_notify.notify_waiters();
        }
    }
}

struct SaveWaiterGuard<'a> {
    gate: &'a LootLifecycleGate,
    registered: bool,
}

impl Drop for SaveWaiterGuard<'_> {
    fn drop(&mut self) {
        if !self.registered {
            return;
        }
        let wake_loot = {
            let mut state = self.gate.state.lock();
            state.waiting_saves -= 1;
            state.waiting_saves == 0 && state.active_saves == 0
        };
        if wake_loot {
            self.gate.loot_notify.notify_waiters();
        }
    }
}

/// Admission permits serialize saves against complete loot operations while
/// allowing concurrent saves and concurrent loot operations on each side.
/// The gate contains no game data; waiting jobs never lock a world, entity, or inventory.
#[derive(Default)]
pub(crate) struct LootLifecycle {
    gate: Arc<LootLifecycleGate>,
}

impl LootLifecycle {
    pub(crate) async fn enter(&self) -> LootAdmissionGuard {
        loop {
            let notified = self.gate.loot_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut state = self.gate.state.lock();
                if state.active_saves == 0 && state.waiting_saves == 0 {
                    state.active_loot += 1;
                    return LootAdmissionGuard(Arc::clone(&self.gate));
                }
            }
            notified.await;
        }
    }

    pub(crate) async fn save_barrier(&self) -> SaveBarrierGuard {
        let mut waiter = SaveWaiterGuard {
            gate: &self.gate,
            registered: false,
        };
        loop {
            let notified = self.gate.save_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut state = self.gate.state.lock();
                if state.active_loot == 0 {
                    if waiter.registered {
                        state.waiting_saves -= 1;
                        waiter.registered = false;
                    }
                    state.active_saves += 1;
                    return SaveBarrierGuard(Arc::clone(&self.gate));
                }
                if !waiter.registered {
                    state.waiting_saves += 1;
                    waiter.registered = true;
                }
            }
            notified.await;
        }
    }

    /// Tick callbacks defer snapshotting instead of waiting for loot.
    pub(crate) fn try_save_barrier(&self) -> Option<SaveBarrierGuard> {
        let mut state = self.gate.state.lock();
        if state.active_loot > 0 {
            return None;
        }
        state.active_saves += 1;
        Some(SaveBarrierGuard(Arc::clone(&self.gate)))
    }
}
