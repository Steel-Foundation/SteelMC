//! Ticket-owned chunk availability requests.

use std::{io, sync::Arc};

use rustc_hash::FxHashSet;

use steel_utils::ChunkPos;

use crate::chunk::{
    chunk_holder::ChunkHolder,
    chunk_map::ChunkMap,
    chunk_scheduler::ChunkTicketReceipt,
    chunk_ticket_manager::{ChunkTicketLevel, ticket_level_for_status},
    status::ChunkStatus,
};

/// Why a chunk request is holding tickets.
///
/// This is request metadata, not a Vanilla ticket type. Every RAII request
/// uses Steel's `CHUNK_REQUEST` ticket because it releases the ticket on drop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChunkTicketKind {
    /// Player-visible chunk loading.
    Player,
    /// Initial chunks around a joining player's spawn.
    PlayerSpawn,
    /// Candidate chunks loaded while searching for a valid spawn position.
    SpawnSearch,
    /// Candidate chunks loaded by structure location queries.
    StructureLocate,
    /// Terrain or biome data sampled by a map item.
    Map,
    /// Chunks loaded by startup pregeneration.
    Pregen,
    /// Generic command-owned chunk request.
    Command,
    /// Chunks loaded while preparing a portal destination.
    Portal,
}

/// Request for a set of chunks at a minimum generation status.
pub struct ChunkRequest {
    /// Minimum chunk status required before the request is ready.
    pub status: ChunkStatus,
    /// Chunk positions requested.
    pub positions: Vec<ChunkPos>,
    /// Ticket owner category.
    pub ticket_kind: ChunkTicketKind,
}

/// Poll result for a [`ChunkRequestHandle`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChunkRequestState {
    /// The request has outstanding chunks.
    Pending {
        /// Number of requested chunks already at the target status.
        ready: usize,
        /// Number of requested chunks after deduplication.
        total: usize,
    },
    /// Every requested chunk is available at the target status.
    Ready,
    /// The request was cancelled and no longer owns tickets.
    Cancelled,
}

/// Chunks passed to request continuations once a request is ready.
pub struct ReadyChunks {
    /// Status all holders have reached.
    pub status: ChunkStatus,
    /// Holders for the requested positions.
    pub holders: Vec<Arc<ChunkHolder>>,
}

/// Owns temporary loading tickets independently of how readiness is checked.
/// Steel request tickets have no timeout, so every exit must release the lease.
pub(crate) struct ChunkRequestLease {
    chunk_map: Arc<ChunkMap>,
    positions: Box<[ChunkPos]>,
    ticket_level: ChunkTicketLevel,
    pub(crate) submission_receipt: Option<ChunkTicketReceipt>,
}

impl ChunkRequestLease {
    pub(crate) fn new(
        chunk_map: Arc<ChunkMap>,
        positions: Box<[ChunkPos]>,
        ticket_level: ChunkTicketLevel,
    ) -> Self {
        let submission_receipt = chunk_map.acquire_chunk_request_leases(&positions, ticket_level);
        Self {
            chunk_map,
            positions,
            ticket_level,
            submission_receipt,
        }
    }
}

impl Drop for ChunkRequestLease {
    fn drop(&mut self) {
        let _ = self
            .chunk_map
            .release_chunk_request_leases(&self.positions, self.ticket_level);
    }
}

struct ChunkRequestInner {
    lease: ChunkRequestLease,
    status: ChunkStatus,
}

impl ChunkRequestInner {
    fn tickets_committed(&self) -> bool {
        self.lease
            .submission_receipt
            .is_none_or(|receipt| self.lease.chunk_map.is_ticket_receipt_committed(receipt))
    }

    fn position_is_ready(&self, pos: ChunkPos) -> bool {
        self.lease
            .chunk_map
            .chunks
            .read_sync(&pos, |_, holder| holder.try_chunk(self.status).is_some())
            .unwrap_or(false)
    }
}

/// Handle for a ticketed chunk request.
///
/// Dropping or cancelling the handle releases its tickets. The handle never
/// creates chunk holders directly; lifecycle publication remains owned by the
/// game-tick boundary.
pub struct ChunkRequestHandle {
    inner: Option<ChunkRequestInner>,
    /// Cached holders for unresolved positions, populated once after the request's tickets commit.
    pending_holders: Option<Vec<Arc<ChunkHolder>>>,
}

