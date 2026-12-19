//! Bounded persistent cache of encoded chunk packets, shared by one world.
//!
//! The per-tick encode cache in `player::chunk_sender` only reuses packets within
//! a single sending tick. This cache persists across ticks and connections so an
//! unchanged chunk is encoded at most once until its content actually changes.
//!
//! Entries are keyed by every input that determines the encoded bytes: chunk
//! position, `ChunkHolder` identity, the exact ticking-readiness generation, the
//! dedicated [`Chunk`](crate::chunk::Chunk) content revision, and the compression
//! parameters. A lookup therefore hits only when re-encoding would produce the same
//! packet. Holder identity is re-validated through a `Weak` on every lookup so a
//! recycled address cannot alias a dropped holder's entry.

use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Weak};

use rustc_hash::FxHashMap;

use steel_protocol::packet_traits::{CompressionInfo, EncodedPacket};
use steel_utils::ChunkPos;
use steel_utils::locks::SyncRwLock;

use crate::chunk::chunk_holder::{ChunkHolder, TickingReadinessSnapshot};

/// Default upper bound on the total encoded bytes retained per world (~64 MiB).
///
/// Sized to hold a few thousand typical compressed chunk packets; tunable per world
/// through [`ChunkEncodeCache::new`].
pub(crate) const CHUNK_ENCODE_CACHE_MAX_BYTES: usize = 64 * 1024 * 1024;

/// Full identity of one cached encoded chunk packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ChunkEncodeCacheKey {
    pos: ChunkPos,
    /// `Arc::as_ptr` of the holder, used only as a hash/eq token. Entries are
    /// re-validated against a `Weak` on lookup so address reuse cannot alias.
    holder: usize,
    readiness: TickingReadinessSnapshot,
    content_revision: u64,
    /// `None` when compression is disabled, else `(threshold, level)`.
    compression: Option<(u32, i32)>,
}

impl ChunkEncodeCacheKey {
    fn new(
        pos: ChunkPos,
        holder: &Arc<ChunkHolder>,
        readiness: TickingReadinessSnapshot,
        content_revision: u64,
        compression: Option<CompressionInfo>,
    ) -> Self {
        Self {
            pos,
            holder: Arc::as_ptr(holder) as usize,
            readiness,
            content_revision,
            compression: compression.map(|info| (info.threshold.get(), info.level)),
        }
    }
}

struct CacheEntry {
    packet: EncodedPacket,
    holder: Weak<ChunkHolder>,
    byte_len: usize,
}

/// One freshly encoded packet waiting for the persistent cache's batched insert.
pub(crate) struct PendingChunkEncode {
    pos: ChunkPos,
    holder: Arc<ChunkHolder>,
    readiness: TickingReadinessSnapshot,
    content_revision: u64,
    compression: Option<CompressionInfo>,
    packet: EncodedPacket,
}

impl PendingChunkEncode {
    #[must_use]
    pub(crate) fn new(
        pos: ChunkPos,
        holder: &Arc<ChunkHolder>,
        readiness: TickingReadinessSnapshot,
        content_revision: u64,
        compression: Option<CompressionInfo>,
        packet: EncodedPacket,
    ) -> Self {
        Self {
            pos,
            holder: Arc::clone(holder),
            readiness,
            content_revision,
            compression,
            packet,
        }
    }
}

#[derive(Default)]
struct CacheInner {
    entries: FxHashMap<ChunkEncodeCacheKey, CacheEntry>,
    /// Insertion order of live keys, oldest first, for FIFO eviction.
    order: VecDeque<ChunkEncodeCacheKey>,
    total_bytes: usize,
}

/// A bounded, thread-safe cache of encoded chunk packets for one world.
///
/// Lookups take a shared lock and never encode; inserts take an exclusive lock
/// briefly after encoding completes, so no lock is held during encode/compress.
/// Memory is bounded by `max_bytes`: when an insert would exceed the budget, the
/// oldest-inserted entries are evicted (FIFO) until the cache fits again.
pub(crate) struct ChunkEncodeCache {
    inner: SyncRwLock<CacheInner>,
    max_bytes: usize,
}

