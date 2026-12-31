//! Scheduling gate for light work cache windows.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};

use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use steel_utils::{ChunkPos, locks::SyncMutex};

use super::LIGHT_CACHE_RADIUS;

const LIGHT_WORK_CENTER_EXCLUSION_RADIUS: i32 = LIGHT_CACHE_RADIUS * 2;
/// Spatial bucket edge chosen so any overlapping center pair falls in the same
/// or an immediately adjacent bucket, and each bucket holds at most one active center.
const LIGHT_WORK_BUCKET_SIZE: i32 = LIGHT_WORK_CENTER_EXCLUSION_RADIUS + 1;

type BucketKey = (i32, i32);

struct WaiterEntry {
    id: u64,
    center: ChunkPos,
    waker: Waker,
}

#[derive(Default)]
struct LightWorkWindowGateState {
    active_buckets: FxHashMap<BucketKey, ChunkPos>,
    waiters: FxHashMap<BucketKey, SmallVec<[WaiterEntry; 2]>>,
    next_waiter_id: u64,
}

impl LightWorkWindowGateState {
    fn has_conflict_in(active_buckets: &FxHashMap<BucketKey, ChunkPos>, center: ChunkPos) -> bool {
        let (bx, bz) = LightWorkWindowGate::bucket_key(center);
        for dz in -1..=1 {
            for dx in -1..=1 {
                if let Some(&active) = active_buckets.get(&(bx + dx, bz + dz))
                    && LightWorkWindowGate::windows_overlap(center, active)
                {
                    return true;
                }
            }
        }
        false
    }

    fn has_conflict(&self, center: ChunkPos) -> bool {
        Self::has_conflict_in(&self.active_buckets, center)
    }

    fn remove_waiter(&mut self, center: ChunkPos, id: u64) {
        let key = LightWorkWindowGate::bucket_key(center);
        let Some(entries) = self.waiters.get_mut(&key) else {
            return;
        };
        if let Some(index) = entries.iter().position(|entry| entry.id == id) {
            drop(entries.swap_remove(index));
        }
        if entries.is_empty() {
            self.waiters.remove(&key);
        }
    }

    fn register_or_update_waiter(
        &mut self,
        center: ChunkPos,
        waiter_id: &mut Option<u64>,
        waker: &Waker,
    ) {
        let key = LightWorkWindowGate::bucket_key(center);
        let entries = self.waiters.entry(key).or_default();
        if let Some(id) = *waiter_id
            && let Some(entry) = entries.iter_mut().find(|entry| entry.id == id)
        {
            entry.waker.clone_from(waker);
            return;
        }

        let id = self.next_waiter_id;
        self.next_waiter_id = self.next_waiter_id.wrapping_add(1);
        *waiter_id = Some(id);
        entries.push(WaiterEntry {
            id,
            center,
            waker: waker.clone(),
        });
    }

    fn take_unblocked_waiters(&mut self, released: ChunkPos) -> SmallVec<[Waker; 8]> {
        let mut wakers = SmallVec::new();
        let (bx, bz) = LightWorkWindowGate::bucket_key(released);
        for dz in -1..=1 {
            for dx in -1..=1 {
                let key = (bx + dx, bz + dz);
                let Some(entries) = self.waiters.get_mut(&key) else {
                    continue;
                };
                let mut index = 0;
                while index < entries.len() {
                    let center = entries[index].center;
                    if LightWorkWindowGate::windows_overlap(center, released)
                        && !Self::has_conflict_in(&self.active_buckets, center)
                    {
                        wakers.push(entries.swap_remove(index).waker);
                    } else {
                        index += 1;
                    }
                }
                if entries.is_empty() {
                    self.waiters.remove(&key);
                }
            }
        }
        wakers
    }
}

/// Shared gate used to exclude overlapping light-engine cache windows.
///
/// Light worksets can write light data across a full 5x5 cache window. Two
/// worksets whose windows overlap must therefore not run at the same time:
/// chunk-light status work must publish `ChunkStatus::Light` before overlapping
/// work builds its light cache, and queued light updates must not interleave
/// with either operation.
pub(crate) struct LightWorkWindowGate {
    state: SyncMutex<LightWorkWindowGateState>,
}

