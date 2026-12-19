//! Incremental priority queue for pending chunk generation tasks.
//!
//! Replaces the per-refill `retain` + full `sort_by_cached_key` + `drain` with
//! incremental operations. Its scheduling semantics are:
//! - the most urgent task (lowest [`GenerationTaskPriority`]) pops first;
//! - equal-priority tasks pop in FIFO enqueue order, because each entry keeps
//!   the monotonically increasing sequence assigned at enqueue;
//! - a queued task is re-prioritized when its holder's ticket levels change,
//!   keeping its original enqueue seniority, and cancelled tasks never run.
//!
//! This preserves the started task set, but not every historical tie order:
//! after an earlier contended refill or a cancelled-inflated queue length, the
//! old remaining `Vec` could have a different order from original enqueue order.
//!
//! This does not mirror vanilla's `ChunkTaskPriorityQueue` exactly; the
//! intentional differences are:
//! - Vanilla `resortChunkTasks` removes a chunk from the old priority's
//!   insertion-ordered map and re-inserts it into the target priority's map,
//!   giving a not-already-present chunk a fresh tail position (it loses
//!   seniority). Steel instead keeps the original enqueue seniority across
//!   re-prioritization. This matches a stable sort of a freshly insertion-ordered
//!   queue, but not necessarily the tie order left by earlier contended sorts.
//! - Steel orders by the simulation-aware [`GenerationTaskPriority`] rather
//!   than vanilla's single per-chunk queue level.
//! - An all-fit refill (every queued task starts) drains the latest live entries
//!   in enqueue order via [`GenerationTaskQueue::drain_insertion_order`]. This
//!   preserves the old fast path on a freshly insertion-ordered queue; after
//!   earlier contention or cancelled entries, the old remaining `Vec` order can
//!   differ. Vanilla always pops in strict priority order.
//!
//! Priorities are sampled from the payload at enqueue and re-sampled by
//! [`GenerationTaskQueue::reprioritize`] on the production level-change paths,
//! so a stored priority never lags the holder state there.
//!
//! The queue is generic over the payload so benchmarks can drive the ordering
//! logic with lightweight entries; production uses `Arc<ChunkGenerationTask>`.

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

/// Queue key: `(priority, enqueue sequence)`. A lower priority value is more
/// urgent; a lower sequence breaks equal-priority ties toward the earlier
/// enqueue, which keeps the ordering stable.
type QueueKey = (GenerationTaskPriority, u64);

/// A pending-generation queue with incremental push/pop/re-prioritize.
///
/// `by_priority` holds every enqueued entry ordered by [`QueueKey`];
/// `by_pos` indexes the latest entry per chunk position so a level change or
/// a cancellation can find and update or remove exactly that entry. Entries
/// superseded by a newer enqueue for the same position stay in `by_priority`
/// until they reach the front and are skipped, so removal is amortized O(log
/// n) instead of a full-queue retain.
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
        // A newer enqueue for the same position supersedes any older entry,
        // which the pop loop then skips as stale.
        self.by_pos.insert(pos, key);
    }

    /// Re-samples the priority of the pending task at `pos`, preserving its
    /// original enqueue sequence so the equal-priority order stays stable.
    /// No-ops when no live task is queued at `pos`.
    pub(crate) fn reprioritize(&mut self, pos: ChunkPos) {
        let Some(&old_key) = self.by_pos.get(&pos) else {
            return;
        };
        let Some(task) = self.by_priority.remove(&old_key) else {
            // The entry was already popped; drop the stale index entry.
            self.by_pos.remove(&pos);
            return;
        };
        if task.is_cancelled() {
            self.by_pos.remove(&pos);
            return;
        }
        let new_key = (task.priority(), old_key.1);
        self.by_priority.insert(new_key, task);
        self.by_pos.insert(pos, new_key);
    }

    /// Pops the most urgent live task, skipping cancelled and superseded
    /// entries. Returns `None` when no live task remains.
    pub(crate) fn pop(&mut self) -> Option<T> {
        loop {
            let (key, task) = self.by_priority.pop_first()?;
            let pos = task.pos();
            if self.by_pos.get(&pos) != Some(&key) {
                // Superseded by a newer entry for this position; the index
                // still points at that newer entry, so leave it alone.
                continue;
            }
            self.by_pos.remove(&pos);
            if task.is_cancelled() {
                continue;
            }
            return Some(task);
        }
    }

    /// Drains every queued entry, including cancelled and superseded ones.
    pub(crate) fn drain(&mut self) -> Vec<T> {
        self.by_pos.clear();
        take(&mut self.by_priority).into_values().collect()
    }

    /// Drains every live task in insertion (enqueue) order, dropping cancelled
    /// and superseded entries.
    ///
    /// Used by the all-fit refill fast path, which historically skipped the
    /// priority sort and drained the pending list in its current `Vec` order.
    /// On a freshly insertion-ordered queue this is the same order; after an
    /// earlier contended sort it can differ. Entries here are ordered by their
    /// enqueue sequence, so re-prioritized tasks keep their original seniority.
    /// Costs O(n log n) for the sequence sort while holding the queue lock; the
    /// all-fit path only runs when the whole queue fits in the free slots.
    pub(crate) fn drain_insertion_order(&mut self) -> Vec<T> {
        let by_pos = take(&mut self.by_pos);
        let mut live: Vec<(u64, T)> = take(&mut self.by_priority)
            .into_iter()
            .filter(|(key, task)| by_pos.get(&task.pos()) == Some(key) && !task.is_cancelled())
            .map(|(key, task)| (key.1, task))
            .collect();
        live.sort_by_key(|(seq, _)| *seq);
        live.into_iter().map(|(_, task)| task).collect()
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
            queue.reprioritize(ChunkPos::new(index as i32, 0));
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
        let mut drained = Vec::new();
        while let Some(task) = fixture.queue.pop() {
            drained.push(task);
        }
        black_box(drained.as_slice());
        black_box(drained.len())
    }

    /// Drains every live task in insertion order.
    #[must_use]
    pub fn all_fit_queue_insertion_drain(fixture: &mut AllFitQueue) -> usize {
        let drained = fixture.queue.drain_insertion_order();
        black_box(drained.as_slice());
        black_box(drained.len())
    }
}