impl ChunkEncodeCache {
    /// Creates an empty cache retaining at most `max_bytes` of encoded packets.
    pub(crate) fn new(max_bytes: usize) -> Self {
        Self {
            inner: SyncRwLock::new(CacheInner::default()),
            max_bytes,
        }
    }

    /// Returns a clone of the cached packet when a live entry matches every key
    /// component and still belongs to `holder`; `None` otherwise.
    pub(crate) fn lookup(
        &self,
        pos: ChunkPos,
        holder: &Arc<ChunkHolder>,
        readiness: TickingReadinessSnapshot,
        content_revision: u64,
        compression: Option<CompressionInfo>,
    ) -> Option<EncodedPacket> {
        let key = ChunkEncodeCacheKey::new(pos, holder, readiness, content_revision, compression);
        let inner = self.inner.read();
        let entry = inner.entries.get(&key)?;
        // Re-validate holder identity through the weak ref so a recycled address
        // cannot alias a dropped holder's entry.
        let live = entry.holder.upgrade()?;
        if !Arc::ptr_eq(&live, holder) {
            return None;
        }
        Some(entry.packet.clone())
    }

    /// Inserts one encoded packet. Test-only; production batches insertions.
    #[cfg(test)]
    pub(crate) fn insert(
        &self,
        pos: ChunkPos,
        holder: &Arc<ChunkHolder>,
        readiness: TickingReadinessSnapshot,
        content_revision: u64,
        compression: Option<CompressionInfo>,
        packet: EncodedPacket,
    ) {
        self.insert_batch([PendingChunkEncode::new(
            pos,
            holder,
            readiness,
            content_revision,
            compression,
            packet,
        )]);
    }

    /// Inserts freshly encoded packets in iteration order under one write lock.
    /// Each entry retains the same replace-in-place and FIFO eviction semantics
    /// as an individual insert; a packet larger than the budget is not cached.
    pub(crate) fn insert_batch(&self, pending: impl IntoIterator<Item = PendingChunkEncode>) {
        let mut pending = pending.into_iter();
        let Some(first) = pending.next() else {
            return;
        };
        let mut guard = self.inner.write();
        Self::insert_locked(&mut guard, self.max_bytes, first);
        for entry in pending {
            Self::insert_locked(&mut guard, self.max_bytes, entry);
        }
    }

    fn insert_locked(inner: &mut CacheInner, max_bytes: usize, pending: PendingChunkEncode) {
        let PendingChunkEncode {
            pos,
            holder,
            readiness,
            content_revision,
            compression,
            packet,
        } = pending;
        let byte_len = packet.encoded_data.len();
        if byte_len > max_bytes {
            return;
        }
        let key = ChunkEncodeCacheKey::new(pos, &holder, readiness, content_revision, compression);
        let CacheInner {
            entries,
            order,
            total_bytes,
        } = inner;
        if let Some(existing) = entries.get_mut(&key) {
            // Same key already cached: replace in place, keeping its order slot.
            *total_bytes -= existing.byte_len;
            existing.byte_len = byte_len;
            existing.packet = packet;
            existing.holder = Arc::downgrade(&holder);
            *total_bytes += byte_len;
        } else {
            *total_bytes += byte_len;
            entries.insert(
                key,
                CacheEntry {
                    packet,
                    holder: Arc::downgrade(&holder),
                    byte_len,
                },
            );
            order.push_back(key);
        }
        while *total_bytes > max_bytes {
            let Some(oldest) = order.pop_front() else {
                break;
            };
            if let Some(evicted) = entries.remove(&oldest) {
                *total_bytes -= evicted.byte_len;
            }
        }
    }

    /// Number of entries. Test and benchmark support only.
    #[cfg(any(test, feature = "benchmark-support"))]
    pub(crate) fn len(&self) -> usize {
        self.inner.read().entries.len()
    }

    /// Total encoded bytes currently retained. Test-only.
    #[cfg(test)]
    pub(crate) fn total_bytes(&self) -> usize {
        self.inner.read().total_bytes
    }
}

