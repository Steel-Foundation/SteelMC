//! Reactive chunk generation scheduler.
//!
//! Registered chunks advance one status at a time. Publishing a status counts toward the
//! [`tile::Ring`]s of nearby chunks, and a step becomes runnable once the rings it needs are
//! complete, so nothing polls or awaits its neighbors.
//!
//! [`dag`] holds the state transitions, all under one lock. This module runs the claimed jobs
//! on the generation pool.

mod dag;
#[cfg(test)]
mod tests;
mod tile;

use std::sync::Arc;

use tokio_util::task::task_tracker::TaskTrackerToken;

use steel_utils::{ChunkPos, locks::SyncMutex};

use self::dag::{DagState, DispatchedJob, FinishedJob};
#[cfg(test)]
pub(crate) use self::tile::ReadyStep;
use crate::chunk::{
    chunk_holder::{ChunkHolder, ChunkStepError},
    chunk_holder_cache::ChunkHolderCache,
    chunk_map::ChunkMap,
    status::ChunkStatus,
};

/// Jobs a worker runs before it goes to the back of the generation pool's queue.
///
/// Every world and several one-off scans share that pool, so a worker that kept going until
/// its own world ran out of work would starve them.
const WORKER_JOB_SLICE: usize = 16;

enum NextStep {
    Run(DispatchedJob),
    /// The worker used up its slice while more work is available.
    Yield,
    /// Nothing is runnable and the worker's slot has been given back.
    Retire,
}

/// Drives registered chunks to their target status on the shared generation pool.
pub(crate) struct ChunkGenerationScheduler {
    state: SyncMutex<DagState>,
}

