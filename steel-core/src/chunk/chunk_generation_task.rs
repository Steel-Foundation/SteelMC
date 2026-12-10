//! `ChunkGenerationTask` handles the generation process for chunks.
use std::{
    cmp::max,
    future::{Future, poll_fn},
    io, mem,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::Poll,
};

use rayon::ThreadPool;
use rustc_hash::FxHashMap;
use tokio_util::sync::CancellationToken;

use steel_utils::{ChunkPos, locks::SyncMutex};

use crate::chunk::{
    chunk_holder::{ChunkHolder, ChunkSaveDependency},
    chunk_map::ChunkMap,
    chunk_pyramid::{GENERATION_PYRAMID, LOADING_PYRAMID},
    status::ChunkStatus,
};

/// A pre-filled, row-major cache of neighboring chunk holders.
pub struct ChunkHolderCache {
    bounds: CacheBounds,
    entries: ChunkHolderCacheEntries,
}

enum ChunkHolderCacheEntries {
    Scoped(Vec<Arc<ChunkHolder>>),
    // Each guard owns the holder reference and keeps it pinned until the last cache user finishes.
    Pinned(Vec<ChunkSaveDependency>),
}

impl ChunkHolderCache {
    /// Creates a cache for work whose callers already own the holder lifecycle.
    #[must_use]
    pub fn create(
        center_x: i32,
        center_z: i32,
        radius: i32,
        mut factory: impl FnMut(i32, i32) -> Arc<ChunkHolder>,
    ) -> Self {
        let bounds = CacheBounds::new(center_x, center_z, radius);
        let entries = bounds.positions().map(|(x, z)| factory(x, z)).collect();
        Self {
            bounds,
            entries: ChunkHolderCacheEntries::Scoped(entries),
        }
    }

    fn pinned(pos: ChunkPos, radius: i32, holders: &mut GenerationTaskBatch<'_>) -> Self {
        let bounds = CacheBounds::new(pos.0.x, pos.0.y, radius);
        let entries = bounds
            .positions()
            .map(|(x, z)| holders.acquire(ChunkPos::new(x, z)))
            .collect();
        Self {
            bounds,
            entries: ChunkHolderCacheEntries::Pinned(entries),
        }
    }

    /// Gets a reference to a holder by chunk coordinates.
    ///
    /// # Panics
    /// Panics if coordinates are out of bounds.
    #[must_use]
    pub fn get(&self, x: i32, z: i32) -> &Arc<ChunkHolder> {
        let Some(holder) = self.try_get(x, z) else {
            panic!(
                "Out of bounds: ({x}, {z}) vs [({}, {}) to ({}, {})]",
                self.bounds.min_x,
                self.bounds.min_z,
                self.bounds.min_x + self.bounds.size - 1,
                self.bounds.min_z + self.bounds.size - 1
            );
        };
        holder
    }

    /// Gets a reference to a holder by chunk coordinates, if present.
    #[must_use]
    pub fn try_get(&self, x: i32, z: i32) -> Option<&Arc<ChunkHolder>> {
        let rel_x = x - self.bounds.min_x;
        let rel_z = z - self.bounds.min_z;
        if rel_x < 0 || rel_x >= self.bounds.size || rel_z < 0 || rel_z >= self.bounds.size {
            return None;
        }

        let index = (rel_z * self.bounds.size + rel_x) as usize;
        match &self.entries {
            ChunkHolderCacheEntries::Scoped(holders) => holders.get(index),
            ChunkHolderCacheEntries::Pinned(dependencies) => {
                dependencies.get(index).map(ChunkSaveDependency::holder)
            }
        }
    }
}

struct CacheBounds {
    min_x: i32,
    min_z: i32,
    size: i32,
}

impl CacheBounds {
    const fn new(center_x: i32, center_z: i32, radius: i32) -> Self {
        Self {
            min_x: center_x - radius,
            min_z: center_z - radius,
            size: radius * 2 + 1,
        }
    }

    fn positions(&self) -> impl ExactSizeIterator<Item = (i32, i32)> + '_ {
        (0..self.size * self.size).map(|index| {
            (
                self.min_x + index % self.size,
                self.min_z + index / self.size,
            )
        })
    }
}

/// Assembles generation tasks against a single committed holder map before publishing them.
pub(crate) struct GenerationTaskBatch<'a> {
    pub(super) chunk_map: &'a Arc<ChunkMap>,
    pub(super) tasks: Vec<Arc<ChunkGenerationTask>>,
    holders: FxHashMap<ChunkPos, Arc<ChunkHolder>>,
}

impl<'a> GenerationTaskBatch<'a> {
    pub(crate) fn new(chunk_map: &'a Arc<ChunkMap>) -> Self {
        Self {
            chunk_map,
            tasks: Vec::new(),
            holders: FxHashMap::default(),
        }
    }