impl fmt::Debug for ChunkEncodeCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let inner = self.inner.read();
        f.debug_struct("ChunkEncodeCache")
            .field("entries", &inner.entries.len())
            .field("total_bytes", &inner.total_bytes)
            .field("max_bytes", &self.max_bytes)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use steel_protocol::packet_traits::{CompressionInfo, EncodedPacket};
    use steel_utils::{ChunkPos, FrontVec};

    use super::{ChunkEncodeCache, PendingChunkEncode};
    use crate::chunk::chunk_holder::{ChunkHolder, TickingReadiness};
    use crate::chunk::chunk_ticket_manager::ChunkTicketLevel;

    fn holder(pos: ChunkPos) -> Arc<ChunkHolder> {
        let holder = Arc::new(ChunkHolder::new(
            pos,
            ChunkTicketLevel::FULL_CHUNK,
            Some(ChunkTicketLevel::FULL_CHUNK),
            0,
            16,
        ));
        let _ = holder.transition_ticking_readiness(TickingReadiness::BlockTicking);
        holder
    }

    fn packet(byte_len: usize) -> EncodedPacket {
        let mut data = FrontVec::new(0);
        data.extend_from_slice(&vec![0xAB; byte_len]);
        EncodedPacket {
            encoded_data: Arc::new(data),
        }
    }

    fn compression(level: i32) -> CompressionInfo {
        CompressionInfo {
            level,
            ..CompressionInfo::default()
        }
    }

    #[test]
    fn same_key_reuses_packet() {
        let cache = ChunkEncodeCache::new(1024);
        let pos = ChunkPos::new(1, 2);
        let holder = holder(pos);
        let readiness = holder.ticking_readiness_snapshot();
        cache.insert(pos, &holder, readiness, 7, None, packet(64));

        let hit = cache.lookup(pos, &holder, readiness, 7, None);
        assert_eq!(hit.expect("matching key should hit").encoded_data.len(), 64);
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn content_revision_change_invalidates() {
        let cache = ChunkEncodeCache::new(1024);
        let pos = ChunkPos::new(0, 0);
        let holder = holder(pos);
        let readiness = holder.ticking_readiness_snapshot();
        cache.insert(pos, &holder, readiness, 7, None, packet(64));

        assert!(cache.lookup(pos, &holder, readiness, 8, None).is_none());
        assert!(cache.lookup(pos, &holder, readiness, 7, None).is_some());
    }

    #[test]
    fn holder_identity_change_invalidates() {
        let cache = ChunkEncodeCache::new(1024);
        let pos = ChunkPos::new(3, 3);
        let first = holder(pos);
        let second = holder(pos);
        let readiness = first.ticking_readiness_snapshot();
        cache.insert(pos, &first, readiness, 0, None, packet(64));

        assert!(cache.lookup(pos, &second, readiness, 0, None).is_none());
        assert!(cache.lookup(pos, &first, readiness, 0, None).is_some());
    }

    #[test]
    fn readiness_generation_change_invalidates() {
        let cache = ChunkEncodeCache::new(1024);
        let pos = ChunkPos::new(4, 4);
        let holder = holder(pos);
        let before = holder.ticking_readiness_snapshot();
        cache.insert(pos, &holder, before, 0, None, packet(64));

        // A readiness transition bumps the generation packed into the snapshot.
        let _ = holder.transition_ticking_readiness(TickingReadiness::EntityTicking);
        let after = holder.ticking_readiness_snapshot();
        assert_ne!(before, after);
        assert!(cache.lookup(pos, &holder, after, 0, None).is_none());
        assert!(cache.lookup(pos, &holder, before, 0, None).is_some());
    }

    #[test]
    fn compression_parameters_separate_entries() {
        let cache = ChunkEncodeCache::new(4096);
        let pos = ChunkPos::new(5, 5);
        let holder = holder(pos);
        let readiness = holder.ticking_readiness_snapshot();
        cache.insert(pos, &holder, readiness, 0, None, packet(32));
        cache.insert(pos, &holder, readiness, 0, Some(compression(4)), packet(48));

        assert_eq!(
            cache
                .lookup(pos, &holder, readiness, 0, None)
                .expect("none")
                .encoded_data
                .len(),
            32
        );
        assert_eq!(
            cache
                .lookup(pos, &holder, readiness, 0, Some(compression(4)))
                .expect("level 4")
                .encoded_data
                .len(),
            48
        );
        // A different level is a different key and must not alias the level-4 entry.
        assert!(
            cache
                .lookup(pos, &holder, readiness, 0, Some(compression(9)))
                .is_none()
        );
        assert_eq!(cache.len(), 2);
    }

    #[test]
    fn byte_budget_evicts_oldest() {
        let cache = ChunkEncodeCache::new(100);
        let holder_a = holder(ChunkPos::new(0, 0));
        let holder_b = holder(ChunkPos::new(1, 0));
        let holder_c = holder(ChunkPos::new(2, 0));
        let readiness = holder_a.ticking_readiness_snapshot();

        cache.insert(
            ChunkPos::new(0, 0),
            &holder_a,
            readiness,
            0,
            None,
            packet(60),
        );
        cache.insert(
            ChunkPos::new(1, 0),
            &holder_b,
            readiness,
            0,
            None,
            packet(60),
        );
        // 120 > 100, so the oldest (pos 0,0) is evicted.
        assert_eq!(cache.total_bytes(), 60);
        assert_eq!(cache.len(), 1);
        assert!(
            cache
                .lookup(ChunkPos::new(0, 0), &holder_a, readiness, 0, None)
                .is_none()
        );
        assert!(
            cache
                .lookup(ChunkPos::new(1, 0), &holder_b, readiness, 0, None)
                .is_some()
        );

        cache.insert(
            ChunkPos::new(2, 0),
            &holder_c,
            readiness,
            0,
            None,
            packet(60),
        );
        // Now 120 > 100 again; oldest remaining (pos 1,0) evicted.
        assert_eq!(cache.total_bytes(), 60);
        assert!(
            cache
                .lookup(ChunkPos::new(1, 0), &holder_b, readiness, 0, None)
                .is_none()
        );
        assert!(
            cache
                .lookup(ChunkPos::new(2, 0), &holder_c, readiness, 0, None)
                .is_some()
        );
    }

    #[test]
    fn batch_insert_preserves_fifo_and_replacement_order() {
        let cache = ChunkEncodeCache::new(100);
        let holder_a = holder(ChunkPos::new(0, 0));
        let holder_b = holder(ChunkPos::new(1, 0));
        let holder_c = holder(ChunkPos::new(2, 0));
        let holder_d = holder(ChunkPos::new(3, 0));
        let readiness = holder_a.ticking_readiness_snapshot();
        let pending = |holder: &Arc<ChunkHolder>, byte_len| {
            PendingChunkEncode::new(
                holder.get_pos(),
                holder,
                readiness,
                0,
                None,
                packet(byte_len),
            )
        };

        cache.insert_batch([
            pending(&holder_a, 60),
            pending(&holder_b, 60),
            pending(&holder_c, 20),
        ]);
        assert!(
            cache
                .lookup(holder_a.get_pos(), &holder_a, readiness, 0, None)
                .is_none()
        );
        assert_eq!(cache.total_bytes(), 80);

        // Replacing B keeps its original FIFO slot; A is reinserted after C.
        cache.insert_batch([pending(&holder_b, 20), pending(&holder_a, 60)]);
        assert_eq!(cache.total_bytes(), 100);
        assert_eq!(cache.len(), 3);

        // D therefore evicts B, then C, then A, leaving only the newest entry.
        cache.insert_batch([pending(&holder_d, 60)]);
        assert_eq!(cache.total_bytes(), 60);
        assert_eq!(cache.len(), 1);
        assert!(
            cache
                .lookup(holder_d.get_pos(), &holder_d, readiness, 0, None)
                .is_some()
        );
    }

    #[test]
    fn oversized_packet_is_not_cached() {
        let cache = ChunkEncodeCache::new(32);
        let pos = ChunkPos::new(6, 6);
        let holder = holder(pos);
        let readiness = holder.ticking_readiness_snapshot();
        cache.insert(pos, &holder, readiness, 0, None, packet(64));
        assert_eq!(cache.len(), 0);
        assert!(cache.lookup(pos, &holder, readiness, 0, None).is_none());
    }
}
