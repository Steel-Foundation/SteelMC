//! Scheduling gate for light work cache windows.

use std::{
    fmt,
    sync::{Arc, OnceLock},
};

use tokio::sync::Notify;

use steel_utils::{ChunkPos, locks::SyncMutex};

use super::LIGHT_CACHE_RADIUS;

const LIGHT_WORK_CENTER_EXCLUSION_RADIUS: i32 = LIGHT_CACHE_RADIUS * 2;

/// Shared gate excluding overlapping light-engine cache windows.
///
/// Light worksets write across a `(2 * LIGHT_CACHE_RADIUS + 1)` square, so two
/// worksets whose windows overlap must not run concurrently.
pub(crate) struct LightWorkWindowGate {
    active_centers: SyncMutex<Vec<ChunkPos>>,
    released: Notify,
    on_release: OnceLock<Box<dyn Fn() + Send + Sync>>,
}

impl fmt::Debug for LightWorkWindowGate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LightWorkWindowGate")
            .field("active_centers", &self.active_centers)
            .field("has_on_release", &self.on_release.get().is_some())
            .finish_non_exhaustive()
    }
}

/// Reservation for one light-engine cache window.
///
/// Dropping an active reservation releases the window and synchronously runs the
/// gate's `on_release` callback; callers must not drop it while holding a lock
/// that `on_release` acquires.
#[derive(Debug)]
pub(crate) struct LightWorkWindowReservation {
    gate: Arc<LightWorkWindowGate>,
    center: ChunkPos,
    active: bool,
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

    /// Releases the window without invoking `on_release`, for reservations
    /// aborted before work starts while holding a scheduler lock.
    pub(crate) fn abort(mut self) {
        if self.active {
            self.active = false;
            self.release_inner(false);
        }
    }

    fn release_inner(&self, run_callback: bool) {
        let removed = {
            let mut active_centers = self.gate.active_centers.lock();
            if let Some(index) = active_centers
                .iter()
                .position(|&center| center == self.center)
            {
                active_centers.swap_remove(index);
                true
            } else {
                false
            }
        };

        debug_assert!(removed, "light work reservation missing active center");
        if removed {
            self.gate.released.notify_waiters();
            if run_callback && let Some(callback) = self.gate.on_release.get() {
                callback();
            }
        }
    }
}

impl LightWorkWindowGate {
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            active_centers: SyncMutex::new(Vec::new()),
            released: Notify::new(),
            on_release: OnceLock::new(),
        }
    }

    /// Registers a one-time callback invoked synchronously inside
    /// [`LightWorkWindowReservation::drop`] when a window is released.
    pub(crate) fn init_on_release(&self, make: impl FnOnce() -> Box<dyn Fn() + Send + Sync>) {
        let _ = self.on_release.get_or_init(make);
    }

    /// Acquires `active_centers` once, asks `pick` to select a non-overlapping candidate,
    /// and reserves that center if one is returned.
    pub(crate) fn try_reserve_first<T>(
        self: &Arc<Self>,
        pick: impl FnOnce(&[ChunkPos]) -> Option<(ChunkPos, T)>,
    ) -> Option<(LightWorkWindowReservation, T)> {
        let mut active_centers = self.active_centers.lock();
        let (center, payload) = pick(&active_centers)?;
        debug_assert!(
            !active_centers
                .iter()
                .any(|&active| Self::windows_overlap(center, active)),
            "selected light candidate overlaps an active light window"
        );
        active_centers.push(center);
        Some((
            LightWorkWindowReservation {
                gate: Arc::clone(self),
                center,
                active: true,
                notify_on_drop: false,
            },
            payload,
        ))
    }

    /// Reserves the `LIGHT_CACHE_RADIUS` window centered on `center`.
    pub(crate) async fn reserve_centered(
        self: &Arc<Self>,
        center: ChunkPos,
    ) -> LightWorkWindowReservation {
        loop {
            let released = self.released.notified();
            tokio::pin!(released);
            released.as_mut().enable();
            if let Some(reservation) = self.try_reserve_centered(center) {
                return reservation;
            }
            released.await;
        }
    }

    /// Attempts to reserve the `LIGHT_CACHE_RADIUS` window centered on `center`.
    pub(crate) fn try_reserve_centered(
        self: &Arc<Self>,
        center: ChunkPos,
    ) -> Option<LightWorkWindowReservation> {
        let mut active_centers = self.active_centers.lock();
        if active_centers
            .iter()
            .any(|&active| Self::windows_overlap(center, active))
        {
            return None;
        }

        active_centers.push(center);
        Some(LightWorkWindowReservation {
            gate: Arc::clone(self),
            center,
            active: true,
            notify_on_drop: true,
        })
    }

    pub(crate) const fn windows_overlap(left: ChunkPos, right: ChunkPos) -> bool {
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
        if self.active {
            self.active = false;
            self.release_inner(self.notify_on_drop);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlapping_windows_cannot_be_reserved_together() {
        let gate = Arc::new(LightWorkWindowGate::new());
        let _first = gate
            .try_reserve_centered(ChunkPos::new(0, 0))
            .expect("first light window should reserve");

        assert!(gate.try_reserve_centered(ChunkPos::new(1, 0)).is_none());
        assert!(gate.try_reserve_centered(ChunkPos::new(4, 4)).is_none());
    }

    #[test]
    fn non_overlapping_windows_can_be_reserved_together() {
        let gate = Arc::new(LightWorkWindowGate::new());
        let _first = gate
            .try_reserve_centered(ChunkPos::new(0, 0))
            .expect("first light window should reserve");

        assert!(gate.try_reserve_centered(ChunkPos::new(5, 0)).is_some());
        assert!(gate.try_reserve_centered(ChunkPos::new(0, 5)).is_some());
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
}