    pub(crate) fn enqueue(self) {
        // Refill must see the whole batch after the holders install their new tasks.
        if !self.tasks.is_empty() {
            self.chunk_map
                .pending_generation_tasks
                .lock()
                .extend(self.tasks);
        }
    }

    fn acquire(&mut self, pos: ChunkPos) -> ChunkSaveDependency {
        let holder = self.holders.entry(pos).or_insert_with(|| {
            let Some(holder) = self.chunk_map.chunks.read_sync(&pos, |_, holder| Arc::clone(holder)) else {
                panic!("generation dependency {pos:?} has no holder after the loading levels were committed");
            };
            holder
        });
        holder.add_save_dependency()
    }
}

/// Why a scheduled chunk step did not complete.
#[derive(Debug, thiserror::Error)]
pub enum ChunkStepError {
    /// The step was cancelled or its status could not be reached.
    #[error("chunk step unavailable")]
    Unavailable,
    /// Loading the chunk from storage failed.
    #[error(transparent)]
    Load(Arc<io::Error>),
}

/// A pinned future representing a neighbor's readiness.
pub type NeighborReady = Pin<Box<dyn Future<Output = Result<(), ChunkStepError>> + Send + Sync>>;

/// A task responsible for driving a chunk to a target status.
///
/// It works in form of layers. Imagine a pyramid, to get to the top you first need to generate the base layer. And so on.
/// This works in the same way but with chunk dependencies.
///
/// This is achieved using the Generation Pyramid and Loading Pyramid.
///
/// To make sure a chunk is only put through a stage once it uses an atomic with a CAS operation. Loading Pyramid must also be advanced with noop functions so this atomic can be driven forward.
pub struct ChunkGenerationTask {
    /// The chunk map associated with this task.
    pub chunk_map: Arc<ChunkMap>,
    /// The chunk position.
    pub pos: ChunkPos,
    /// The target generation status.
    pub target_status: ChunkStatus,
    /// The status scheduled for generation. Protected by a mutex for safe concurrent access.
    pub scheduled_status: SyncMutex<Option<ChunkStatus>>,
    /// Cancellation token — cancelled when this task should stop.
    pub cancel_token: CancellationToken,
    /// Cheap cancellation flag for scheduler-side filtering.
    cancelled: AtomicBool,
    /// Futures for neighbors. Protected by a mutex.
    pub neighbor_ready: SyncMutex<Vec<NeighborReady>>,
    /// Cache of required chunks.
    pub cache: Arc<ChunkHolderCache>,
    /// Holder for the chunk this task is targeting.
    pub center_holder: Arc<ChunkHolder>,
    /// Whether generation is required for this task.
    pub needs_generation: AtomicBool,
    /// The thread pool to use for generation.
    pub thread_pool: Arc<ThreadPool>,
}

impl ChunkGenerationTask {
    /// Creates a new generation task.
    #[inline]
    pub(crate) fn new(
        pos: ChunkPos,
        target_status: ChunkStatus,
        holders: &mut GenerationTaskBatch<'_>,
        thread_pool: Arc<ThreadPool>,
        cancel_token: CancellationToken,
    ) -> Self {
        let worst_case_radius = GENERATION_PYRAMID
            .get_step_to(target_status)
            .accumulated_dependencies
            .get_radius_of(ChunkStatus::Empty) as i32;

        let cache = ChunkHolderCache::pinned(pos, worst_case_radius, holders);
        let center_holder = Arc::clone(cache.get(pos.0.x, pos.0.y));

        Self {
            chunk_map: Arc::clone(holders.chunk_map),
            pos,
            target_status,
            scheduled_status: SyncMutex::new(None),
            cancel_token,
            cancelled: AtomicBool::new(false),
            neighbor_ready: SyncMutex::new(Vec::new()),
            cache: Arc::new(cache),
            center_holder,
            needs_generation: AtomicBool::new(true),
            thread_pool,
        }
    }

    /// Cancels this task by triggering the cancellation token.
    pub fn cancel(&self) {
        if !self.cancelled.swap(true, Ordering::AcqRel) {
            self.cancel_token.cancel();
        }
    }

    /// Returns whether this task has been explicitly cancelled.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    /// Returns the holder for the chunk this task is targeting.
    pub(crate) const fn center_holder(&self) -> &Arc<ChunkHolder> {
        &self.center_holder
    }

    /// Schedules a chunk for a specific layer.
    ///
    /// # Panics
    /// Panics if generation is required but not expected.
    pub fn schedule_chunk_in_layer(
        &self,
        status: ChunkStatus,
        needs_generation: bool,
        chunk_holder: &Arc<ChunkHolder>,
    ) -> bool {
        let published_status = chunk_holder.published_status();

        let generate;
        if let Some(published_status) = published_status {
            generate = status > published_status;
        } else {
            generate = true;
        }

        let pyramid = if generate {
            &GENERATION_PYRAMID
        } else {
            &LOADING_PYRAMID
        };

        assert!(
            !generate || needs_generation,
            "Generation required but not expected for chunk load"
        );

        if let Some(future) = chunk_holder.apply_step(
            pyramid.get_step_to(status),
            &self.chunk_map,
            &self.cache,
            Arc::clone(&self.thread_pool),
        ) {
            self.neighbor_ready.lock().push(future);
        } else {
            self.cancel();
        }

        true
    }

