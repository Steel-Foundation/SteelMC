//! Scheduling gate for light work cache windows.

use std::{fmt, sync::Arc};

use steel_utils::{
    ChunkPos,
    locks::{AsyncNotify, SyncMutex},
};

use super::LIGHT_CACHE_SECTION_RADIUS;

const LIGHT_WORK_CENTER_EXCLUSION_RADIUS: i32 = LIGHT_CACHE_SECTION_RADIUS * 2;

/// Shared gate excluding overlapping light-engine write windows.
///
/// Light worksets mutate light data only across their inner
/// `(2 * LIGHT_CACHE_SECTION_RADIUS + 1)` square (outer ring reads are limited
/// to immutable section emptiness), so two worksets whose inner write windows
/// overlap must not run concurrently.
pub(crate) struct LightWorkWindowGate {
    active_centers: SyncMutex<Vec<ChunkPos>>,
    released: AsyncNotify,
    on_release: Box<dyn Fn() + Send + Sync>,
}

impl fmt::Debug for LightWorkWindowGate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LightWorkWindowGate")
            .field("active_centers", &self.active_centers)
            .finish_non_exhaustive()
    }
}

/// Reservation for one light-engine cache window.
///
/// Dropping an armed reservation releases the window and synchronously runs the
/// gate's `on_release` callback; callers must not drop it while holding a lock
/// that `on_release` acquires.
#[derive(Debug)]
pub(crate) struct LightWorkWindowReservation {
    gate: Arc<LightWorkWindowGate>,
    center: ChunkPos,
    notify_on_drop: bool,
}

impl LightWorkWindowReservation {
    /// Arms the gate's `on_release` callback on drop.
    ///
    /// Reservations created via [`LightWorkWindowGate::try_reserve_first`] start disarmed so
    /// dropping or unwinding while a scheduler lock is still held cannot re-enter the lock.
    pub(crate) const fn enable_on_release(&mut self) {
        self.notify_on_drop = true;
    }
}

impl LightWorkWindowGate {
    /// Creates a gate that calls `on_release` whenever an armed reservation is dropped.
    #[must_use]
    pub(crate) fn new(on_release: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            active_centers: SyncMutex::new(Vec::new()),
            released: AsyncNotify::new(),
            on_release: Box::new(on_release),
        }
    }

    /// Reserves the first candidate center whose window is free.
    pub(crate) fn try_reserve_first<T>(
        self: &Arc<Self>,
        candidates: impl IntoIterator<Item = (ChunkPos, T)>,
    ) -> Option<(LightWorkWindowReservation, T)> {
        let mut active_centers = self.active_centers.lock();
        let (center, payload) = candidates
            .into_iter()
            .find(|&(center, _)| Self::is_free(&active_centers, center))?;
        active_centers.push(center);
        Some((
            LightWorkWindowReservation {
                gate: Arc::clone(self),
                center,
                notify_on_drop: false,
            },
            payload,
        ))
    }

    /// Reserves the inner light write window centered on `center`.
    pub(crate) async fn reserve_centered(
        self: &Arc<Self>,
        center: ChunkPos,
    ) -> LightWorkWindowReservation {
        self.released
            .wait_until(|| self.try_reserve_centered(center))
            .await
    }

    /// Attempts to reserve the inner light write window centered on `center`.
    pub(crate) fn try_reserve_centered(
        self: &Arc<Self>,
        center: ChunkPos,
    ) -> Option<LightWorkWindowReservation> {
        let (mut reservation, ()) = self.try_reserve_first([(center, ())])?;
        reservation.enable_on_release();
        Some(reservation)
    }

    fn is_free(active_centers: &[ChunkPos], center: ChunkPos) -> bool {
        !active_centers
            .iter()
            .any(|&active| Self::windows_overlap(center, active))
    }

    const fn windows_overlap(left: ChunkPos, right: ChunkPos) -> bool {
        let dx = left.0.x.abs_diff(right.0.x);
        let dz = left.0.y.abs_diff(right.0.y);
        dx <= LIGHT_WORK_CENTER_EXCLUSION_RADIUS as u32
            && dz <= LIGHT_WORK_CENTER_EXCLUSION_RADIUS as u32
    }
}

impl Drop for LightWorkWindowReservation {
    fn drop(&mut self) {
        {
            let mut active_centers = self.gate.active_centers.lock();
            let index = active_centers
                .iter()
                .position(|&center| center == self.center);
            debug_assert!(index.is_some(), "light work reservation missing its center");
            if let Some(index) = index {
                active_centers.swap_remove(index);
            }
        }
        self.gate.released.notify_waiters();
        if self.notify_on_drop {
            (self.gate.on_release)();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// The scheduler drops unused reservations while holding the lock `on_release` takes.
    #[test]
    fn unarmed_reservation_releases_its_window_without_the_callback() {
        let release_calls = Arc::new(AtomicUsize::new(0));
        let calls = Arc::clone(&release_calls);
        let gate = Arc::new(LightWorkWindowGate::new(move || {
            calls.fetch_add(1, Ordering::Relaxed);
        }));
        let center = ChunkPos::new(0, 0);

        let (unarmed, ()) = gate
            .try_reserve_first([(center, ())])
            .expect("window should reserve");
        drop(unarmed);
        assert_eq!(release_calls.load(Ordering::Relaxed), 0);

        let armed = gate
            .try_reserve_centered(center)
            .expect("released window should be reusable");
        drop(armed);
        assert_eq!(release_calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn overlapping_windows_cannot_be_reserved_together() {
        let gate = Arc::new(LightWorkWindowGate::new(|| {}));
        let _first = gate
            .try_reserve_centered(ChunkPos::new(0, 0))
            .expect("first light window should reserve");

        assert!(gate.try_reserve_centered(ChunkPos::new(1, 0)).is_none());
        assert!(gate.try_reserve_centered(ChunkPos::new(2, 2)).is_none());
    }

    #[test]
    fn non_overlapping_windows_can_be_reserved_together() {
        let gate = Arc::new(LightWorkWindowGate::new(|| {}));
        let _first = gate
            .try_reserve_centered(ChunkPos::new(0, 0))
            .expect("first light window should reserve");

        assert!(gate.try_reserve_centered(ChunkPos::new(3, 0)).is_some());
        assert!(gate.try_reserve_centered(ChunkPos::new(0, 3)).is_some());
    }

    #[test]
    fn dropping_reservation_releases_window() {
        let gate = Arc::new(LightWorkWindowGate::new(|| {}));
        let first = gate
            .try_reserve_centered(ChunkPos::new(0, 0))
            .expect("first light window should reserve");

        assert!(gate.try_reserve_centered(ChunkPos::new(1, 0)).is_none());

        drop(first);
        assert!(gate.try_reserve_centered(ChunkPos::new(1, 0)).is_some());
    }
}
