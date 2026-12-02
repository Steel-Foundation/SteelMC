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
use steel_utils::{ChunkPos, locks::SyncMutex};
use tokio_util::sync::CancellationToken;

use crate::chunk::{
    chunk_holder::{ChunkHolder, ChunkSaveDependency},
    chunk_map::ChunkMap,
    chunk_pyramid::{GENERATION_PYRAMID, LOADING_PYRAMID},
    status::ChunkStatus,
};

/// A pre-filled 2D cache of elements, efficient for async creation.
pub struct StaticCache2D<T> {
    min_x: i32,
    min_z: i32,
    size: i32,
    /// Cache stored in row-major order (Z-then-X).
    cache: Vec<T>,
    /// Pins generation holders until the last user of this cache finishes.
    save_dependencies: Option<Box<[ChunkSaveDependency]>>,
}

impl<T> StaticCache2D<T> {
    /// Creates a `StaticCache2D` by populating it via a factory.
    pub fn create<F>(center_x: i32, center_z: i32, radius: i32, factory: F) -> Self
    where
        F: Fn(i32, i32) -> T + Send + Sync + 'static,
        T: Send + 'static,
    {
        let size = radius * 2 + 1;
        let min_x = center_x - radius;
        let min_z = center_z - radius;
        let cap = (size * size) as usize;
        let size_usize = size as usize;

        let cache: Vec<T> = (0..cap)
            .map(|index| {
                let x_offset = (index % size_usize) as i32;
                let z_offset = (index / size_usize) as i32;
                factory(min_x + x_offset, min_z + z_offset)
            })
            .collect();

        Self {
            min_x,
            min_z,
            size,
            cache,
            save_dependencies: None,
        }
    }

    /// Gets a reference to an element by world coordinates.
    ///
    /// # Panics
    /// Panics if coordinates are out of bounds.
    #[must_use]
    pub fn get(&self, x: i32, z: i32) -> &T {
        let Some(value) = self.try_get(x, z) else {
            panic!(
                "Out of bounds: ({x}, {z}) vs [({}, {}) to ({}, {})]",
                self.min_x,
                self.min_z,
                self.min_x + self.size - 1,
                self.min_z + self.size - 1
            );
        };
        value
    }

    /// Gets a reference to an element by world coordinates.
    #[must_use]
    pub fn try_get(&self, x: i32, z: i32) -> Option<&T> {
        let rel_x = x - self.min_x;
        let rel_z = z - self.min_z;

        if rel_x >= 0 && rel_x < self.size && rel_z >= 0 && rel_z < self.size {
            let index = (rel_z * self.size + rel_x) as usize;
            self.cache.get(index)
        } else {
            None
        }
    }
}

impl StaticCache2D<Arc<ChunkHolder>> {
    fn pin_holders_for_generation(&mut self) {
        self.save_dependencies = Some(
            self.cache
                .iter()
                .map(ChunkHolder::add_save_dependency)
                .collect::<Vec<_>>()
                .into_boxed_slice(),
        );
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
    pub cache: Arc<StaticCache2D<Arc<ChunkHolder>>>,
    /// Holder for the chunk this task is targeting.
    pub center_holder: Arc<ChunkHolder>,
    /// Whether generation is required for this task.
    pub needs_generation: AtomicBool,
    /// The thread pool to use for generation.
    pub thread_pool: Arc<ThreadPool>,
}

impl ChunkGenerationTask {
    /// Creates a new generation task.
    #[must_use]
    #[inline]
    #[expect(
        clippy::missing_panics_doc,
        reason = "panic is unreachable: ThreadPoolBuilder::build only fails on OS thread errors"
    )]
    pub fn new(
        pos: ChunkPos,
        target_status: ChunkStatus,
        chunk_map: Arc<ChunkMap>,
        thread_pool: Arc<ThreadPool>,
        cancel_token: CancellationToken,
    ) -> Self {
        let worst_case_radius = GENERATION_PYRAMID
            .get_step_to(target_status)
            .accumulated_dependencies
            .get_radius_of(ChunkStatus::Empty) as i32;

        let chunk_map_clone = Arc::clone(&chunk_map);
        let mut cache = StaticCache2D::create(pos.0.x, pos.0.y, worst_case_radius, move |x, y| {
            chunk_map_clone
                .chunks
                .read_sync(&ChunkPos::new(x, y), |_, chunk_holder| {
                    Arc::clone(chunk_holder)
                })
                .expect(
                    "update_chunk_level installs a holder for every position granted a \
                     loading level before its neighbors can be scheduled",
                )
        });
        cache.pin_holders_for_generation();
        let center_holder = Arc::clone(cache.get(pos.0.x, pos.0.y));

        Self {
            chunk_map,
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