    /// Schedules tasks for the current layer's neighbors.
    pub fn schedule_layer(&self, status: ChunkStatus, needs_generation: bool) {
        let radius = self.get_radius_for_layer(status, needs_generation);
        // This for loop is inclusive, so if the radius is 0, we will only schedule the center chunk.
        for x in (self.pos.0.x - radius)..=(self.pos.0.x + radius) {
            for y in (self.pos.0.y - radius)..=(self.pos.0.y + radius) {
                let chunk_holder = self.cache.get(x, y);
                if self.is_cancelled()
                    || !self.schedule_chunk_in_layer(status, needs_generation, chunk_holder)
                {
                    return;
                }
            }
        }
    }

    const fn get_radius_for_layer(&self, status: ChunkStatus, needs_generation: bool) -> i32 {
        let pyramid = if needs_generation {
            &GENERATION_PYRAMID
        } else {
            &LOADING_PYRAMID
        };

        pyramid
            .get_step_to(self.target_status)
            .get_accumulated_radius_of(status) as i32
    }

    /// Schedules the next layer of generation dependencies.
    ///
    /// # Panics
    /// Panics if the schedule is invalid.
    pub fn schedule_next_layer(&self) {
        let status_to_schedule = if self.scheduled_status.lock().is_none() {
            ChunkStatus::Empty
        } else if !self.needs_generation.load(Ordering::Relaxed)
            && *self.scheduled_status.lock() == Some(ChunkStatus::Empty)
            && !self.can_load_without_generation()
        {
            self.needs_generation.store(true, Ordering::Relaxed);
            ChunkStatus::Empty
        } else {
            self.scheduled_status
                .lock()
                .expect("Scheduled status missing")
                .next()
                .expect("Next status missing")
        };

        self.schedule_layer(
            status_to_schedule,
            self.needs_generation.load(Ordering::Relaxed),
        );
        self.scheduled_status.lock().replace(status_to_schedule);
    }

    fn can_load_without_generation(&self) -> bool {
        if self.target_status == ChunkStatus::Empty {
            return true;
        }
        let center = self.cache.get(self.pos.0.x, self.pos.0.y);
        let highest_generated_status = center.published_status();

        if let Some(highest_status) = highest_generated_status {
            if highest_status < self.target_status {
                return false;
            }

            let dependencies = &LOADING_PYRAMID
                .get_step_to(self.target_status)
                .accumulated_dependencies;
            let range = dependencies.get_radius() as i32;

            for x in (self.pos.0.x - range)..=(self.pos.0.x + range) {
                for z in (self.pos.0.y - range)..=(self.pos.0.y + range) {
                    let distance = max((self.pos.0.x - x).abs(), (self.pos.0.y - z).abs()) as usize;
                    if let Some(required_status) = dependencies.get(distance) {
                        let neighbor = self.cache.get(x, z);
                        let published = neighbor.published_status();
                        if published < Some(required_status) {
                            return false;
                        }
                    }
                }
            }
            true
        } else {
            false
        }
    }

    /// Runs the generation task loop.
    pub async fn run(self: Arc<Self>) {
        loop {
            let result = tokio::select! {
                () = self.cancel_token.cancelled() => break,
                result = self.wait_for_scheduled_layers() => result,
            };
            if let Err(error) = result {
                self.center_holder
                    .record_generation_load_error(&self, error);
                break;
            }

            if *self.scheduled_status.lock() == Some(self.target_status) {
                break;
            }

            self.schedule_next_layer();
        }
    }

    /// Waits for scheduled neighbor tasks, returning a storage error as soon as one fails.
    pub async fn wait_for_scheduled_layers(&self) -> Result<(), Arc<io::Error>> {
        // Collect all futures first to avoid locking the mutex during await
        let mut futures: Vec<_> = {
            let mut lock = self.neighbor_ready.lock();
            mem::take(&mut *lock)
        };

        if futures.is_empty() {
            return Ok(());
        }

        let mut failed = false;
        poll_fn(|cx| {
            let mut index = 0;
            while index < futures.len() {
                match futures[index].as_mut().poll(cx) {
                    Poll::Ready(Err(ChunkStepError::Load(error))) => {
                        return Poll::Ready(Err(error));
                    }
                    Poll::Ready(result) => {
                        failed |= result.is_err();
                        drop(futures.swap_remove(index));
                    }
                    Poll::Pending => index += 1,
                }
            }

            if futures.is_empty() {
                Poll::Ready(Ok(()))
            } else {
                Poll::Pending
            }
        })
        .await?;

        if failed {
            self.cancel();
        }
        Ok(())
    }
}