/// Reservation for one light-engine cache window.
pub(crate) struct LightWorkWindowReservation {
    gate: Arc<LightWorkWindowGate>,
    center: ChunkPos,
}

/// Cancel-safe future waiting to reserve a light-engine cache window.
pub(crate) struct ReserveLightWorkWindow {
    gate: Arc<LightWorkWindowGate>,
    center: ChunkPos,
    waiter_id: Option<u64>,
    acquired: bool,
}

impl Future for ReserveLightWorkWindow {
    type Output = LightWorkWindowReservation;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let center = this.center;
        let mut state = this.gate.state.lock();
        if !state.has_conflict(center) {
            if let Some(id) = this.waiter_id.take() {
                state.remove_waiter(center, id);
            }
            let key = LightWorkWindowGate::bucket_key(center);
            let replaced = state.active_buckets.insert(key, center);
            debug_assert!(replaced.is_none(), "light work bucket already occupied");
            this.acquired = true;
            return Poll::Ready(LightWorkWindowReservation {
                gate: Arc::clone(&this.gate),
                center,
            });
        }

        state.register_or_update_waiter(center, &mut this.waiter_id, cx.waker());
        Poll::Pending
    }
}

impl Drop for ReserveLightWorkWindow {
    fn drop(&mut self) {
        if self.acquired {
            return;
        }
        if let Some(id) = self.waiter_id.take() {
            self.gate.state.lock().remove_waiter(self.center, id);
        }
    }
}

impl LightWorkWindowGate {
    /// Creates an empty light work gate.
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            state: SyncMutex::new(LightWorkWindowGateState::default()),
        }
    }

    /// Reserves the radius-2 light cache window centered on `center`.
    pub(crate) fn reserve_centered(self: &Arc<Self>, center: ChunkPos) -> ReserveLightWorkWindow {
        ReserveLightWorkWindow {
            gate: Arc::clone(self),
            center,
            waiter_id: None,
            acquired: false,
        }
    }

    /// Attempts to reserve the radius-2 light cache window centered on `center`.
    pub(crate) fn try_reserve_centered(
        self: &Arc<Self>,
        center: ChunkPos,
    ) -> Option<LightWorkWindowReservation> {
        let mut state = self.state.lock();
        if state.has_conflict(center) {
            return None;
        }

        let key = Self::bucket_key(center);
        let replaced = state.active_buckets.insert(key, center);
        debug_assert!(replaced.is_none(), "light work bucket already occupied");
        Some(LightWorkWindowReservation {
            gate: Arc::clone(self),
            center,
        })
    }

    const fn bucket_key(pos: ChunkPos) -> BucketKey {
        (
            pos.0.x.div_euclid(LIGHT_WORK_BUCKET_SIZE),
            pos.0.y.div_euclid(LIGHT_WORK_BUCKET_SIZE),
        )
    }

    const fn windows_overlap(left: ChunkPos, right: ChunkPos) -> bool {
        let dx = left.0.x.abs_diff(right.0.x);
        let dz = left.0.y.abs_diff(right.0.y);
        dx <= LIGHT_WORK_CENTER_EXCLUSION_RADIUS as u32
            && dz <= LIGHT_WORK_CENTER_EXCLUSION_RADIUS as u32
    }
}