impl ChunkRequestHandle {
    pub(crate) fn new(chunk_map: Arc<ChunkMap>, request: ChunkRequest) -> Self {
        let positions = dedupe_positions(request.positions);
        Self::from_unique_positions(chunk_map, positions, request.status)
    }

    fn from_unique_positions(
        chunk_map: Arc<ChunkMap>,
        positions: Box<[ChunkPos]>,
        status: ChunkStatus,
    ) -> Self {
        let ticket_level = ticket_level_for_status(status);
        let lease = ChunkRequestLease::new(chunk_map, positions, ticket_level);

        Self {
            inner: Some(ChunkRequestInner { lease, status }),
            pending_holders: None,
        }
    }

    /// Returns requested positions after deduplication.
    #[must_use]
    pub fn positions(&self) -> &[ChunkPos] {
        self.inner
            .as_ref()
            .map_or(&[], |inner| inner.lease.positions.as_ref())
    }

    /// Whether the request's tickets are committed, so its chunks stay loaded once they are
    /// available. `false` once the request is cancelled.
    #[must_use]
    pub fn tickets_committed(&self) -> bool {
        self.inner
            .as_ref()
            .is_some_and(ChunkRequestInner::tickets_committed)
    }

    /// Polls request readiness. The chunk-source phase owns chunk holder
    /// creation and generation scheduling.
    #[must_use]
    pub fn poll(&self) -> ChunkRequestState {
        let Some(inner) = &self.inner else {
            return ChunkRequestState::Cancelled;
        };
        if inner.lease.positions.is_empty() {
            return ChunkRequestState::Ready;
        }
        // Read before the scan: chunks seen ready afterwards stay held by the committed tickets.
        let tickets_committed = inner.tickets_committed();
        let mut ready = 0;
        for &pos in &inner.lease.positions {
            ready += usize::from(inner.position_is_ready(pos));
        }

        if tickets_committed && ready == inner.lease.positions.len() {
            ChunkRequestState::Ready
        } else {
            ChunkRequestState::Pending {
                ready,
                total: inner.lease.positions.len(),
            }
        }
    }

    /// Rechecks only unresolved holders once the request's tickets keep ready chunks loaded.
    ///
    /// Resolves `Arc<ChunkHolder>` once after commit so subsequent polls avoid map lookups
    /// and drop each holder reference as soon as it reaches the requested status.
    ///
    /// Returns `Err` if any unresolved chunk holder recorded a fatal generation load error.
    pub(crate) fn poll_incrementally(&mut self) -> Result<ChunkRequestState, Arc<io::Error>> {
        let Some(inner) = &self.inner else {
            return Ok(ChunkRequestState::Cancelled);
        };
        if inner.lease.positions.is_empty() {
            return Ok(ChunkRequestState::Ready);
        }
        if !inner.tickets_committed() {
            return Ok(self.poll());
        }

        let status = inner.status;
        let total = inner.lease.positions.len();
        let pending = if let Some(pending) = self.pending_holders.as_mut() {
            pending.retain(|holder| holder.try_chunk(status).is_none());
            pending
        } else {
            let mut unresolved = Vec::new();
            for &pos in &inner.lease.positions {
                let Some(holder) = inner
                    .lease
                    .chunk_map
                    .chunks
                    .read_sync(&pos, |_, holder| Arc::clone(holder))
                else {
                    return Ok(self.poll());
                };
                if holder.try_chunk(status).is_none() {
                    unresolved.push(holder);
                }
            }
            self.pending_holders.insert(unresolved)
        };

        for holder in pending.iter() {
            if let Some(error) = holder.generation_load_error() {
                return Err(error);
            }
        }

        if pending.is_empty() {
            Ok(ChunkRequestState::Ready)
        } else {
            Ok(ChunkRequestState::Pending {
                ready: total - pending.len(),
                total,
            })
        }
    }

