//! Pending tasks use Steel's simulation-aware priority. As in Java's
//! `ChunkTaskPriorityQueue`, moving to another priority joins its tail.

use std::collections::BTreeMap;
use std::mem::take;
use std::sync::Arc;

use rustc_hash::FxHashMap;

use steel_utils::ChunkPos;

use super::GenerationTaskPriority;
use crate::chunk::chunk_generation_task::ChunkGenerationTask;

/// What the queue needs to know about a queued payload: its chunk position,
/// whether it was cancelled, and its current priority.
pub(crate) trait GenerationQueueTask {
    fn pos(&self) -> ChunkPos;
    fn is_cancelled(&self) -> bool;
    fn priority(&self) -> GenerationTaskPriority;
}

impl GenerationQueueTask for Arc<ChunkGenerationTask> {
    fn pos(&self) -> ChunkPos {
        self.as_ref().pos
    }

    fn is_cancelled(&self) -> bool {
        self.as_ref().is_cancelled()
    }

    fn priority(&self) -> GenerationTaskPriority {
        GenerationTaskPriority::for_task(self.as_ref())
    }
}

type QueueKey = (GenerationTaskPriority, u64);

/// One pending task per chunk, ordered by priority then arrival at that priority.
pub(crate) struct GenerationTaskQueue<T: GenerationQueueTask> {
    by_priority: BTreeMap<QueueKey, T>,
    by_pos: FxHashMap<ChunkPos, QueueKey>,
    next_seq: u64,
}

impl<T: GenerationQueueTask> GenerationTaskQueue<T> {
    pub(crate) fn new() -> Self {
        Self {
            by_priority: BTreeMap::new(),
            by_pos: FxHashMap::default(),
            next_seq: 0,
        }
    }

    /// Whether no entry is queued at all, including not-yet-purged cancelled ones.
    pub(crate) const fn is_empty(&self) -> bool {
        self.by_priority.is_empty()
    }

    /// Number of queued entries, including cancelled ones awaiting a pop.
    pub(crate) const fn len(&self) -> usize {
        self.by_priority.len()
    }

    /// Enqueues a task, sampling its priority from the payload's current state.
    pub(crate) fn push(&mut self, task: T) {
        let pos = task.pos();
        let key = (task.priority(), self.next_seq);
        self.next_seq = self.next_seq.wrapping_add(1);
        self.by_priority.insert(key, task);
        if let Some(old) = self.by_pos.insert(pos, key) {
            self.by_priority.remove(&old);
        }
    }

    /// Move to the tail only when the effective priority changes.
    pub(crate) fn reprioritize(&mut self, pos: ChunkPos) {
        let Some(&key) = self.by_pos.get(&pos) else {
            return;
        };
        let task = &self.by_priority[&key];
        if !task.is_cancelled() && task.priority() == key.0 {
            return;
        }
        self.by_pos.remove(&pos);
        if let Some(task) = self.by_priority.remove(&key)
            && !task.is_cancelled()
        {
            self.push(task);
        }
    }

    /// Pops the most urgent live task.
    pub(crate) fn pop(&mut self) -> Option<T> {
        loop {
            let (_, task) = self.by_priority.pop_first()?;
            self.by_pos.remove(&task.pos());
            if task.is_cancelled() {
                continue;
            }
            return Some(task);
        }
    }

    /// Drains all pending tasks, including cancelled ones.
    pub(crate) fn drain(&mut self) -> Vec<T> {
        self.by_pos.clear();
        take(&mut self.by_priority).into_values().collect()
    }

    /// Consuming the tree visits entries in priority order without a second sort.
    pub(crate) fn drain_live(&mut self) -> Vec<T> {
        self.by_pos.clear();
        take(&mut self.by_priority)
            .into_values()
            .filter(|task| !task.is_cancelled())
            .collect()
    }
}

impl GenerationTaskQueue<Arc<ChunkGenerationTask>> {
    /// Removes the pending entry for `task` if it is still the queued entry at
    /// its position, so a cancelled task releases its holder cache promptly.
    /// No-ops when the task already started or was superseded.
    ///
    /// Prompt release of a cancelled task's holder cache (its save
    /// dependencies) relies on the callers invoking this at the cancellation
    /// choke points (`reschedule_chunk_task_b`, `begin_chunk_unload`); the
    /// lazy skip in [`GenerationTaskQueue::pop`] is only a fallback that can
    /// leave a cancelled entry pinning its holders until it reaches the front.
    pub(crate) fn remove_task(&mut self, task: &Arc<ChunkGenerationTask>) {
        let pos = task.pos;
        let Some(&key) = self.by_pos.get(&pos) else {
            return;
        };
        let is_current = self
            .by_priority
            .get(&key)
            .is_some_and(|current| Arc::ptr_eq(current, task));
        if is_current {
            self.by_priority.remove(&key);
            self.by_pos.remove(&pos);
        }
    }
}

/// Benchmark drivers that run the real [`GenerationTaskQueue`] against
/// lightweight payloads carrying the same priority key, plus a baseline
/// reproducing the previous `Vec` retain/sort/drain refill. Criterion benches
/// link `steel_core` as an external crate and cannot build the world fixtures
/// real `ChunkGenerationTask`s need, so these drivers let them measure the
/// actual queue structure without one. All-fit drivers expose the drained slice
/// to `black_box`: observing only its length lets LLVM eliminate the Vec drain.
#[cfg(feature = "benchmark-support")]
pub mod benchmark_support {
    use std::hint::black_box;

