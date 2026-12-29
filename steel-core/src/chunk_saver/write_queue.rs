use std::{
    io,
    sync::Arc,
    time::{Duration, Instant},
};

use rustc_hash::{FxHashMap, FxHashSet};

use steel_utils::{ChunkPos, locks::SyncMutex};

/// How long failed writes wait before another attempt, and the least time between reports.
///
/// Unload passes run every tick. Retrying that often on a full disk would only burn CPU on
/// compression and flood the log.
const RETRY_INTERVAL: Duration = Duration::from_secs(5);

struct QueuedCopy<T> {
    seq: u64,
    copy: Arc<T>,
}

struct WriteQueueState<T> {
    next_seq: u64,
    copies: FxHashMap<ChunkPos, QueuedCopy<T>>,
    /// Queued positions whose last write failed.
    failed: FxHashSet<ChunkPos>,
    retry_at: Option<Instant>,
    next_report: Option<Instant>,
}

impl<T> WriteQueueState<T> {
    /// Remembers a failed write. Returns how many copies are failing if a report is due.
    fn record_failure(&mut self, pos: ChunkPos, now: Instant) -> Option<usize> {
        // Another thread may have written the copy after this attempt failed.
        if !self.copies.contains_key(&pos) {
            return None;
        }
        if self.failed.is_empty() {
            self.retry_at = Some(now + RETRY_INTERVAL);
        }
        self.failed.insert(pos);
        if self.next_report.is_some_and(|at| now < at) {
            return None;
        }
        self.next_report = Some(now + RETRY_INTERVAL);
        Some(self.failed.len())
    }

    /// Drops a written copy. Returns whether that was the last failing one.
    fn remove_written(&mut self, pos: ChunkPos) -> bool {
        self.copies.remove(&pos);
        let recovered = self.failed.remove(&pos) && self.failed.is_empty();
        if recovered {
            self.next_report = None;
        }
        recovered
    }

    fn take_due_retries(&mut self, now: Instant) -> Vec<ChunkPos> {
        if self.failed.is_empty() || self.retry_at.is_some_and(|at| now < at) {
            return Vec::new();
        }
        self.retry_at = Some(now + RETRY_INTERVAL);
        self.failed.iter().copied().collect()
    }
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
    /// Where the copies are written, for log messages.
    location: String,
    state: SyncMutex<WriteQueueState<T>>,
}

impl<T> WriteQueue<T> {
    pub(crate) fn new(kind: &'static str, location: String) -> Self {
        Self {
            kind,
            location,
            state: SyncMutex::new(WriteQueueState {
                next_seq: 0,
                copies: FxHashMap::default(),
                failed: FxHashSet::default(),
                retry_at: None,
                next_report: None,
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

    /// Runs `write` with the queued copy of `pos` and its sequence number until none is left.
    ///
    /// `write` must store the copy through [`Self::commit`], which skips a copy that was replaced
    /// in the meantime. The newer copy is then written here too, so success always means that
    /// nothing queued before this call is still unwritten.
    ///
    /// After a failure the copy stays queued for [`Self::take_due_retries`].
    pub(crate) fn write(
        &self,
        pos: ChunkPos,
        write: impl Fn(u64, &T) -> io::Result<()>,
    ) -> io::Result<()> {
        while let Some((seq, copy)) = self.get(pos) {
            if let Err(error) = write(seq, &copy) {
                self.handle_failure(pos, &error);
                return Err(error);
            }
        }
        Ok(())
    }

    fn handle_failure(&self, pos: ChunkPos, error: &io::Error) {
        let report = self.state.lock().record_failure(pos, Instant::now());
        let Some(count) = report else {
            return;
        };
        tracing::error!(
            "Could not save {count} {}(s) to {}, most recently at chunk {}, {}: {error}. They are \
             kept in memory and retried every {} seconds, but are lost if the server is killed \
             before a retry works.",
            self.kind,
            self.location,
            pos.0.x,
            pos.0.y,
            RETRY_INTERVAL.as_secs(),
        );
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
        let recovered = {
            let mut state = self.state.lock();
            state
                .copies
                .get(&pos)
                .is_some_and(|queued| queued.seq == seq)
                && state.remove_written(pos)
        };
        if recovered {
            tracing::info!(
                "Saving {}s to {} works again; every failed one was written.",
                self.kind,
                self.location,
            );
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

    /// Returns the positions whose last write failed, once every [`RETRY_INTERVAL`].
    pub(crate) fn take_due_retries(&self) -> Vec<ChunkPos> {
        self.state.lock().take_due_retries(Instant::now())
    }

    #[cfg(test)]
    pub(crate) fn make_retries_due(&self) {
        self.state.lock().retry_at = None;
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    #[test]
    fn a_copy_replaced_while_it_is_written_is_followed_by_the_newer_one() {
        let queue = WriteQueue::new("test copy", "memory".to_owned());
        let pos = ChunkPos::new(0, 0);
        let stored = RefCell::new(Vec::new());
        queue.push(pos, 1);

        queue
            .write(pos, |seq, &copy| {
                if copy == 1 {
                    queue.push(pos, 2);
                }
                queue.commit(pos, seq, || {
                    stored.borrow_mut().push(copy);
                    Ok(())
                })
            })
            .expect("write should succeed");

        assert_eq!(*stored.borrow(), [2]);
        assert!(!queue.contains(pos));
    }

    #[test]
    fn failed_writes_are_retried_and_reported_once_per_interval() {
        let queue = WriteQueue::new("test copy", "memory".to_owned());
        let positions = [ChunkPos::new(0, 0), ChunkPos::new(1, 0)];
        for pos in positions {
            queue.push(pos, ());
        }
        let mut state = queue.state.lock();
        let start = Instant::now();
        let later = start + RETRY_INTERVAL;

        assert_eq!(state.record_failure(positions[0], start), Some(1));
        assert_eq!(state.record_failure(positions[1], start), None);
        assert!(state.take_due_retries(start).is_empty());

        assert_eq!(state.take_due_retries(later).len(), 2);
        assert!(state.take_due_retries(later).is_empty());
        assert_eq!(state.record_failure(positions[0], later), Some(2));

        assert!(!state.remove_written(positions[0]));
        assert!(state.remove_written(positions[1]));
        // An attempt that fails after another thread wrote the copy is not a failure to track.
        assert_eq!(state.record_failure(positions[1], later), None);
        assert!(state.take_due_retries(later + RETRY_INTERVAL).is_empty());
    }
}
