use std::{io, sync::Arc};

use rustc_hash::{FxHashMap, FxHashSet};

use steel_utils::{ChunkPos, locks::SyncMutex};

struct QueuedCopy<T> {
    seq: u64,
    copy: Arc<T>,
}

struct WriteQueueState<T> {
    next_seq: u64,
    copies: FxHashMap<ChunkPos, QueuedCopy<T>>,
    failed: FxHashSet<ChunkPos>,
}

/// Copies waiting to be written to a region file, at most one per position.
///
/// A newer copy replaces an older one, and a copy leaves the queue only once it is written.
/// Reads must therefore look here before reading the region file.
///
/// Writers use the queue while holding a region lock, so its own lock is never held while
/// calling into storage.
pub(crate) struct WriteQueue<T> {
    /// What the copies are, for log messages.
    kind: &'static str,
    state: SyncMutex<WriteQueueState<T>>,
}

impl<T> WriteQueue<T> {
    pub(crate) fn new(kind: &'static str) -> Self {
        Self {
            kind,
            state: SyncMutex::new(WriteQueueState {
                next_seq: 0,
                copies: FxHashMap::default(),
                failed: FxHashSet::default(),
            }),
        }
    }

    pub(crate) fn push(&self, pos: ChunkPos, copy: T) {
        let copy = Arc::new(copy);
        let mut state = self.state.lock();
        let seq = state.next_seq;
        state.next_seq += 1;
        state.copies.insert(pos, QueuedCopy { seq, copy });
    }

    pub(crate) fn contains(&self, pos: ChunkPos) -> bool {
        self.state.lock().copies.contains_key(&pos)
    }

    /// Returns the queued copy and its sequence number.
    pub(crate) fn get(&self, pos: ChunkPos) -> Option<(u64, Arc<T>)> {
        let state = self.state.lock();
        let queued = state.copies.get(&pos)?;
        Some((queued.seq, Arc::clone(&queued.copy)))
    }

    pub(crate) fn len(&self) -> usize {
        self.state.lock().copies.len()
    }

    /// Runs `write` with the queued copy of `pos` and its sequence number, if there is one.
    ///
    /// `write` must store the copy through [`Self::commit`]. A failure is logged, and the copy
    /// stays queued for [`Self::take_failed`].
    pub(crate) fn write(
        &self,
        pos: ChunkPos,
        write: impl FnOnce(u64, &T) -> io::Result<()>,
    ) -> io::Result<()> {
        let Some((seq, copy)) = self.get(pos) else {
            return Ok(());
        };
        let result = write(seq, &copy);
        if let Err(error) = &result {
            tracing::error!(chunk = ?pos, "Failed to save {}: {error}", self.kind);
            self.state.lock().failed.insert(pos);
        }
        result
    }

    /// Calls `write` for every queued position, continuing after failures.
    pub(crate) fn write_all(&self, write: impl Fn(ChunkPos) -> io::Result<()>) -> io::Result<()> {
        let positions: Vec<ChunkPos> = self.state.lock().copies.keys().copied().collect();
        let total = positions.len();
        let failed = positions
            .into_iter()
            .filter(|&pos| write(pos).is_err())
            .count();
        if failed > 0 {
            return Err(io::Error::other(format!(
                "failed to save {failed} of {total} {}(s)",
                self.kind
            )));
        }
        Ok(())
    }

    /// Stores a copy with `store` and drops it from the queue, unless a newer one replaced it.
    ///
    /// Call this under the region lock, so an older copy can never follow a newer one.
    pub(crate) fn commit(
        &self,
        pos: ChunkPos,
        seq: u64,
        store: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        if !self.is_newest(pos, seq) {
            return Ok(());
        }
        store()?;
        let mut state = self.state.lock();
        if state
            .copies
            .get(&pos)
            .is_some_and(|queued| queued.seq == seq)
        {
            state.copies.remove(&pos);
        }
        Ok(())
    }

    fn is_newest(&self, pos: ChunkPos, seq: u64) -> bool {
        self.state
            .lock()
            .copies
            .get(&pos)
            .is_some_and(|queued| queued.seq == seq)
    }

    /// Takes the positions whose last write failed, for another attempt.
    pub(crate) fn take_failed(&self) -> Vec<ChunkPos> {
        self.state.lock().failed.drain().collect()
    }
}