    use steel_utils::ChunkPos;

    use super::{GenerationQueueTask, GenerationTaskQueue};
    use crate::chunk::chunk_map::GenerationTaskPriority;
    use crate::chunk::chunk_ticket_manager::ChunkTicketLevel;

    /// A lightweight queue payload with a fixed position and priority.
    struct BenchTask {
        pos: ChunkPos,
        priority: GenerationTaskPriority,
    }

    impl GenerationQueueTask for BenchTask {
        fn pos(&self) -> ChunkPos {
            self.pos
        }

        fn is_cancelled(&self) -> bool {
            false
        }

        fn priority(&self) -> GenerationTaskPriority {
            self.priority
        }
    }

    /// Distinct priority levels tasks rotate through, so equal-priority ties
    /// exercise the stable sequence tie-break.
    const PRIORITY_LEVEL_COUNT: usize = 4;

    const fn bench_task(index: usize) -> BenchTask {
        let radius = (index % PRIORITY_LEVEL_COUNT) as u8;
        BenchTask {
            pos: ChunkPos::new(index as i32, 0),
            priority: GenerationTaskPriority::for_levels(
                Some(ChunkTicketLevel::for_full_chunk_radius(radius)),
                None,
            ),
        }
    }

    /// The previous refill algorithm on a `Vec`: purge cancelled tasks, sort by
    /// priority when contended, drain one batch, then record the arrivals that
    /// refill the queue. Returns the total number of tasks drained.
    #[must_use]
    pub fn refill_baseline_vec(queue_size: usize, batch: usize, iterations: usize) -> usize {
        let mut pending: Vec<BenchTask> = (0..queue_size).map(bench_task).collect();
        let mut next_index = queue_size;
        let mut drained = 0;
        for _ in 0..iterations {
            pending.retain(|task| !task.is_cancelled());
            let take = batch.min(pending.len());
            if take < pending.len() {
                pending.sort_by_cached_key(GenerationQueueTask::priority);
            }
            drained += pending.drain(..take).count();
            for _ in 0..batch {
                pending.push(bench_task(next_index));
                next_index += 1;
            }
        }
        black_box(drained)
    }

    /// The incremental queue through the same arrival/refill stream as
    /// [`refill_baseline_vec`].
    #[must_use]
    pub fn refill_incremental_queue(queue_size: usize, batch: usize, iterations: usize) -> usize {
        let mut queue = GenerationTaskQueue::new();
        for index in 0..queue_size {
            queue.push(bench_task(index));
        }
        let mut next_index = queue_size;
        let mut drained = 0;
        for _ in 0..iterations {
            for _ in 0..batch {
                if queue.pop().is_some() {
                    drained += 1;
                }
            }
            for _ in 0..batch {
                queue.push(bench_task(next_index));
                next_index += 1;
            }
        }
        black_box(drained)
    }

    /// Re-prioritizes every queued task once, measuring dynamic-priority
    /// updates on a queue of `queue_size` tasks.
    #[must_use]
    pub fn reprioritize_all(queue_size: usize) -> usize {
        let mut queue = GenerationTaskQueue::new();
        for index in 0..queue_size {
            queue.push(bench_task(index));
        }
        for index in 0..queue_size {
            let pos = ChunkPos::new(index as i32, 0);
            let key = queue.by_pos[&pos];
            if let Some(task) = queue.by_priority.get_mut(&key) {
                task.priority = bench_task(index + 1).priority;
            }
            queue.reprioritize(pos);
        }
        black_box(queue.len())
    }

    /// Prebuilt pending `Vec` for an all-fit baseline measurement.
    pub struct AllFitVec {
        pending: Vec<BenchTask>,
    }

    /// Prebuilt incremental queue for an all-fit measurement.
    pub struct AllFitQueue {
        queue: GenerationTaskQueue<BenchTask>,
    }

    /// Builds the baseline fixture outside the measured drain.
    #[must_use]
    pub fn all_fit_vec_fixture(queue_size: usize) -> AllFitVec {
        AllFitVec {
            pending: (0..queue_size).map(bench_task).collect(),
        }
    }

    /// Builds the incremental-queue fixture outside the measured drain.
    #[must_use]
    pub fn all_fit_queue_fixture(queue_size: usize) -> AllFitQueue {
        let mut queue = GenerationTaskQueue::new();
        for index in 0..queue_size {
            queue.push(bench_task(index));
        }
        AllFitQueue { queue }
    }

    /// Purges cancelled tasks and drains the old `Vec` in insertion order.
    #[must_use]
    pub fn all_fit_vec_drain(fixture: &mut AllFitVec) -> usize {
        fixture.pending.retain(|task| !task.is_cancelled());
        let task_count = fixture.pending.len();
        let drained = fixture.pending.drain(..task_count).collect::<Vec<_>>();
        black_box(drained.as_slice());
        black_box(drained.len())
    }

    /// Drains every task in strict priority order.
    #[must_use]
    pub fn all_fit_queue_priority_drain(fixture: &mut AllFitQueue) -> usize {
        let drained = fixture.queue.drain_live();
        black_box(drained.as_slice());
        black_box(drained.len())
    }
}
