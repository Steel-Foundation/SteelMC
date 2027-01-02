use std::sync::{
    Arc, Weak,
    atomic::{AtomicUsize, Ordering},
};

use tokio::sync::{OwnedRwLockReadGuard, OwnedRwLockWriteGuard};

use steel_utils::locks::{AsyncRwLock, SyncMutex};

/// Barrier excluding loot operations, shared by overlapping save snapshots.
pub(crate) type SaveBarrier = Arc<OwnedRwLockWriteGuard<()>>;

/// Admission permits serialize saves against complete loot operations. The gate
/// contains no game data; waiting jobs never lock a world, entity, or inventory.
///
/// Loot operations overlap each other as readers. Saves overlap by sharing one write guard,
/// but only while no loot waits. The lock is fair, so waiting loot is next once that guard drops
/// and keeps its turn until it is polled again.
#[derive(Default)]
pub(crate) struct LootLifecycle {
    gate: Arc<AsyncRwLock<()>>,
    active_save: SyncMutex<Weak<OwnedRwLockWriteGuard<()>>>,
    waiting_loot: AtomicUsize,
}

/// Counts a loot operation as waiting, including when its wait is cancelled.
struct WaitingLoot<'a>(&'a AtomicUsize);

impl<'a> WaitingLoot<'a> {
    fn new(count: &'a AtomicUsize) -> Self {
        count.fetch_add(1, Ordering::AcqRel);
        Self(count)
    }
}

impl Drop for WaitingLoot<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl LootLifecycle {
    pub(crate) async fn enter(&self) -> OwnedRwLockReadGuard<()> {
        let _waiting = WaitingLoot::new(&self.waiting_loot);
        Arc::clone(&self.gate).read_owned().await
    }

    pub(crate) async fn save_barrier(&self) -> SaveBarrier {
        if let Some(barrier) = self.join_active_save() {
            return barrier;
        }
        self.share_barrier(Arc::clone(&self.gate).write_owned().await)
    }

    /// Tick callbacks defer snapshotting instead of waiting for loot.
    pub(crate) fn try_save_barrier(&self) -> Option<SaveBarrier> {
        self.join_active_save().or_else(|| {
            let guard = Arc::clone(&self.gate).try_write_owned().ok()?;
            Some(self.share_barrier(guard))
        })
    }

    fn join_active_save(&self) -> Option<SaveBarrier> {
        if self.waiting_loot.load(Ordering::Acquire) > 0 {
            return None;
        }
        self.active_save.lock().upgrade()
    }

    fn share_barrier(&self, guard: OwnedRwLockWriteGuard<()>) -> SaveBarrier {
        let barrier = Arc::new(guard);
        *self.active_save.lock() = Arc::downgrade(&barrier);
        barrier
    }
}

#[cfg(test)]
mod tests {
    use std::task::Poll;

    use futures::poll;

    use super::LootLifecycle;

    #[tokio::test]
    async fn save_barriers_overlap_while_excluding_loot() {
        let lifecycle = LootLifecycle::default();

        let barrier_a = lifecycle
            .try_save_barrier()
            .expect("idle lifecycle should grant save barrier");
        let barrier_b = lifecycle
            .try_save_barrier()
            .expect("concurrent save barriers should be allowed");

        let mut loot_fut = Box::pin(lifecycle.enter());
        assert!(matches!(poll!(&mut loot_fut), Poll::Pending));

        drop(barrier_a);
        assert!(matches!(poll!(&mut loot_fut), Poll::Pending));

        drop(barrier_b);
        let _permit = loot_fut.await;
        assert!(
            lifecycle.try_save_barrier().is_none(),
            "save barrier must not enter while loot permit is active"
        );
    }

    /// Loot operations are only polled once per tick, so overlapping saves could otherwise keep
    /// the gate closed at every poll.
    #[tokio::test]
    async fn waiting_loot_gets_the_next_turn() {
        let lifecycle = LootLifecycle::default();
        let active_save = lifecycle
            .try_save_barrier()
            .expect("idle lifecycle should grant save barrier");
        let mut loot = Box::pin(lifecycle.enter());
        assert!(matches!(poll!(&mut loot), Poll::Pending));

        assert!(
            lifecycle.try_save_barrier().is_none(),
            "new saves must not extend the barrier past waiting loot"
        );
        drop(active_save);
        assert!(
            lifecycle.try_save_barrier().is_none(),
            "the turn must stay reserved until the loot operation is polled"
        );
        assert!(matches!(poll!(&mut loot), Poll::Ready(_)));
    }

    #[tokio::test]
    async fn cancelled_waiting_save_wakes_blocked_loot() {
        let lifecycle = LootLifecycle::default();
        let active_loot = lifecycle.enter().await;

        let mut waiting_save = Box::pin(lifecycle.save_barrier());
        assert!(matches!(poll!(&mut waiting_save), Poll::Pending));

        let mut blocked_loot = Box::pin(lifecycle.enter());
        assert!(
            matches!(poll!(&mut blocked_loot), Poll::Pending),
            "new loot should wait while a save barrier is waiting"
        );

        // Dropping the waiting save must give up its place in the queue and wake blocked loot.
        drop(waiting_save);
        let _second_loot = blocked_loot.await;
        drop(active_loot);
    }
}