impl Default for LightWorkWindowGate {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for LightWorkWindowReservation {
    fn drop(&mut self) {
        let wakers = {
            let mut state = self.gate.state.lock();
            let key = LightWorkWindowGate::bucket_key(self.center);
            let removed = state.active_buckets.remove(&key);
            debug_assert_eq!(removed, Some(self.center));
            if removed.is_some() {
                state.take_unblocked_waiters(self.center)
            } else {
                SmallVec::new()
            }
        };

        for waker in wakers {
            waker.wake();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use futures::task::{ArcWake, waker_ref};

    use super::*;

    #[derive(Default)]
    struct WakeCounter(AtomicUsize);

    impl ArcWake for WakeCounter {
        fn wake_by_ref(arc_self: &Arc<Self>) {
            arc_self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn overlapping_windows_cannot_be_reserved_together() {
        let gate = Arc::new(LightWorkWindowGate::new());
        let _first = gate
            .try_reserve_centered(ChunkPos::new(0, 0))
            .expect("first light window should reserve");

        assert!(gate.try_reserve_centered(ChunkPos::new(1, 0)).is_none());
        assert!(gate.try_reserve_centered(ChunkPos::new(4, 4)).is_none());
        assert!(gate.try_reserve_centered(ChunkPos::new(-4, -4)).is_none());
    }

    #[test]
    fn non_overlapping_windows_can_be_reserved_together() {
        let gate = Arc::new(LightWorkWindowGate::new());
        let _first = gate
            .try_reserve_centered(ChunkPos::new(0, 0))
            .expect("first light window should reserve");

        assert!(gate.try_reserve_centered(ChunkPos::new(5, 0)).is_some());
        assert!(gate.try_reserve_centered(ChunkPos::new(0, 5)).is_some());
        assert!(gate.try_reserve_centered(ChunkPos::new(-5, 0)).is_some());
    }

    #[test]
    fn dropping_reservation_releases_window() {
        let gate = Arc::new(LightWorkWindowGate::new());
        let first = gate
            .try_reserve_centered(ChunkPos::new(0, 0))
            .expect("first light window should reserve");

        assert!(gate.try_reserve_centered(ChunkPos::new(1, 0)).is_none());

        drop(first);
        assert!(gate.try_reserve_centered(ChunkPos::new(1, 0)).is_some());
    }

    #[test]
    fn negative_bucket_boundary_excludes_overlapping_centers() {
        let gate = Arc::new(LightWorkWindowGate::new());
        let _first = gate
            .try_reserve_centered(ChunkPos::new(-1, 0))
            .expect("negative boundary window should reserve");

        assert!(gate.try_reserve_centered(ChunkPos::new(3, 0)).is_none());
        assert!(gate.try_reserve_centered(ChunkPos::new(4, 0)).is_some());
    }

    #[test]
    fn release_wakes_only_unblocked_overlapping_waiters() {
        let gate = Arc::new(LightWorkWindowGate::new());
        let first = gate
            .try_reserve_centered(ChunkPos::new(0, 0))
            .expect("first window should reserve");
        let _far = gate
            .try_reserve_centered(ChunkPos::new(10, 0))
            .expect("far window should reserve");
        let _blocker = gate
            .try_reserve_centered(ChunkPos::new(5, 0))
            .expect("adjacent blocker should reserve");

        let near_wake = Arc::new(WakeCounter::default());
        let near_waker = waker_ref(&near_wake);
        let mut near_cx = Context::from_waker(&near_waker);
        let mut near = Box::pin(gate.reserve_centered(ChunkPos::new(-1, 0)));
        assert!(near.as_mut().poll(&mut near_cx).is_pending());

        // Overlaps both (0, 0) and (5, 0), so releasing only (0, 0) must keep it asleep.
        let bridge_wake = Arc::new(WakeCounter::default());
        let bridge_waker = waker_ref(&bridge_wake);
        let mut bridge_cx = Context::from_waker(&bridge_waker);
        let mut bridge = Box::pin(gate.reserve_centered(ChunkPos::new(2, 0)));
        assert!(bridge.as_mut().poll(&mut bridge_cx).is_pending());

        let far_wake = Arc::new(WakeCounter::default());
        let far_waker = waker_ref(&far_wake);
        let mut far_cx = Context::from_waker(&far_waker);
        let mut far_waiter = Box::pin(gate.reserve_centered(ChunkPos::new(11, 0)));
        assert!(far_waiter.as_mut().poll(&mut far_cx).is_pending());

        drop(first);

        assert_eq!(near_wake.0.load(Ordering::Relaxed), 1);
        assert_eq!(bridge_wake.0.load(Ordering::Relaxed), 0);
        assert_eq!(far_wake.0.load(Ordering::Relaxed), 0);

        drop(near);
        drop(bridge);
        drop(far_waiter);
        assert!(gate.state.lock().waiters.is_empty());
    }
}