impl ChunkGenerationScheduler {
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            state: SyncMutex::new(DagState::new()),
        }
    }

    #[cfg(feature = "region-generation")]
    pub(crate) fn is_stopped(&self) -> bool {
        self.state.lock().stopped
    }

    /// Registers an active holder or updates its target generation status.
    ///
    /// Failed loads the chunk depends on get another attempt. Returns `true` if the chunk still
    /// has unfinished work toward `target_status`.
    pub(crate) fn register_or_update_chunk(
        &self,
        pos: ChunkPos,
        holder: &Arc<ChunkHolder>,
        target_status: ChunkStatus,
    ) -> bool {
        self.state.lock().register(pos, holder, target_status)
    }

    /// Refreshes the queued priority of an active chunk after its ticket levels changed.
    pub(crate) fn refresh_priority(&self, pos: ChunkPos) {
        self.state.lock().refresh_priority(pos);
    }

    /// Removes an unloading chunk.
    pub(crate) fn unregister_chunk(&self, pos: ChunkPos) {
        self.state.lock().unregister(pos);
    }

    /// Returns whether unfinished generation still depends on the chunk at `pos`.
    pub(crate) fn is_generation_dependency(&self, pos: ChunkPos) -> bool {
        self.state.lock().is_generation_dependency(pos)
    }

    /// Stops new jobs from starting. Jobs already running finish.
    pub(crate) fn stop(&self) {
        self.state.lock().stopped = true;
    }

    /// Resumes starting jobs.
    pub(crate) fn start(&self, chunk_map: &Arc<ChunkMap>) {
        self.update_and_wake(chunk_map, |state| state.stopped = false);
    }

    /// Spawns workers for runnable steps, up to one per generation pool thread.
    pub(crate) fn wake_workers(&self, chunk_map: &Arc<ChunkMap>) {
        self.update_and_wake(chunk_map, |_| {});
    }

    /// Retries failed loads that `status` at `pos` depends on.
    pub(crate) fn retry_failed_loads(
        &self,
        chunk_map: &Arc<ChunkMap>,
        pos: ChunkPos,
        status: ChunkStatus,
    ) {
        self.update_and_wake(chunk_map, |state| state.retry_failed_loads(pos, status));
    }

    /// Retries Light steps that were waiting for an overlapping work window.
    pub(crate) fn on_light_window_released(&self, chunk_map: &Arc<ChunkMap>) {
        self.update_and_wake(chunk_map, DagState::unblock_light);
    }

    fn update_and_wake(&self, chunk_map: &Arc<ChunkMap>, update: impl FnOnce(&mut DagState)) {
        let worker_count = {
            let mut state = self.state.lock();
            update(&mut state);
            if chunk_map.cancel_token.is_cancelled() {
                0
            } else {
                state.reserve_workers(chunk_map.generation_pool.current_num_threads())
            }
        };
        Self::spawn_workers(chunk_map, worker_count);
    }

    fn spawn_workers(chunk_map: &Arc<ChunkMap>, count: usize) {
        for _ in 0..count {
            Self::spawn_worker(Arc::clone(chunk_map), chunk_map.task_tracker.token());
        }
    }

    fn spawn_worker(chunk_map: Arc<ChunkMap>, token: TaskTrackerToken) {
        let pool = Arc::clone(&chunk_map.generation_pool);
        pool.spawn(move || Self::run_worker(chunk_map, token));
    }

    fn run_worker(chunk_map: Arc<ChunkMap>, token: TaskTrackerToken) {
        let mut finished = None;
        let mut jobs_run = 0;
        loop {
            let slice_used = jobs_run >= WORKER_JOB_SLICE;
            match chunk_map
                .generation_scheduler
                .next_step(&chunk_map, finished, slice_used)
            {
                NextStep::Run(job) => finished = Some(Self::run_job(&chunk_map, job)),
                NextStep::Yield => return Self::requeue_worker(chunk_map, token),
                NextStep::Retire => return,
            }
            jobs_run += 1;
        }
    }

    /// Moves a worker behind everything else waiting for the generation pool.
    ///
    /// Rayon runs jobs spawned from its own threads before those queued from outside, so the
    /// worker has to be spawned from another thread to actually give way.
    fn requeue_worker(chunk_map: Arc<ChunkMap>, token: TaskTrackerToken) {
        let runtime = Arc::clone(&chunk_map.chunk_runtime);
        runtime.spawn(async move { Self::spawn_worker(chunk_map, token) });
    }

    /// Records the finished job and picks what the worker does next, under a single lock.
    ///
    /// Giving back the worker slot in the critical section that found no work ensures a
    /// concurrent wake either sees the slot free or has its work found here.
    fn next_step(
        &self,
        chunk_map: &Arc<ChunkMap>,
        finished: Option<FinishedJob>,
        slice_used: bool,
    ) -> NextStep {
        let light_gate = chunk_map.light_work_window_gate();
        let (mut next, new_workers) = {
            let mut state = self.state.lock();
            if let Some(finished) = &finished {
                state.finish_job(finished);
            }

            let next = if chunk_map.cancel_token.is_cancelled() {
                NextStep::Retire
            } else if slice_used && state.has_available_work() {
                NextStep::Yield
            } else {
                state
                    .pop_next_job(light_gate)
                    .map_or(NextStep::Retire, NextStep::Run)
            };
            if matches!(next, NextStep::Retire) {
                state.active_workers -= 1;
                (next, 0)
            } else {
                let max_workers = chunk_map.generation_pool.current_num_threads();
                (next, state.reserve_workers(max_workers))
            }
        };

        // Only armed outside the lock, since releasing an armed window locks the scheduler.
        if let NextStep::Run(job) = &mut next
            && let Some(reservation) = &mut job.light_reservation
        {
            reservation.enable_on_release();
        }
        Self::spawn_workers(chunk_map, new_workers);
        next
    }

    fn run_job(chunk_map: &Arc<ChunkMap>, job: DispatchedJob) -> FinishedJob {
        let DispatchedJob {
            claim,
            status,
            target_status,
            cache,
            light_reservation,
        } = job;
        let holder = claim.holder();

        let step_result = holder.run_step(status, chunk_map, &cache);
        // Neighbors need not wait for the follow-up step or the scheduler.
        drop(light_reservation);
        drop(cache);

        let result = match step_result {
            Ok(reached) => {
                if let Some(next) = Self::follow_up_status(reached)
                    && next <= target_status
                    && !chunk_map.cancel_token.is_cancelled()
                {
                    // The scheduler resumes from the published status if this does not run.
                    let _ = holder.run_step(next, chunk_map, &ChunkHolderCache::empty());
                }
                Ok(())
            }
            Err(ChunkStepError::Disallowed) => Ok(()),
            Err(ChunkStepError::Load(error)) => Err(error),
        };
        FinishedJob { claim, result }
    }

    /// Returns the step that needs nothing beyond what `reached` already required.
    ///
    /// Running it in the same job keeps the chunk in cache and saves a trip through the lock.
    const fn follow_up_status(reached: ChunkStatus) -> Option<ChunkStatus> {
        match reached {
            ChunkStatus::Empty
            | ChunkStatus::StructureReferences
            | ChunkStatus::Features
            | ChunkStatus::Spawn => reached.next(),
            ChunkStatus::StructureStarts
            | ChunkStatus::NoiseBiomes
            | ChunkStatus::Biomes
            | ChunkStatus::Terrain
            | ChunkStatus::InitializeLight
            | ChunkStatus::Light
            | ChunkStatus::Full => None,
        }
    }
}
