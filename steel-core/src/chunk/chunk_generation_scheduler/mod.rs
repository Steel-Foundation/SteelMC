//! Reactive 4-ring DAG chunk generation scheduler with flat 32x32 region tiles
//! and pull-based persistent Rayon workers.

mod dag;
#[cfg(test)]
mod tests;
mod tile;

use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use tokio_util::task::task_tracker::TaskTrackerToken;

use steel_utils::{ChunkPos, locks::SyncMutex};

use self::dag::{DagState, DispatchedJob};
#[cfg(test)]
pub(crate) use self::tile::ReadyStep;
use self::tile::{ChunkNode, RegionTile, Ring, local_index, tile_coord};
#[cfg(test)]
use crate::chunk::light::LightWorkWindowGate;
use crate::chunk::{
    chunk_holder::{ChunkHolder, ChunkSaveDependency},
    chunk_holder_cache::ChunkHolderCache,
    chunk_map::ChunkMap,
    chunk_pyramid::GENERATION_PYRAMID,
    status::ChunkStatus,
};

struct InFlightJobGuard<'a> {
    scheduler: &'a ChunkGenerationScheduler,
    pos: ChunkPos,
    job_id: u64,
    holder: Arc<ChunkHolder>,
    armed: bool,
}

impl InFlightJobGuard<'_> {
    const fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for InFlightJobGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let mut state = self.scheduler.state.lock();
            state.record_cancelled(
                self.pos,
                self.job_id,
                &self.holder,
                self.scheduler.is_stopped(),
            );
        }
    }
}

struct WorkerExitGuard<'a> {
    scheduler: &'a ChunkGenerationScheduler,
    armed: bool,
    _token: TaskTrackerToken,
}

impl WorkerExitGuard<'_> {
    const fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for WorkerExitGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let mut state = self.scheduler.state.lock();
            state.active_workers = state.active_workers.saturating_sub(1);
        }
    }
}

/// Reactive 4-ring DAG scheduler driving chunk generation across persistent Rayon workers.
pub(crate) struct ChunkGenerationScheduler {
    state: SyncMutex<DagState>,
    stopped: AtomicBool,
}

