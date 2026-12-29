use std::sync::Arc;

use rustc_hash::{FxHashMap, FxHashSet};

use steel_utils::{ChunkPos, locks::SyncMutex};

use super::PreparedChunkSave;

struct QueuedChunk {
    seq: u64,
    copy: Arc<PreparedChunkSave>,
}

#[derive(Default)]
struct WriteQueueState {
    next_seq: u64,
    chunks: FxHashMap<ChunkPos, QueuedChunk>,
    failed: FxHashSet<ChunkPos>,
}

/// Chunk copies waiting to be written, at most one per position.
///
/// A newer copy replaces an older one, and a copy leaves the queue only once it is on disk.
/// Reads must therefore look here before reading the region file.
#[derive(Default)]
pub(super) struct ChunkWriteQueue {
    state: SyncMutex<WriteQueueState>,
}

impl ChunkWriteQueue {
    pub(super) fn push(&self, copy: PreparedChunkSave) {
        let mut state = self.state.lock();
        let seq = state.next_seq;
        state.next_seq += 1;
        let copy = Arc::new(copy);
        state.chunks.insert(copy.pos, QueuedChunk { seq, copy });
    }

    pub(super) fn contains(&self, pos: ChunkPos) -> bool {
        self.state.lock().chunks.contains_key(&pos)
    }

    /// Returns the queued copy and its sequence number.
    pub(super) fn get(&self, pos: ChunkPos) -> Option<(u64, Arc<PreparedChunkSave>)> {
        let state = self.state.lock();
        let queued = state.chunks.get(&pos)?;
        Some((queued.seq, Arc::clone(&queued.copy)))
    }

    pub(super) fn is_newest(&self, pos: ChunkPos, seq: u64) -> bool {
        self.state
            .lock()
            .chunks
            .get(&pos)
            .is_some_and(|queued| queued.seq == seq)
    }

    /// Drops a written copy, unless a newer one took its place.
    pub(super) fn finish(&self, pos: ChunkPos, seq: u64) {
        let mut state = self.state.lock();
        if state
            .chunks
            .get(&pos)
            .is_some_and(|queued| queued.seq == seq)
        {
            state.chunks.remove(&pos);
        }
    }

    pub(super) fn positions(&self) -> Vec<ChunkPos> {
        self.state.lock().chunks.keys().copied().collect()
    }

    pub(super) fn mark_failed(&self, pos: ChunkPos) {
        self.state.lock().failed.insert(pos);
    }

    /// Takes the positions whose last write failed, for another attempt.
    pub(super) fn take_failed(&self) -> Vec<ChunkPos> {
        self.state.lock().failed.drain().collect()
    }
}