    /// Waits for a single-chunk request using ticket and holder notifications.
    pub(crate) async fn wait_for_single_chunk(&self) -> io::Result<Arc<ChunkHolder>> {
        let inner = self.inner.as_ref().ok_or_else(|| {
            io::Error::new(io::ErrorKind::Interrupted, "chunk request was cancelled")
        })?;
        let [pos] = inner.lease.positions.as_ref() else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected a request for one chunk",
            ));
        };
        let receipt = inner.lease.submission_receipt.ok_or_else(|| {
            io::Error::other("single-chunk ticket request has no submission receipt")
        })?;
        inner
            .lease
            .chunk_map
            .wait_for_requested_chunk(receipt, *pos, inner.status)
            .await
    }

    /// Returns holders once every requested chunk is at the target status.
    #[must_use]
    pub fn ready_chunks(&self) -> Option<ReadyChunks> {
        let inner = self.inner.as_ref()?;
        if !inner.tickets_committed() {
            return None;
        }
        let mut holders = Vec::with_capacity(inner.lease.positions.len());

        for &pos in &inner.lease.positions {
            let holder = inner
                .lease
                .chunk_map
                .chunks
                .read_sync(&pos, |_, holder| Arc::clone(holder))?;
            {
                let _chunk = holder.try_chunk(inner.status)?;
            }
            holders.push(holder);
        }

        Some(ReadyChunks {
            status: inner.status,
            holders,
        })
    }

    /// Cancels the request and releases its tickets.
    pub fn cancel(&mut self) {
        self.pending_holders = None;
        drop(self.inner.take());
    }
}

impl ChunkMap {
    /// Adds tickets for a chunk request and returns a pollable handle.
    ///
    /// The returned handle owns the tickets. The chunk-source phase handles
    /// holder creation and generation scheduling.
    #[must_use]
    pub fn request_chunks(self: &Arc<Self>, request: ChunkRequest) -> ChunkRequestHandle {
        ChunkRequestHandle::new(Arc::clone(self), request)
    }

    /// Requests one chunk at `status`.
    #[must_use]
    pub fn request_chunk(
        self: &Arc<Self>,
        pos: ChunkPos,
        status: ChunkStatus,
        _ticket_kind: ChunkTicketKind,
    ) -> ChunkRequestHandle {
        ChunkRequestHandle::from_unique_positions(Arc::clone(self), Box::new([pos]), status)
    }

    /// Requests a square of chunks centered on `center`.
    #[must_use]
    pub fn request_square(
        self: &Arc<Self>,
        center: ChunkPos,
        radius: u8,
        status: ChunkStatus,
        _ticket_kind: ChunkTicketKind,
    ) -> ChunkRequestHandle {
        let radius = i32::from(radius);
        let diameter = radius * 2 + 1;
        let capacity = (diameter * diameter) as usize;
        let mut positions = Vec::with_capacity(capacity);

        for dz in -radius..=radius {
            for dx in -radius..=radius {
                positions.push(ChunkPos::new(center.0.x + dx, center.0.y + dz));
            }
        }

        ChunkRequestHandle::from_unique_positions(
            Arc::clone(self),
            positions.into_boxed_slice(),
            status,
        )
    }
}

fn dedupe_positions(positions: Vec<ChunkPos>) -> Box<[ChunkPos]> {
    if positions.len() <= 1 {
        return positions.into_boxed_slice();
    }
    let mut seen = FxHashSet::default();
    let mut deduped = Vec::with_capacity(positions.len());
    for pos in positions {
        if seen.insert(pos) {
            deduped.push(pos);
        }
    }
    deduped.into_boxed_slice()
}

#[cfg(test)]
mod tests {
    use std::{
        future::Future,
        pin::pin,
        sync::atomic::{AtomicUsize, Ordering},
        task::{Context, Poll},
        thread,
        time::Duration,
    };

    use futures::task::{ArcWake, waker_ref};

    use steel_utils::SectionPos;

    use super::*;
    use crate::{
        chunk::{
            Chunk,
            section::{ChunkSection, Sections},
        },
        test_support::fresh_test_world,
    };

    #[derive(Default)]
    struct WakeCount(AtomicUsize);