impl ChunkGenerationScheduler {
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            state: SyncMutex::new(DagState::new()),
            stopped: AtomicBool::new(false),
        }
    }

    #[inline]
    pub(crate) fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    /// Registers an active holder or updates its target generation status.
    ///
    /// Returns `true` if the chunk still has unfinished work toward `target_status`.
    pub(crate) fn register_or_update_chunk(
        &self,
        pos: ChunkPos,
        holder: &Arc<ChunkHolder>,
        target_status: ChunkStatus,
    ) -> bool {
        let mut state = self.state.lock();
        let tc = tile_coord(pos.0.x, pos.0.y);
        let idx = local_index(pos.0.x, pos.0.y);
        let published = holder.published_status();
        let desired_mask = Ring::mask_for_status(published);
        let detached_job = state.take_detached_in_flight(pos, holder);

        let (added_mask, needs_work, check_neighbor_error, cleared_own_error) = {
            let stopped = self.is_stopped();
            let DagState {
                tiles,
                ready,
                ready_light,
                failed_empty_count,
                ..
            } = &mut *state;
            let tile = tiles.entry(tc).or_insert_with(RegionTile::new_boxed);

            if let Some(node) = tile.node_mut(idx) {
                debug_assert!(
                    Arc::ptr_eq(&node.holder, holder),
                    "active DAG node replaced without unregistering previous holder"
                );
                let target_changed = target_status != node.target_status;
                let mut cleared_own_error = false;
                if target_status > node.target_status && node.load_error.take().is_some() {
                    *failed_empty_count = failed_empty_count.saturating_sub(1);
                    cleared_own_error = true;
                }
                if target_changed && node.load_error.is_none() {
                    // Re-evaluate propagated neighbor errors for the new target radius.
                    node.holder.clear_generation_load_error();
                }
                node.target_status = target_status;
                if published > node.published_status {
                    node.published_status = published;
                }
                let added = desired_mask & !node.contributed_rings;
                node.contributed_rings |= added;
                node.sync_pending_save_dependency(stopped);
                DagState::remove_queued_step(ready, ready_light, node);
                let needs_work = node.has_unfinished_work();
                (
                    added,
                    needs_work,
                    target_changed && needs_work,
                    cleared_own_error,
                )
            } else {
                let mut node = ChunkNode {
                    holder: Arc::clone(holder),
                    target_status,
                    published_status: published,
                    contributed_rings: desired_mask,
                    in_flight_job: detached_job,
                    queued: None,
                    pending_save_dependency: None,
                    load_error: None,
                };
                node.sync_pending_save_dependency(stopped);
                let needs_work = node.has_unfinished_work();
                tile.insert_node(idx, node);
                (desired_mask, needs_work, needs_work, false)
            }
        };

        if cleared_own_error {
            state.refresh_dependent_load_errors(pos);
        }

        if added_mask != 0 {
            state.add_ring_contributions(pos, added_mask);
        }

        if check_neighbor_error
            && let Some(error) = state.find_neighbor_load_error(pos, target_status)
        {
            holder.record_generation_load_error(error);
        }

        {
            let DagState {
                tiles,
                ready,
                ready_light,
                light_blocked,
                ..
            } = &mut *state;
            if let Some(tile) = tiles.get_mut(&tc) {
                DagState::enqueue_node_if_ready(tile, idx, pos, ready, ready_light, light_blocked);
            }
        }

        needs_work
    }

    /// Refreshes the queued priority of an active chunk (e.g. after simulation level changes).
    pub(crate) fn refresh_priority(&self, pos: ChunkPos) {
        let mut state = self.state.lock();
        let tc = tile_coord(pos.0.x, pos.0.y);
        let idx = local_index(pos.0.x, pos.0.y);
        let DagState {
            tiles,
            ready,
            ready_light,
            light_blocked,
            ..
        } = &mut *state;
        let Some(tile) = tiles.get_mut(&tc) else {
            return;
        };
        if let Some(node) = tile.node_mut(idx)
            && node.queued.is_some()
        {
            DagState::remove_queued_step(ready, ready_light, node);
            DagState::enqueue_node_if_ready(tile, idx, pos, ready, ready_light, light_blocked);
        }
    }

    /// Removes an unloading chunk from the DAG and subtracts its ring contributions.
    pub(crate) fn unregister_chunk(&self, pos: ChunkPos) {
        let mut state = self.state.lock();
        let tc = tile_coord(pos.0.x, pos.0.y);
        let idx = local_index(pos.0.x, pos.0.y);

        let removed_node = {
            let DagState {
                tiles,
                ready,
                ready_light,
                failed_empty_count,
                ..
            } = &mut *state;
            let Some(tile) = tiles.get_mut(&tc) else {
                return;
            };
            let Some(mut node) = tile.take_node(idx) else {
                return;
            };
            DagState::remove_queued_step(ready, ready_light, &mut node);
            if node.load_error.is_some() {
                *failed_empty_count = failed_empty_count.saturating_sub(1);
            }
            if tile.is_empty() {
                tiles.remove(&tc);
            }
            node
        };

        let had_load_error = removed_node.load_error.is_some();
        let contributed = removed_node.contributed_rings;
        if let Some(job_id) = removed_node.in_flight_job {
            state
                .detached_in_flight
                .entry(pos)
                .or_default()
                .push((removed_node.holder, job_id));
        }
        if contributed != 0 {
            state.remove_ring_contributions(pos, contributed);
        }
        if had_load_error {
            state.refresh_dependent_load_errors(pos);
        }
    }

    /// Pauses background worker dispatch and releases pending (non-in-flight) save dependencies.
    pub(crate) fn stop(&self) {
        let mut state = self.state.lock();
        self.stopped.store(true, Ordering::Release);
        for tile in state.tiles.values_mut() {
            tile.for_each_node_mut(|node| {
                node.pending_save_dependency = None;
            });
        }
    }

    /// Resumes background worker dispatch and wakes workers if runnable work is queued.
    pub(crate) fn start(&self, chunk_map: &Arc<ChunkMap>) {
        let spawn_count = {
            let mut state = self.state.lock();
            self.stopped.store(false, Ordering::Release);
            state.light_blocked = false;
            for tile in state.tiles.values_mut() {
                tile.for_each_node_mut(|node| {
                    node.sync_pending_save_dependency(false);
                });
            }
            let max_workers = chunk_map.generation_pool.current_num_threads().max(1);
            state.workers_to_spawn(max_workers, false)
        };
        Self::spawn_workers(chunk_map, spawn_count);
    }

    /// Spawns persistent Rayon workers up to `generation_pool` thread count if work is ready.
    pub(crate) fn wake_workers(&self, chunk_map: &Arc<ChunkMap>) {
        if self.is_stopped() || chunk_map.cancel_token.is_cancelled() {
            return;
        }
        let max_workers = chunk_map.generation_pool.current_num_threads().max(1);
        let spawn_count = self
            .state
            .lock()
            .workers_to_spawn(max_workers, self.is_stopped());
        Self::spawn_workers(chunk_map, spawn_count);
    }

    /// Clears light-gate contention state and wakes workers if Light jobs are waiting.
    pub(crate) fn on_light_window_released(&self, chunk_map: &Arc<ChunkMap>) {
        let max_workers = chunk_map.generation_pool.current_num_threads().max(1);
        let spawn_count = {
            let mut state = self.state.lock();
            state.light_blocked = false;
            let stopped = self.is_stopped();
            if stopped || chunk_map.cancel_token.is_cancelled() || state.ready_light.is_empty() {
                0
            } else {
                state.workers_to_spawn(max_workers, stopped)
            }
        };
        Self::spawn_workers(chunk_map, spawn_count);
    }

    fn spawn_workers(chunk_map: &Arc<ChunkMap>, count: usize) {
        for _ in 0..count {
            let map = Arc::clone(chunk_map);
            let token = chunk_map.task_tracker.token();
            chunk_map.generation_pool.spawn(move || {
                map.generation_scheduler.worker_loop(&map, token);
            });
        }
    }

    fn worker_loop(&self, chunk_map: &Arc<ChunkMap>, token: TaskTrackerToken) {
        let mut guard = WorkerExitGuard {
            scheduler: self,
            armed: true,
            _token: token,
        };

        let mut current = self.pop_initial_job(chunk_map, &mut guard);
        while let Some(job) = current {
            if chunk_map.cancel_token.is_cancelled() {
                let cancelled = JobOutcome {
                    pos: job.pos,
                    job_id: job.job_id,
                    holder: job.holder,
                    center_save_dependency: job.center_save_dependency,
                    kind: JobOutcomeKind::Cancelled,
                };
                drop(job.light_reservation);
                drop(job.cache);
                current = self.complete_job_and_pop_next(chunk_map, cancelled, &mut guard);
                continue;
            }

            let mut job_guard = InFlightJobGuard {
                scheduler: self,
                pos: job.pos,
                job_id: job.job_id,
                holder: Arc::clone(&job.holder),
                armed: true,
            };
            let outcome = self.execute_job(chunk_map, job);
            job_guard.disarm();
            current = self.complete_job_and_pop_next(chunk_map, outcome, &mut guard);
        }
    }

    fn pop_initial_job(
        &self,
        chunk_map: &Arc<ChunkMap>,
        guard: &mut WorkerExitGuard<'_>,
    ) -> Option<DispatchedJob> {
        let light_gate = chunk_map.light_work_window_gate();
        let mut job = {
            let mut state = self.state.lock();
            let stopped = self.is_stopped();
            let job = if stopped || chunk_map.cancel_token.is_cancelled() {
                None
            } else {
                state.pop_next_job(&light_gate, stopped)
            };
            if job.is_none() {
                // Decrement under the same lock that observed an empty queue so a concurrent
                // `wake_workers` cannot miss this worker's exit.
                state.active_workers = state.active_workers.saturating_sub(1);
                guard.disarm();
            }
            job
        };
        if let Some(reservation) = job.as_mut().and_then(|job| job.light_reservation.as_mut()) {
            reservation.enable_on_release();
        }
        job
    }

    fn execute_job(&self, chunk_map: &Arc<ChunkMap>, job: DispatchedJob) -> JobOutcome {
        let DispatchedJob {
            pos,
            job_id,
            status,
            target_status,
            holder,
            cache,
            center_save_dependency,
            light_reservation,
        } = job;

        let mut completed_status = if status == ChunkStatus::Empty {
            match holder.execute_empty_step_sync(chunk_map) {
                Ok(published) => published,
                Err(Some(error)) => {
                    return JobOutcome {
                        pos,
                        job_id,
                        holder,
                        center_save_dependency,
                        kind: JobOutcomeKind::LoadError(error),
                    };
                }
                Err(None) => {
                    return JobOutcome {
                        pos,
                        job_id,
                        holder,
                        center_save_dependency,
                        kind: JobOutcomeKind::Cancelled,
                    };
                }
            }
        } else {
            let step = GENERATION_PYRAMID.get_step_to(status);
            if !holder.execute_generated_step_sync(step, chunk_map, &cache) {
                return JobOutcome {
                    pos,
                    job_id,
                    holder,
                    center_save_dependency,
                    kind: JobOutcomeKind::Cancelled,
                };
            }
            status
        };

        // Release neighbor cache and light exclusion window immediately after the stage finishes
        // so adjacent chunks can proceed without waiting for fusion or scheduler handoff.
        drop(light_reservation);
        drop(cache);

        // Back-to-back zero-radius stage fusion keeps the chunk hot in L1/L2 cache and avoids
        // intermediate scheduler lock acquisitions for stages that contribute no new rings.
        let fused_next = match completed_status {
            ChunkStatus::Empty => Some(ChunkStatus::StructureStarts),
            ChunkStatus::StructureReferences => Some(ChunkStatus::Biomes),
            ChunkStatus::Features => Some(ChunkStatus::InitializeLight),
            ChunkStatus::Spawn => Some(ChunkStatus::Full),
            _ => None,
        };
        if let Some(next_status) = fused_next
            && next_status <= target_status
            && !self.is_stopped()
            && !chunk_map.cancel_token.is_cancelled()
            && !holder.is_status_disallowed(next_status)
        {
            let empty_cache = ChunkHolderCache::empty();
            let step = GENERATION_PYRAMID.get_step_to(next_status);
            if holder.execute_generated_step_sync(step, chunk_map, &empty_cache) {
                completed_status = next_status;
            }
        }

        JobOutcome {
            pos,
            job_id,
            holder,
            center_save_dependency,
            kind: JobOutcomeKind::Published(completed_status),
        }
    }

    fn complete_job_and_pop_next(
        &self,
        chunk_map: &Arc<ChunkMap>,
        outcome: JobOutcome,
        guard: &mut WorkerExitGuard<'_>,
    ) -> Option<DispatchedJob> {
        let JobOutcome {
            pos,
            job_id,
            holder,
            center_save_dependency,
            kind,
        } = outcome;
        let light_gate = chunk_map.light_work_window_gate();
        let max_workers = chunk_map.generation_pool.current_num_threads().max(1);
        let cancelled = chunk_map.cancel_token.is_cancelled();

        let (mut next_job, spawn_count) = {
            let mut state = self.state.lock();
            let stopped = self.is_stopped();
            match kind {
                JobOutcomeKind::Published(completed_status) => {
                    state.record_published(pos, job_id, &holder, completed_status, stopped);
                }
                JobOutcomeKind::LoadError(error) => {
                    state.record_load_error(pos, job_id, &holder, &error);
                }
                JobOutcomeKind::Cancelled => {
                    state.record_cancelled(pos, job_id, &holder, stopped);
                }
            }

            let next_job = if cancelled {
                None
            } else {
                state.pop_next_job(&light_gate, stopped)
            };

            let spawn_count = if next_job.is_none() || cancelled {
                if next_job.is_none() {
                    state.active_workers = state.active_workers.saturating_sub(1);
                    guard.disarm();
                }
                0
            } else {
                state.workers_to_spawn(max_workers, stopped)
            };

            (next_job, spawn_count)
        };

        if let Some(reservation) = next_job
            .as_mut()
            .and_then(|job| job.light_reservation.as_mut())
        {
            reservation.enable_on_release();
        }
        drop(center_save_dependency);
        Self::spawn_workers(chunk_map, spawn_count);
        next_job
    }

    #[cfg(test)]
    pub(crate) fn pop_next_job_for_test(
        &self,
        light_gate: &Arc<LightWorkWindowGate>,
    ) -> Option<DispatchedJob> {
        let mut job = {
            let mut state = self.state.lock();
            state.pop_next_job(light_gate, false)
        };
        if let Some(reservation) = job.as_mut().and_then(|job| job.light_reservation.as_mut()) {
            reservation.enable_on_release();
        }
        job
    }

    #[cfg(test)]
    pub(crate) fn build_cache_for_test(
        &self,
        pos: ChunkPos,
        status: ChunkStatus,
        holder: &ChunkHolder,
    ) -> Option<Arc<ChunkHolderCache>> {
        let state = self.state.lock();
        DagState::build_step_cache(&state.tiles, pos, status, holder)
    }

    #[cfg(test)]
    pub(crate) fn tile_count_for_test(&self) -> usize {
        self.state.lock().tiles.len()
    }
}

struct JobOutcome {
    pos: ChunkPos,
    job_id: u64,
    holder: Arc<ChunkHolder>,
    center_save_dependency: ChunkSaveDependency,
    kind: JobOutcomeKind,
}

enum JobOutcomeKind {
    Published(ChunkStatus),
    LoadError(Arc<io::Error>),
    Cancelled,
}