    impl ArcWake for WakeCount {
        fn wake_by_ref(arc_self: &Arc<Self>) {
            arc_self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn drive_request_until_ready(chunk_map: &Arc<ChunkMap>, request: &ChunkRequestHandle) {
        for _ in 0..10_000 {
            chunk_map.advance_scheduling();
            if request.poll() == ChunkRequestState::Ready {
                return;
            }
            thread::sleep(Duration::from_millis(1));
        }
        panic!("chunk request did not become ready");
    }

    #[test]
    fn dedupe_positions_preserves_first_occurrence_order() {
        let positions = dedupe_positions(vec![
            ChunkPos::new(1, 2),
            ChunkPos::new(3, 4),
            ChunkPos::new(1, 2),
        ]);
        assert_eq!(&*positions, &[ChunkPos::new(1, 2), ChunkPos::new(3, 4)]);
    }

    #[test]
    fn ready_chunk_still_waits_for_its_ticket_receipt_to_commit() {
        let world_fixture = fresh_test_world("chunk_request_receipt");
        let world = &world_fixture.world;
        let pos = ChunkPos::new(4, -7);
        let first =
            world
                .chunk_map
                .request_chunk(pos, ChunkStatus::Empty, ChunkTicketKind::Command);
        drive_request_until_ready(&world.chunk_map, &first);

        let mut second =
            world
                .chunk_map
                .request_chunk(pos, ChunkStatus::Empty, ChunkTicketKind::Command);

        assert_eq!(
            second.poll(),
            ChunkRequestState::Pending { ready: 1, total: 1 }
        );
        assert_eq!(
            second.poll_incrementally().expect("no load error"),
            second.poll()
        );
        assert!(second.pending_holders.is_none());
        assert!(second.ready_chunks().is_none());
        assert!(!second.tickets_committed());

        drive_request_until_ready(&world.chunk_map, &second);
        assert!(second.ready_chunks().is_some());
        assert!(second.tickets_committed());
        assert_eq!(
            second.poll_incrementally().expect("no load error"),
            ChunkRequestState::Ready
        );
        assert!(
            second
                .pending_holders
                .as_deref()
                .is_some_and(<[_]>::is_empty)
        );
    }

    #[test]
    fn single_chunk_wait_wakes_on_ticket_commit_and_status_publication() {
        let fixture = fresh_test_world("chunk_request_notification");
        let world = &fixture.world;
        let chunk_map = &world.chunk_map;
        chunk_map.stop_generation_scheduler();
        let pos = ChunkPos::new(4, -7);
        let request =
            chunk_map.request_chunk(pos, ChunkStatus::StructureStarts, ChunkTicketKind::Map);
        let notifications = Arc::new(WakeCount::default());
        let waker = waker_ref(&notifications);
        let mut context = Context::from_waker(&waker);
        let mut wait = pin!(request.wait_for_single_chunk());
        assert!(wait.as_mut().poll(&mut context).is_pending());

        chunk_map.advance_scheduling();
        assert!(notifications.0.swap(0, Ordering::Relaxed) > 0);
        assert!(wait.as_mut().poll(&mut context).is_pending());

        let holder = chunk_map
            .chunks
            .read_sync(&pos, |_, holder| Arc::clone(holder))
            .expect("committed chunk holder");
        let sections = (0..SectionPos::block_to_section_coord(world.get_height()))
            .map(|_| ChunkSection::new_empty())
            .collect();
        holder.insert_chunk(
            Chunk::new(
                Sections::from_owned(sections),
                pos,
                world.get_min_y(),
                world.get_height(),
                Arc::downgrade(world),
            ),
            ChunkStatus::StructureStarts,
        );
        assert!(notifications.0.load(Ordering::Relaxed) > 0);
        let Poll::Ready(Ok(ready)) = wait.as_mut().poll(&mut context) else {
            panic!("publication must complete the request");
        };
        assert!(Arc::ptr_eq(&holder, &ready));
    }

    #[test]
    fn a_cancelled_request_has_no_committed_tickets() {
        let world_fixture = fresh_test_world("chunk_request_cancel");
        let world = &world_fixture.world;
        let mut request = world.chunk_map.request_chunk(
            ChunkPos::new(1, 1),
            ChunkStatus::Empty,
            ChunkTicketKind::Command,
        );
        drive_request_until_ready(&world.chunk_map, &request);
        assert!(request.tickets_committed());

        request.cancel();
        assert!(!request.tickets_committed());
    }
}
