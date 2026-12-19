use std::{
    io, mem,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use arc_swap::ArcSwap;
use rayon::ThreadPool;
use rustc_hash::{FxBuildHasher, FxHashMap, FxHashSet};
use tokio::runtime::Runtime;
use tokio::sync::Notify;
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tracing::instrument;

use steel_protocol::packet_traits::EncodedPacket;
use steel_protocol::packets::game::{
    BlockChange, CBlockUpdate, CLightUpdate, CSectionBlocksUpdate, CSetChunkCenter,
};
use steel_protocol::utils::ConnectionProtocol;
use steel_registry::dimension_type::DimensionTypeRef;
use steel_registry::{
    blocks::{BlockRef, block_state_ext::BlockStateExt},
    fluid::FluidRef,
};
use steel_utils::{BlockPos, BlockStateId, ChunkPos, PackedChunkPos, SectionPos, locks::SyncMutex};

use crate::behavior::{BLOCK_BEHAVIORS, FLUID_BEHAVIORS};
use crate::block_entity::{BlockEntityLifecycleExt as _, ClearedBlockEntities, SharedBlockEntity};
use crate::chunk::chunk_holder::{
    ChunkHolder, ChunkSaveDependency, PostProcessGenerationError, TickingReadiness,
};
use crate::chunk::chunk_request::ChunkRequestLease;
pub use crate::chunk::chunk_scheduler::ChunkMapSchedulingTimings;
#[cfg(test)]
use crate::chunk::chunk_scheduler::PlayerTicketOperation;
use crate::chunk::chunk_scheduler::{ChunkSchedulingCoordinator, ChunkTicketReceipt};
use crate::chunk::chunk_ticket_manager::{
    ChunkTicketLevel, LoadLevelChange, generation_status, is_block_ticking, is_entity_ticking,
    is_full,
};
use crate::chunk::chunk_ticket_storage::{
    ChunkTicketStorage, ENDER_PEARL_TICKET_TIMEOUT_TICKS, PersistentChunkTickets,
    TimedTicketExpiration,
};
use crate::chunk::full_chunk_readiness::{
    FullNeighborhoodCounts, FullNeighborhoodError, FullNeighborhoodIndex, FullPublication,
    FullPublicationQueue,
};
pub use crate::chunk::gameplay_chunk_lookup_cache::GameplayChunkLookupCacheStats;
use crate::chunk::gameplay_chunk_lookup_cache::{
    GameplayChunkLookupCacheScope, full_block_state_or_insert_with, lookup_or_insert_with,
};
use crate::chunk::light::{
    LIGHT_CACHE_RADIUS, LightCacheLayout, LightCacheSetupRadius, LightLayer,
    LightSectionEmptinessChange, LightSectionRange, LightWorkWindowGate, LightWorkset,
    build_chunk_light_update_packet_for_sections,
    propagate_block_light_changes_with_empty_sections,
    propagate_sky_light_changes_with_empty_sections,
};
use crate::chunk::player_chunk_view::PlayerChunkView;
use crate::chunk::simulation_ticket_manager::SimulationLevelChange;
use crate::chunk::{
    Chunk,
    chunk_generation_task::{ChunkGenerationTask, GenerationTaskBatch},
    full_chunk::{BlockRandomPositionGenerator, FullChunkRef},
    section::RandomTickSectionBits,
    status::ChunkStatus,
};
use crate::chunk_saver::ChunkStorage;
use crate::entity::EntityMethods as _;
use crate::player::connection::NetworkConnection;
use crate::world::World;
use crate::world::tick_scheduler::{BlockTick, FluidTick, ScheduledTickRunBatch};
use crate::worldgen::{ChunkGeneratorType, WorldGenContext};
use crate::{entity::Entity, player::Player};

#[cfg(feature = "benchmark-support")]
pub mod benchmark_support;
mod generation_readiness;
mod light_update_state;
mod light_updates;
mod persistence;
mod player_tracking;
#[cfg(feature = "region-generation")]
mod region_generation;
mod scheduled_ticks;

#[cfg(test)]
use light_update_state::PendingLightUpdates;
use light_update_state::{InFlightLightUpdates, LightUpdateState, PendingChunkLightUpdates};
#[cfg(feature = "region-generation")]
pub use region_generation::RegionGenerationError;

const GENERATION_THREAD_MULTIPLE: usize = 2;
// Vanilla applies this limit independently to block ticks and fluid ticks.
const MAX_SCHEDULED_TICKS_PER_TICK: usize = 65_536;
/// Squared block distance from a chunk center within which a non-spectator
/// player makes that chunk a natural-spawn candidate.
const SPAWN_CANDIDATE_PLAYER_DISTANCE_SQUARED: f64 = 16_384.0;
/// Chunk radius around a player tracked by vanilla's natural-spawn counter.
const NATURAL_SPAWN_CHUNK_RADIUS: i32 = 8;

/// Lifetime, in ticks, of a thrown ender pearl's chunk ticket (vanilla
/// `TicketType.ENDER_PEARL` timeout). The pearl refreshes it every
/// `ENDER_PEARL_TICKET_TIMEOUT - 1` ticks while it flies.
pub const ENDER_PEARL_TICKET_TIMEOUT: i64 = ENDER_PEARL_TICKET_TIMEOUT_TICKS;

/// Timing information for the game tick portion of chunk map operations.
#[derive(Debug, Default)]
pub struct ChunkMapGameTickTimings {
    /// Timing for the unified loading and simulation chunk-source phase.
    pub scheduling: ChunkMapSchedulingTimings,
    /// Time spent broadcasting block changes.
    pub broadcast_changes: Duration,
    /// Time spent collecting tickable chunks.
    pub collect_tickable: Duration,
    /// Time spent ticking chunks (random ticks, etc.).
    pub tick_chunks: Duration,
    /// Time spent ticking block entities.
    pub tick_block_entities: Duration,
    /// Number of block-ticking chunks.
    pub tickable_count: usize,
    /// Total number of loaded chunks.
    pub total_chunks: usize,
    /// Scoped holder-cache activity across the world game tick.
    pub lookup_cache: GameplayChunkLookupCacheStats,
}

#[derive(Clone)]
struct TickableChunk {
    pos: ChunkPos,
    holder: Arc<ChunkHolder>,
    /// Shared random-tick section index of the chunk's `Sections`. The `Arc`
    /// identity is stable for the lifetime of those `Sections` — the field is
    /// assigned only in `Sections::from_owned` and never replaced, and section
    /// writes update the bits in place through the shared section holders —
    /// which incremental snapshot copies rely on: a copied entry keeps a live
    /// view without re-reading its holder.
    randomly_ticking_sections: Arc<RandomTickSectionBits>,
    /// Membership in [`TickingChunkSnapshot::random_chunk_indices`].
    random: bool,
    /// Membership in [`TickingChunkSnapshot::entity_indices`].
    entity: bool,
}

/// Immutable views of the chunk sets consumed during a game tick.
///
/// Entries keep the order captured at the last full rebuild (the optimized SCC
/// traversal). Incremental updates preserve the relative order of surviving
/// entries, remove departed entries without reordering, and append new members
/// at the end, so a chunk's position only changes when it leaves and later
/// rejoins the snapshot. This stable order is Steel's documented final order
/// for the implementation-specific cross-chunk ties that Vanilla derives from
/// its fastutil map state.
#[derive(Default)]
struct TickingChunkSnapshot {
    block: Box<[TickableChunk]>,
    random_chunk_indices: Box<[usize]>,
    entity_indices: Box<[usize]>,
}

struct FinalizedBlockEntityUnload {
    holder: Arc<ChunkHolder>,
    lifecycle_dispatchers: Vec<SharedBlockEntity>,
    positions: Vec<BlockPos>,
}

struct BlockTickBatchGuard<'a> {
    world: &'a World,
    batch: Arc<ScheduledTickRunBatch<BlockRef>>,
}

impl<'a> BlockTickBatchGuard<'a> {
    fn new(world: &'a World, ticks: Vec<BlockTick>) -> Self {
        Self {
            world,
            batch: world.begin_scheduled_block_tick_batch(ticks),
        }
    }

    fn ticks(&self) -> &[BlockTick] {
        self.batch.ticks()
    }

    fn start(&self, index: usize) {
        self.batch.start(index);
    }
}

impl Drop for BlockTickBatchGuard<'_> {
    fn drop(&mut self) {
        self.world.end_scheduled_block_tick_batch(&self.batch);
    }
}

struct FluidTickBatchGuard<'a> {
    world: &'a World,
    batch: Arc<ScheduledTickRunBatch<FluidRef>>,
}

impl<'a> FluidTickBatchGuard<'a> {
    fn new(world: &'a World, ticks: Vec<FluidTick>) -> Self {
        Self {
            world,
            batch: world.begin_scheduled_fluid_tick_batch(ticks),
        }
    }

    fn ticks(&self) -> &[FluidTick] {
        self.batch.ticks()
    }

    fn start(&self, index: usize) {
        self.batch.start(index);
    }
}

impl Drop for FluidTickBatchGuard<'_> {
    fn drop(&mut self) {
        self.world.end_scheduled_fluid_tick_batch(&self.batch);
    }
}

struct TickingReadinessCandidate {
    pos: ChunkPos,
    holder: Arc<ChunkHolder>,
    desired: TickingReadiness,
    target: TickingReadiness,
}

#[derive(Default)]
struct ReadinessReconcileResult {
    snapshot_changed: bool,
    post_process_generation: Duration,
    post_process_chunk_count: usize,
    post_process_position_count: usize,
    candidate_count: usize,
}

/// A map of chunks managing their state, loading, and generation.
pub struct ChunkMap {
    /// Map of active chunks.
    pub(crate) chunks: scc::HashMap<ChunkPos, Arc<ChunkHolder>, FxBuildHasher>,
    /// Map of chunks currently being unloaded.
    pub(crate) unloading_chunks: scc::HashMap<ChunkPos, Arc<ChunkHolder>, FxBuildHasher>,
    /// Queue of pending generation tasks.
    pub pending_generation_tasks: SyncMutex<Vec<Arc<ChunkGenerationTask>>>,
    /// Tracker for generation, save, and unload tasks.
    pub task_tracker: TaskTracker,
    /// Authoritative ticket storage and loading/simulation propagation.
    scheduling: ChunkSchedulingCoordinator,
    /// Serializes live and startup chunk-phase drivers.
    source_phase_guard: SyncMutex<()>,
    /// Full status completions awaiting lifecycle-boundary reconciliation.
    full_publications: Arc<FullPublicationQueue>,
    /// Incremental radius-1/radius-2 Full-neighborhood state.
    full_neighborhood: SyncMutex<FullNeighborhoodIndex>,
    /// Readiness-driven chunk views published at lifecycle boundaries.
    ticking_chunks: ArcSwap<TickingChunkSnapshot>,
    /// Final-unload callbacks waiting for the serialized lifecycle boundary.
    finalized_block_entity_unloads: SyncMutex<Vec<FinalizedBlockEntityUnload>>,
    /// The world generation context.
    pub world_gen_context: Arc<WorldGenContext>,
    /// The thread pool to use for chunk generation (throughput-oriented).
    pub generation_pool: Arc<ThreadPool>,
    /// The thread pool to use for CPU-heavy chunk persistence work.
    chunk_encoding_pool: Arc<ThreadPool>,
    /// The thread pool to use for chunk ticking (latency-oriented).
    //pub tick_pool: Arc<ThreadPool>,
    /// The runtime to use for chunk tasks.
    pub chunk_runtime: Arc<Runtime>,
    /// Storage backend for chunk saving and loading.
    pub storage: Arc<ChunkStorage>,
    /// Chunk holders with pending block changes to broadcast.
    pub chunks_to_broadcast: SyncMutex<Vec<Arc<ChunkHolder>>>,
    /// Coalesced light changes and drained-but-not-yet-applied light work.
    light_updates: SyncMutex<LightUpdateState>,
    /// Notifies save barriers when in-flight light propagation state changes.
    light_updates_progress_notify: Notify,
    /// Radius-2 work-window gate for light-engine worksets.
    light_work_window_gate: Arc<LightWorkWindowGate>,
    /// Number of top-level generation tasks currently running.
    running_generation_tasks: AtomicUsize,
    /// Wakes the generation refill loop when pending/running task state changes.
    generation_refill_notify: Notify,
    /// Cancels the generation refill loop without cancelling active generation tasks.
    generation_refill_cancel_token: CancellationToken,
    /// Fast shutdown flag for the generation refill loop.
    generation_refill_stopped: AtomicBool,
    /// Whether the notify-driven refill loop has been started for this map.
    generation_refill_started: AtomicBool,
    /// Parent cancellation token for all generation tasks.
    /// Child tokens are created per-task; cancelling this cancels everything.
    pub cancel_token: CancellationToken,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct GenerationTaskPriority {
    simulation_bucket: u8,
    simulation_level: ChunkTicketLevel,
    load_level: ChunkTicketLevel,
}

impl GenerationTaskPriority {
    const fn for_levels(
        load_level: Option<ChunkTicketLevel>,
        simulation_level: Option<ChunkTicketLevel>,
    ) -> Self {
        let simulation_bucket = if simulation_level.is_some() { 0 } else { 1 };
        Self {
            simulation_bucket,
            simulation_level: match simulation_level {
                Some(level) => level,
                None => ChunkTicketLevel::MAX,
            },
            load_level: match load_level {
                Some(level) => level,
                None => ChunkTicketLevel::MAX,
            },
        }
    }
}

struct RunningGenerationTaskPermit {
    chunk_map: Arc<ChunkMap>,
    task: Arc<ChunkGenerationTask>,
}

impl Drop for RunningGenerationTaskPermit {
    fn drop(&mut self) {
        self.task
            .center_holder()
            .clear_generation_task_if_current(&self.task);
        self.chunk_map
            .running_generation_tasks
            .fetch_sub(1, Ordering::AcqRel);
        self.chunk_map.notify_generation_refill();
    }
}

impl ChunkMap {
    /// Creates a new chunk map with a custom storage backend.
    ///
    /// This allows using different storage implementations (disk, RAM, etc.).
    #[must_use]
    #[expect(
        clippy::too_many_arguments,
        reason = "chunk-map construction requires its world and scheduling configuration"
    )]
    pub fn new_with_storage(
        chunk_runtime: Arc<Runtime>,
        world: Weak<World>,
        dimension_type: DimensionTypeRef,
        sea_level: i32,
        view_distance: u8,
        simulation_distance: u8,
        storage: Arc<ChunkStorage>,
        generator: Arc<ChunkGeneratorType>,
        generation_pool: Arc<ThreadPool>,
    ) -> Self {
        let chunk_encoding_pool = Arc::clone(&generation_pool);
        Self::new_with_storage_and_ticket_storage(
            chunk_runtime,
            world,
            dimension_type,
            sea_level,
            storage,
            generator,
            generation_pool,
            chunk_encoding_pool,
            view_distance,
            simulation_distance,
            ChunkTicketStorage::new(),
        )
    }

    #[must_use]
    #[expect(
        clippy::too_many_arguments,
        reason = "extends ChunkMap::new_with_storage with restored runtime ticket state"
    )]
    pub(crate) fn new_with_storage_and_ticket_storage(
        chunk_runtime: Arc<Runtime>,
        world: Weak<World>,
        dimension_type: DimensionTypeRef,
        sea_level: i32,
        storage: Arc<ChunkStorage>,
        generator: Arc<ChunkGeneratorType>,
        generation_pool: Arc<ThreadPool>,
        chunk_encoding_pool: Arc<ThreadPool>,
        view_distance: u8,
        simulation_distance: u8,
        ticket_storage: ChunkTicketStorage,
    ) -> Self {
        let full_publications = Arc::new(FullPublicationQueue::default());

        Self {
            chunks: scc::HashMap::default(),
            unloading_chunks: scc::HashMap::default(),
            pending_generation_tasks: SyncMutex::new(Vec::new()),
            task_tracker: TaskTracker::new(),
            scheduling: ChunkSchedulingCoordinator::new(
                ticket_storage,
                view_distance,
                simulation_distance,
            ),
            source_phase_guard: SyncMutex::new(()),
            full_publications,
            full_neighborhood: SyncMutex::new(FullNeighborhoodIndex::default()),
            ticking_chunks: ArcSwap::from_pointee(TickingChunkSnapshot::default()),
            finalized_block_entity_unloads: SyncMutex::new(Vec::new()),
            world_gen_context: Arc::new(WorldGenContext::new(
                generator,
                world,
                dimension_type.min_y,
                dimension_type.height,
                sea_level,
            )),
            generation_pool,
            chunk_encoding_pool,
            chunk_runtime,
            storage,
            chunks_to_broadcast: SyncMutex::new(Vec::new()),
            light_updates: SyncMutex::new(LightUpdateState::default()),
            light_updates_progress_notify: Notify::new(),
            light_work_window_gate: Arc::new(LightWorkWindowGate::new()),
            running_generation_tasks: AtomicUsize::new(0),
            generation_refill_notify: Notify::new(),
            generation_refill_cancel_token: CancellationToken::new(),
            generation_refill_stopped: AtomicBool::new(false),
            generation_refill_started: AtomicBool::new(false),
            cancel_token: CancellationToken::new(),
        }
    }

    pub(crate) fn light_work_window_gate(&self) -> Arc<LightWorkWindowGate> {
        Arc::clone(&self.light_work_window_gate)
    }

    /// Starts the notify-driven generation refill loop for this chunk map.
    pub fn start_generation_refill_loop(self: &Arc<Self>) {
        if self.generation_refill_started.swap(true, Ordering::AcqRel) {
            return;
        }

        let chunk_map = Arc::clone(self);
        self.task_tracker.spawn_on(
            async move {
                loop {
                    tokio::select! {
                        () = chunk_map.generation_refill_cancel_token.cancelled() => break,
                        () = chunk_map.generation_refill_notify.notified() => {
                            chunk_map.run_generation_tasks_b();
                        }
                    }
                }
            },
            self.chunk_runtime.handle(),
        );
    }

    /// Stops the generation refill loop and cancels work that has not started.
    /// Active generation tasks are left alone for the task tracker to drain.
    pub fn stop_generation_refill_loop(&self) {
        self.generation_refill_stopped
            .store(true, Ordering::Release);
        self.generation_refill_cancel_token.cancel();
        self.generation_refill_notify.notify_waiters();

        let pending = mem::take(&mut *self.pending_generation_tasks.lock());
        for task in pending {
            task.cancel();
            task.center_holder().clear_generation_task_if_current(&task);
        }
    }

    pub(crate) fn notify_generation_refill(&self) {
        self.generation_refill_notify.notify_one();
    }

    fn run_or_notify_generation_refill(&self) {
        if self.generation_refill_started.load(Ordering::Acquire) {
            self.notify_generation_refill();
        } else {
            self.run_generation_tasks_b();
        }
    }

    /// Whether an active holder permits Full status, including pending generation.
    pub(crate) fn has_chunk(&self, pos: ChunkPos) -> bool {
        self.lookup_active_holder(pos)
            .is_some_and(|holder| !holder.is_status_disallowed(ChunkStatus::Full))
    }

    /// Executes a function with access to a fully loaded chunk.
    /// Returns `None` if the chunk is not loaded or not at Full status.
    pub fn with_full_chunk<F, R>(&self, pos: ChunkPos, f: F) -> Option<R>
    where
        F: FnOnce(FullChunkRef<'_>) -> R,
    {
        let holder = self.lookup_active_holder(pos)?;
        if holder.is_status_disallowed(ChunkStatus::Full) {
            return None;
        }
        holder.try_full_chunk().map(f)
    }

    /// Reads a live block state from a fully loaded chunk.
    /// Returns `None` if the chunk is not loaded or not at Full status.
    #[inline]
    pub(crate) fn full_chunk_block_state(&self, pos: BlockPos) -> Option<BlockStateId> {
        full_block_state_or_insert_with(self, pos, |chunk_pos| self.load_active_holder(chunk_pos))
    }

    /// Returns the active holder for a fully loaded chunk.
    pub(crate) fn active_full_chunk_holder(&self, pos: ChunkPos) -> Option<Arc<ChunkHolder>> {
        let holder = self.lookup_active_holder(pos)?;
        if holder.is_status_disallowed(ChunkStatus::Full)
            || holder.try_chunk(ChunkStatus::Full).is_none()
        {
            return None;
        }
        Some(holder)
    }

    /// Inserts a non-simulated holder into an empty gameplay view for worldgen benchmarks.
    ///
    /// Runtime lifecycle code must use ticket-driven insertion. Benchmark holders
    /// cannot enter a ticking snapshot, so bulk fixture construction needs no rebuild.
    #[doc(hidden)]
    #[cfg(feature = "benchmark-support")]
    pub fn insert_benchmark_chunk_holder(&self, pos: ChunkPos, holder: Arc<ChunkHolder>) {
        assert!(holder.simulation_level().is_none());
        assert!(self.ticking_chunks.load().block.is_empty());
        let _ = self.chunks.insert_sync(pos, holder);
    }

    #[inline]
    fn lookup_active_holder(&self, pos: ChunkPos) -> Option<Arc<ChunkHolder>> {
        lookup_or_insert_with(self, pos, || self.load_active_holder(pos))
    }

    /// Resolves a holder from the active map, bypassing the gameplay lookup cache.
    #[inline]
    fn load_active_holder(&self, pos: ChunkPos) -> Option<Arc<ChunkHolder>> {
        self.chunks.read_sync(&pos, |_, holder| Arc::clone(holder))
    }

    /// Returns whether an active full chunk is currently block ticking.
    #[must_use]
    pub(crate) fn is_block_ticking_full_chunk_loaded(&self, pos: ChunkPos) -> bool {
        self.lookup_active_holder(pos).is_some_and(|holder| {
            is_block_ticking(holder.load_level())
                && holder.ticking_readiness_snapshot().is_block_ticking()
        })
    }

    /// Returns whether the chunk is in block simulation range with confirmed r1 readiness.
    #[must_use]
    pub fn is_block_ticking_full_chunk_simulated(&self, pos: ChunkPos) -> bool {
        self.lookup_active_holder(pos).is_some_and(|holder| {
            is_block_ticking(holder.simulation_level())
                && holder.ticking_readiness_snapshot().is_block_ticking()
        })
    }

    /// Returns whether the simulation tickets put this chunk in entity-ticking range.
    #[must_use]
    pub(crate) fn in_entity_ticking_range(&self, pos: ChunkPos) -> bool {
        is_entity_ticking(self.scheduling.simulation_level(pos))
    }

    /// Executes a function with access to a chunk at the requested generation status or later.
    /// Returns `None` if the chunk is not loaded or has not reached the requested status.
    pub(crate) fn with_chunk_at_status<F, R>(
        &self,
        pos: ChunkPos,
        status: ChunkStatus,
        f: F,
    ) -> Option<R>
    where
        F: FnOnce(&Chunk) -> R,
    {
        let chunk_holder = self.lookup_active_holder(pos)?;
        // Holders retain completed higher-status data for saving and quick revival. Gameplay
        // lookups must still honor the currently permitted generation status.
        if chunk_holder.is_status_disallowed(status) {
            return None;
        }
        let chunk = chunk_holder.try_chunk(status)?;
        Some(f(chunk))
    }

    #[cfg(test)]
    pub(crate) fn queue_test_player_ticket_add(
        &self,
        pos: ChunkPos,
        player_id: uuid::Uuid,
    ) -> ChunkTicketReceipt {
        self.scheduling
            .queue_player_ticket_operation(PlayerTicketOperation::Add { pos, player_id })
    }

    #[cfg(test)]
    pub(crate) fn queue_test_player_ticket_remove(
        &self,
        pos: ChunkPos,
        player_id: uuid::Uuid,
    ) -> ChunkTicketReceipt {
        self.scheduling
            .queue_player_ticket_operation(PlayerTicketOperation::Remove { pos, player_id })
    }

    pub(crate) fn acquire_chunk_request_leases(
        &self,
        positions: &[ChunkPos],
        ticket_level: ChunkTicketLevel,
    ) -> Option<ChunkTicketReceipt> {
        self.scheduling
            .acquire_chunk_request_leases(positions.iter().copied(), ticket_level)
    }

    pub(crate) fn release_chunk_request_leases(
        &self,
        positions: &[ChunkPos],
        ticket_level: ChunkTicketLevel,
    ) -> Option<ChunkTicketReceipt> {
        self.scheduling
            .release_chunk_request_leases(positions.iter().copied(), ticket_level)
    }

    pub(crate) fn is_ticket_receipt_committed(&self, receipt: ChunkTicketReceipt) -> bool {
        self.scheduling.is_receipt_committed(receipt)
    }

    /// Schedules work for a worker's existing holder while its generation
    /// dependencies are protected against chunk-source lifecycle changes.
    pub(crate) fn schedule_existing_chunk_generation(
        self: &Arc<Self>,
        holder: &Arc<ChunkHolder>,
        status: ChunkStatus,
    ) -> bool {
        let _source_phase_guard = self.source_phase_guard.lock();
        let active = self
            .chunks
            .read_sync(&holder.get_pos(), |_, active| Arc::ptr_eq(holder, active))
            .unwrap_or(false);
        if !active || holder.is_status_disallowed(status) {
            return false;
        }
        let mut generation_batch = GenerationTaskBatch::new(self);
        if holder.schedule_chunk_generation_task_b(status, &mut generation_batch) {
            generation_batch.enqueue();
            self.notify_generation_refill();
        }
        true
    }

    /// Waits for the chunk-source phase to install a request's ticket, then for
    /// the holder to publish the requested status.
    pub(crate) async fn wait_for_requested_chunk(
        &self,
        receipt: ChunkTicketReceipt,
        pos: ChunkPos,
        status: ChunkStatus,
    ) -> io::Result<Arc<ChunkHolder>> {
        let ready = async {
            self.scheduling.wait_for_receipt(receipt).await;
            let holder = self
                .chunks
                .read_sync(&pos, |_, holder| Arc::clone(holder))
                .ok_or_else(|| io::Error::other(format!("committed request lost chunk {pos:?}")))?;
            if holder.await_chunk_or_load_error(status).await?.is_none() {
                return Err(io::Error::other(format!(
                    "chunk {pos:?} cannot reach requested status {status:?}"
                )));
            }
            Ok(holder)
        };
        tokio::select! {
            result = ready => result,
            () = self.cancel_token.cancelled() => Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "chunk generation was cancelled",
            )),
        }
    }

    /// Drives startup scheduling until a full square is ready, runs `f`, then
    /// removes the temporary ticket.
    pub(crate) async fn with_full_chunks_in_radius<F, R>(
        self: &Arc<Self>,
        center: ChunkPos,
        radius: u8,
        f: F,
    ) -> Option<R>
    where
        F: FnOnce() -> R,
    {
        let ticket_level = ChunkTicketLevel::for_full_chunk_radius(radius);
        let lease = ChunkRequestLease::new(Arc::clone(self), Box::new([center]), ticket_level);
        let Some(ticket_receipt) = lease.submission_receipt else {
            unreachable!("one chunk request lease must produce a receipt");
        };
        let radius = i32::from(radius);

        loop {
            self.advance_scheduling();
            if self.is_ticket_receipt_committed(ticket_receipt)
                && self.full_square_is_ready(center, radius)
            {
                break;
            }

            if self.cancel_token.is_cancelled() {
                drop(lease);
                self.advance_scheduling();
                return None;
            }

            sleep(Duration::from_millis(10)).await;
        }

        let result = f();
        drop(lease);
        self.advance_scheduling();

        Some(result)
    }

    /// Adds or refreshes vanilla's post-portal chunk ticket.
    pub(crate) fn place_portal_ticket(&self, ticket_position: BlockPos) {
        let center = ChunkPos::from_block_pos(ticket_position);
        self.scheduling.add_or_refresh_portal_ticket(center);
    }

    /// Advances eligible timed chunk tickets by one server tick.
    pub(crate) fn tick_timed_tickets(&self) {
        let expirations = self.eligible_timed_ticket_expirations();
        self.scheduling.tick_timed_tickets(&expirations);
    }

    fn eligible_timed_ticket_expirations(&self) -> Vec<TimedTicketExpiration> {
        // Holder readiness is checked without holding the ticket-ingress lock.
        let mut expirations = self.scheduling.timed_ticket_expirations();
        expirations.retain(|expiration| {
            expiration.can_expire_if_unloaded() || self.can_timed_ticket_expire(expiration.pos())
        });
        expirations
    }

    pub(crate) fn persistent_chunk_tickets(&self) -> PersistentChunkTickets {
        self.scheduling.persistent_chunk_tickets()
    }

    fn can_timed_ticket_expire(&self, pos: ChunkPos) -> bool {
        self.chunks
            .read_sync(&pos, |_, holder| holder.is_ready_for_saving())
            .unwrap_or(true)
    }

    fn full_square_is_ready(&self, center: ChunkPos, radius: i32) -> bool {
        for dz in -radius..=radius {
            for dx in -radius..=radius {
                let pos = ChunkPos::new(center.0.x + dx, center.0.y + dz);
                let Some(holder) = self.chunks.read_sync(&pos, |_, holder| Arc::clone(holder))
                else {
                    return false;
                };
                if holder.try_chunk(ChunkStatus::Full).is_none() {
                    return false;
                }
            }
        }
        true
    }

    /// Broadcasts pending block changes and completed light changes to nearby players.
    #[expect(
        clippy::too_many_lines,
        reason = "block and light packet construction share the same holder drain"
    )]
    pub fn broadcast_changed_chunks(&self) {
        self.propagate_queued_light_changes();

        let holders = {
            let mut guard = self.chunks_to_broadcast.lock();
            if guard.is_empty() {
                return;
            }
            mem::take(&mut *guard)
        };

        let mut world = None;

        for holder in holders {
            let chunk_pos = holder.get_pos();
            // Vanilla publishes block changes independently of unfinished light propagation.
            let world = world.get_or_insert_with(|| self.world_gen_context.world());
            let has_skylight = world.dimension_type.has_skylight;
            let min_y = holder.min_y();
            holder.clear_broadcast_queued();

            let light_changes = holder.take_changed_light_sections();
            // Take all pending changes from this chunk holder
            let changes_by_section = holder.take_changed_blocks();
            let has_publishable_light_changes =
                !light_changes.block.is_empty() || (has_skylight && !light_changes.sky.is_empty());

            if !has_publishable_light_changes && changes_by_section.is_empty() {
                continue;
            }

            if has_publishable_light_changes
                && let Some(chunk) = holder.try_chunk(ChunkStatus::Full)
            {
                let tracking_players = world.get_light_packet_tracking_players(chunk_pos);
                if !tracking_players.is_empty() {
                    let light_data = {
                        let light = chunk.light();
                        let sky_sections = if has_skylight {
                            light_changes.sky.as_slice()
                        } else {
                            &[]
                        };
                        build_chunk_light_update_packet_for_sections(
                            chunk_pos,
                            &light,
                            has_skylight,
                            sky_sections,
                            &light_changes.block,
                        )
                    };
                    let light_packet = CLightUpdate {
                        x: chunk_pos.0.x,
                        z: chunk_pos.0.y,
                        light_data,
                    };

                    let Ok(encoded) = EncodedPacket::from_bare(
                        light_packet,
                        world.compression,
                        ConnectionProtocol::Play,
                    ) else {
                        log::warn!("Failed to encode light update packet");
                        continue;
                    };

                    for entity_id in &tracking_players {
                        if let Some(player) = world.players.get_by_entity_id(*entity_id) {
                            player.connection.send_encoded(encoded.clone());
                        }
                    }
                }
            }

            if changes_by_section.is_empty() {
                continue;
            }

            // Get players whose client already has the base chunk packet.
            let tracking_players = world.get_packet_tracking_players(chunk_pos);
            if tracking_players.is_empty() {
                continue;
            }

            // For each section with changes, send appropriate packet
            for (section_index, changed_positions) in changes_by_section {
                let section_y = min_y / 16 + section_index as i32;
                let section_pos = SectionPos::new(chunk_pos.0.x, section_y, chunk_pos.0.y);

                if changed_positions.len() == 1 {
                    // Single block change - use CBlockUpdate
                    let Some(&packed) = changed_positions.iter().next() else {
                        continue;
                    };
                    let block_pos = section_pos.relative_to_block_pos(packed);
                    let block_state = world.get_block_state(block_pos);

                    tracing::trace!(
                        ?block_pos,
                        ?block_state,
                        player_count = tracking_players.len(),
                        "Broadcasting single block update"
                    );

                    let update_packet = CBlockUpdate {
                        pos: block_pos,
                        block_state,
                    };

                    let Ok(encoded) = EncodedPacket::from_bare(
                        update_packet,
                        world.compression,
                        ConnectionProtocol::Play,
                    ) else {
                        log::warn!("Failed to encode block update packet");
                        continue;
                    };

                    for entity_id in &tracking_players {
                        if let Some(player) = world.players.get_by_entity_id(*entity_id) {
                            player.connection.send_encoded(encoded.clone());
                        }
                    }
                    world.broadcast_block_entity_if_needed(block_pos);
                } else {
                    // Multiple block changes - use CSectionBlocksUpdate
                    let changes: Vec<BlockChange> = changed_positions
                        .iter()
                        .map(|&packed| {
                            let block_pos = section_pos.relative_to_block_pos(packed);
                            let block_state = world.get_block_state(block_pos);
                            BlockChange {
                                pos: packed,
                                block_state,
                            }
                        })
                        .collect();

                    tracing::trace!(
                        change_count = changes.len(),
                        ?section_pos,
                        player_count = tracking_players.len(),
                        "Broadcasting section block updates"
                    );

                    let packet = CSectionBlocksUpdate {
                        section_pos,
                        changes,
                    };

                    let Ok(encoded) = EncodedPacket::from_bare(
                        packet,
                        world.compression,
                        ConnectionProtocol::Play,
                    ) else {
                        log::warn!("Failed to encode section block update packet");
                        continue;
                    };

                    for entity_id in &tracking_players {
                        if let Some(player) = world.players.get_by_entity_id(*entity_id) {
                            player.connection.send_encoded(encoded.clone());
                        }
                    }
                    for &packed in &changed_positions {
                        let block_pos = section_pos.relative_to_block_pos(packed);
                        world.broadcast_block_entity_if_needed(block_pos);
                    }
                }
            }
        }
    }

    /// Advances inhabited time for loaded Full chunks that are natural-spawn candidates.
    ///
    /// Vanilla's spawn-candidate tracker only retains chunks near a non-spectator
    /// player, and `collectSpawningChunks` still requires the chunk center to be
    /// within 128 blocks of that player.
    fn tick_spawning_chunks(&self, world: &World) {
        let mut player_positions = Vec::new();
        world.players.iter_players(|_, player| {
            if !player.is_spectator() {
                player_positions.push(player.position());
            }
            true
        });
        // The radius square bounds every chunk within spawn distance, so checking
        // distance against the producing player yields the full spawning set.
        // The set dedups chunks near several players so each ticks once.
        let mut spawning_chunks = FxHashSet::default();
        for &position in &player_positions {
            let ChunkPos(center) = ChunkPos::from_entity_pos(position);
            for x in center.x - NATURAL_SPAWN_CHUNK_RADIUS..=center.x + NATURAL_SPAWN_CHUNK_RADIUS {
                for z in
                    center.y - NATURAL_SPAWN_CHUNK_RADIUS..=center.y + NATURAL_SPAWN_CHUNK_RADIUS
                {
                    let pos = ChunkPos::new(x, z);
                    let delta_x = f64::from(pos.middle_block_x()) - position.x;
                    let delta_z = f64::from(pos.middle_block_z()) - position.z;
                    if delta_x * delta_x + delta_z * delta_z
                        < SPAWN_CANDIDATE_PLAYER_DISTANCE_SQUARED
                        && spawning_chunks.insert(pos)
                    {
                        self.tick_spawning_chunk(pos);
                    }
                }
            }
        }
    }

    fn tick_spawning_chunk(&self, pos: ChunkPos) {
        let Some(holder) = self.chunks.read_sync(&pos, |_, holder| Arc::clone(holder)) else {
            return;
        };
        if !is_block_ticking(holder.load_level())
            || !holder.ticking_readiness_snapshot().is_block_ticking()
        {
            return;
        }
        if let Some(chunk) = holder.try_full_chunk() {
            chunk.common().increment_inhabited_time();
        }
    }

    /// Processes chunk updates, ticks chunks, and executes ready scheduled ticks.
    ///
    /// # Arguments
    /// * `world` - The world reference (needed for executing scheduled tick callbacks)
    /// Game tick: scheduled ticks, the unified chunk-source phase, random ticks,
    /// broadcasts, and unload handoff. Generation and persistence work remain async.
    #[instrument(level = "trace", skip(self, world), name = "chunk_map_game_tick")]
    pub fn tick_game(
        self: &Arc<Self>,
        world: &Arc<World>,
        tick_count: u64,
        random_tick_speed: u32,
        runs_normally: bool,
    ) -> ChunkMapGameTickTimings {
        let _source_phase_guard = self.source_phase_guard.lock();
        let mut timings = ChunkMapGameTickTimings::default();

        if tick_count.is_multiple_of(100) {
            tracing::debug!(
                chunks = self.chunks.len(),
                unloading = self.unloading_chunks.len(),
                "Chunk map status"
            );
        }

        if runs_normally {
            let lookup_cache_scope = GameplayChunkLookupCacheScope::enter(self);
            let _span = tracing::trace_span!("collect_tickable").entered();
            let start = Instant::now();
            let tickable_chunks = self.ticking_chunks.load();
            timings.collect_tickable = start.elapsed();
            if !tickable_chunks.block.is_empty() {
                let _span = tracing::trace_span!(
                    "scheduled_ticks",
                    block_ticking_count = tickable_chunks.block.len(),
                    total_chunks = self.chunks.len()
                )
                .entered();
                let start = Instant::now();
                // Block and fluid collection share the same post-`tick_time`
                // timestamp even though block callbacks run between the phases.
                let current_tick = world.game_time();
                let ready_block_ticks =
                    Self::collect_scheduled_block_ticks(world, &tickable_chunks, current_tick);
                Self::execute_scheduled_block_ticks(world, ready_block_ticks);

                let ready_fluid_ticks =
                    Self::collect_scheduled_fluid_ticks(world, &tickable_chunks, current_tick);
                Self::execute_scheduled_fluid_ticks(world, ready_fluid_ticks);
                timings.tick_chunks += start.elapsed();
            }
            timings.lookup_cache.merge(lookup_cache_scope.finish());
        }

        // Vanilla purges stale tickets only during normal level ticks, then
        // propagates simulation and loading levels together in ServerChunkCache::tick.
        if runs_normally {
            self.tick_timed_tickets();
        }
        timings.scheduling = self.run_chunk_source_updates();

        {
            let lookup_cache_scope = GameplayChunkLookupCacheScope::enter(self);
            let _span = tracing::trace_span!("collect_tickable").entered();
            let start = Instant::now();
            let tickable_chunks = self.ticking_chunks.load();
            timings.collect_tickable += start.elapsed();
            timings.total_chunks = self.chunks.len();
            timings.tickable_count = tickable_chunks.block.len();

            if runs_normally {
                self.tick_spawning_chunks(world);
            }

            if runs_normally && random_tick_speed > 0 && !tickable_chunks.block.is_empty() {
                let _span = tracing::trace_span!(
                    "random_chunk_ticks",
                    block_ticking_count = tickable_chunks.block.len(),
                    total_chunks = timings.total_chunks
                )
                .entered();
                let start = Instant::now();
                // Intentional Steel difference: this uses Vanilla's coordinate LCG,
                // but seeds it per tick from runtime RNG instead of sharing Level RNG.
                let mut random_positions = BlockRandomPositionGenerator::from_runtime_rng();
                for &index in &tickable_chunks.random_chunk_indices {
                    // Vanilla random chunk ticks use the entity-ticking range but only
                    // require the same confirmed block-ticking chunk used by scheduled ticks.
                    let tickable_chunk = &tickable_chunks.block[index];
                    if tickable_chunk.randomly_ticking_sections.is_empty() {
                        continue;
                    }
                    if let Some(chunk) = tickable_chunk.holder.try_full_chunk() {
                        chunk.tick_random_blocks(world, random_tick_speed, &mut random_positions);
                    }
                }
                timings.tick_chunks += start.elapsed();
            }
            timings.lookup_cache.merge(lookup_cache_scope.finish());
        }

        {
            let _span = tracing::trace_span!("broadcast_changes").entered();
            let start = Instant::now();
            self.broadcast_changed_chunks();
            timings.broadcast_changes = start.elapsed();
        }

        {
            let _span = tracing::trace_span!("process_unloads").entered();
            let start = Instant::now();
            self.process_unloads();
            timings.scheduling.process_unloads = start.elapsed();
        }

        timings
    }

    /// Runs the chunk-source phase outside a live game tick.
    ///
    /// # Calling constraint
    ///
    /// This startup, pregeneration, and test helper must not overlap
    /// [`Self::tick_game`]. Live worlds run the same work from `tick_game`.
    #[instrument(level = "trace", skip(self), name = "advance_chunk_scheduling")]
    pub(crate) fn advance_scheduling(self: &Arc<Self>) -> ChunkMapSchedulingTimings {
        let _source_phase_guard = self.source_phase_guard.lock();
        let mut timings = self.run_chunk_source_updates();
        let start = Instant::now();
        self.process_unloads();
        timings.process_unloads = start.elapsed();
        timings
    }

    /// Flint entry point for [`Self::advance_scheduling`].
    ///
    /// Exposed only with the `test-framework` feature; the same calling constraint applies.
    #[cfg(feature = "test-framework")]
    pub fn flint_advance_scheduling(self: &Arc<Self>) -> ChunkMapSchedulingTimings {
        self.advance_scheduling()
    }

    fn apply_simulation_changes(
        &self,
        changes: &[SimulationLevelChange],
        snapshot_dirty: &mut Vec<ChunkPos>,
    ) -> bool {
        let world = self.world_gen_context.world();
        let mut snapshot_changed = false;
        for change in changes {
            let Some(holder) = self
                .chunks
                .read_sync(&change.pos, |_, holder| Arc::clone(holder))
            else {
                continue;
            };
            let previous_level = holder.simulation_level();
            if previous_level == change.new_level {
                continue;
            }

            let readiness = holder.ticking_readiness_snapshot().readiness();
            let previous_visibility = holder.entity_visibility();
            holder.set_simulation_level(change.new_level);
            let previous_membership = Self::ticking_snapshot_membership(readiness, previous_level);
            let current_membership = Self::ticking_snapshot_membership(readiness, change.new_level);
            if previous_membership != current_membership {
                snapshot_changed = true;
                snapshot_dirty.push(change.pos);
            }
            let new_visibility = holder.entity_visibility();
            if previous_visibility != new_visibility
                && holder.try_chunk(ChunkStatus::Empty).is_some()
            {
                world.update_entity_chunk_visibility(change.pos, new_visibility);
            }
        }
        snapshot_changed
    }

    #[expect(
        clippy::too_many_lines,
        reason = "the ordered chunk-source commit is kept together so its Vanilla phase guarantees stay auditable"
    )]
    fn run_chunk_source_updates(self: &Arc<Self>) -> ChunkMapSchedulingTimings {
        // Gameplay caches retain misses as well as holders, so their scopes must
        // end before active-map membership changes, as in Vanilla's clearCache.
        debug_assert!(!GameplayChunkLookupCacheScope::is_active_for(self));
        let mut timings = ChunkMapSchedulingTimings::default();
        let mut batch = {
            let _span = tracing::trace_span!("ticket_updates").entered();
            let start = Instant::now();
            let world = self.world_gen_context.world();
            let batch = self
                .scheduling
                .run_all_updates(world.view_distance, world.simulation_distance);
            timings.ticket_updates = start.elapsed();
            batch
        };

        {
            let _span = tracing::trace_span!("block_entity_unloads").entered();
            let start = Instant::now();
            // Finalized old holders leave the block-entity world before a new holder at
            // the same position can be committed and activated below.
            self.finish_block_entity_unloads();
            timings.block_entity_unloads = start.elapsed();
        }

        // Positions whose published snapshot membership changed this boundary.
        // Pushes happen exactly where the membership deltas below are reported,
        // so a non-empty set is equivalent to the previous rebuild trigger: every
        // membership input change (simulation level, readiness, Full presence,
        // active presence) reaches the snapshot through one of those deltas.
        // The publish re-derives membership from current holder state for these
        // positions, which also absorbs net-zero delta chains.
        let mut snapshot_dirty = Vec::new();
        let mut membership_reported_changed =
            self.apply_simulation_changes(&batch.simulation_changes, &mut snapshot_dirty);

        let (changed_positions, mut force_full_snapshot_rebuild, rebuild_readiness) = {
            let _span = tracing::trace_span!("readiness_demotions").entered();
            let start = Instant::now();
            let changed_positions = batch
                .load_changes
                .iter()
                .filter(|change| {
                    change.old_level.is_some_and(is_full) || change.new_level.is_some_and(is_full)
                })
                .map(|change| change.pos)
                .collect::<Vec<_>>();
            let mut force_full_snapshot_rebuild = false;
            let rebuild_readiness = match self
                .prepare_ticking_readiness_demotions(&batch.load_changes, &mut snapshot_dirty)
            {
                Ok(changed) => {
                    membership_reported_changed |= changed;
                    false
                }
                Err(error) => {
                    tracing::error!(
                        ?error,
                        "Full-neighborhood index invariant failed before lifecycle commit; rebuilding after the commit"
                    );
                    self.clear_all_ticking_readiness();
                    *self.full_neighborhood.lock() = FullNeighborhoodIndex::default();
                    force_full_snapshot_rebuild = true;
                    true
                }
            };
            timings.readiness_demotions = start.elapsed();
            (
                changed_positions,
                force_full_snapshot_rebuild,
                rebuild_readiness,
            )
        };

        let holders_to_schedule = {
            let _span = tracing::trace_span!("lifecycle_commit").entered();
            let start = Instant::now();
            let holders: Vec<(Arc<ChunkHolder>, ChunkTicketLevel)> = batch
                .load_changes
                .drain(..)
                .filter_map(|change| {
                    self.update_chunk_level(change.pos, change.new_level)
                        .zip(change.new_level)
                })
                .collect();
            timings.lifecycle_commit = start.elapsed();
            holders
        };

        let lookup_cache_scope = GameplayChunkLookupCacheScope::enter(self);
        let readiness_result = {
            let _span = tracing::trace_span!("readiness_reconcile").entered();
            let start = Instant::now();
            let result = if rebuild_readiness {
                force_full_snapshot_rebuild = true;
                match self.rebuild_ticking_readiness() {
                    Ok(result) => result,
                    Err(error) => self.recover_ticking_readiness_index(error),
                }
            } else {
                match self
                    .reconcile_ticking_readiness_measured(&changed_positions, &mut snapshot_dirty)
                {
                    Ok(result) => {
                        membership_reported_changed |= result.snapshot_changed;
                        result
                    }
                    Err(error) => {
                        force_full_snapshot_rebuild = true;
                        self.recover_ticking_readiness_index(error)
                    }
                }
            };
            timings.readiness_reconcile = start.elapsed();
            result
        };
        timings.lookup_cache = lookup_cache_scope.finish();
        timings.post_process_generation = readiness_result.post_process_generation;
        timings.post_process_chunk_count = readiness_result.post_process_chunk_count;
        timings.post_process_position_count = readiness_result.post_process_position_count;
        timings.readiness_candidate_count = readiness_result.candidate_count;

        // Pushes and the reported-change booleans are updated at the same sites,
        // so a non-empty dirty set is equivalent to the previous rebuild trigger.
        // The boolean check remains as a consistency net: a reported change
        // without any dirty position means a future edit broke that parity, and
        // falls back to a full rebuild rather than risking a stale snapshot.
        if force_full_snapshot_rebuild || (membership_reported_changed && snapshot_dirty.is_empty())
        {
            let _span = tracing::trace_span!("ticking_snapshot_rebuild").entered();
            let start = Instant::now();
            timings.ticking_chunk_count = self.rebuild_ticking_chunk_snapshot();
            timings.ticking_snapshot_rebuild = start.elapsed();
        } else if !snapshot_dirty.is_empty() {
            let _span = tracing::trace_span!("ticking_snapshot_rebuild").entered();
            let start = Instant::now();
            timings.ticking_chunk_count = self.apply_ticking_snapshot_updates(&snapshot_dirty);
            timings.ticking_snapshot_rebuild = start.elapsed();
        }

        {
            let _span = tracing::trace_span!("schedule_generation").entered();
            let start = Instant::now();
            timings.scheduled_count = {
                let mut generation_batch = GenerationTaskBatch::new(self);
                let requested = holders_to_schedule
                    .iter()
                    .filter(|(holder, level)| {
                        let Some(status) = generation_status(Some(*level)) else {
                            return false;
                        };
                        holder.schedule_chunk_generation_task_b(status, &mut generation_batch)
                    })
                    .count();
                generation_batch.enqueue();
                requested
            };
            timings.schedule_generation = start.elapsed();
        }

        {
            let _span = tracing::trace_span!("run_generation").entered();
            let start = Instant::now();
            self.run_or_notify_generation_refill();
            timings.run_generation = start.elapsed();
        }

        self.scheduling.publish_committed(batch.through_receipt);
        self.scheduling.recycle_update_batch(batch);
        timings
    }

    /// Returns full chunks whose simulation level currently allows entity ticks.
    pub fn tickable_full_chunk_positions(&self) -> Vec<ChunkPos> {
        let snapshot = self.ticking_chunks.load();
        snapshot
            .entity_indices
            .iter()
            .map(|&index| snapshot.block[index].pos)
            .collect()
    }

    /// Returns whether the chunk is full and currently allows entity ticks.
    pub fn is_entity_ticking_full_chunk_loaded(&self, pos: ChunkPos) -> bool {
        self.chunks
            .read_sync(&pos, |_, holder| holder.entity_visibility().is_ticking())
            .unwrap_or(false)
    }

    /// Captures the live state for an exact block-entity owner in an eligible holder.
    ///
    /// Holder data remains the outermost guard; the Full chunk view then acquires section
    /// and storage reads in the same order as block-state writers.
    pub(crate) fn block_entity_tick_state_if_owned(
        &self,
        holder: &Arc<ChunkHolder>,
        pos: BlockPos,
        expected: &SharedBlockEntity,
    ) -> Option<BlockStateId> {
        let chunk_pos = ChunkPos::from_block_pos(pos);
        let active = self
            .chunks
            .read_sync(&chunk_pos, |_, current| Arc::ptr_eq(current, holder))
            .unwrap_or(false);
        if !active
            || !is_block_ticking(holder.simulation_level())
            || !holder.ticking_readiness_snapshot().is_block_ticking()
        {
            return None;
        }

        holder
            .try_full_chunk()?
            .block_entity_tick_state_if_owned(pos, expected)
    }

    /// Re-selects one ticker from the live state without retaining a component lock
    /// across behavior selection or manager registration.
    pub(crate) fn reconcile_block_entity_ticker(&self, holder: &Arc<ChunkHolder>, pos: BlockPos) {
        let world = self.world_gen_context.world();
        let chunk_pos = ChunkPos::from_block_pos(pos);
        let active = self
            .chunks
            .read_sync(&chunk_pos, |_, current| Arc::ptr_eq(current, holder))
            .unwrap_or(false);
        if !active {
            world.block_entity_tickers().remove(holder, pos);
            return;
        }

        let target = {
            let Some(chunk) = holder.try_full_chunk() else {
                world.block_entity_tickers().remove(holder, pos);
                return;
            };
            chunk.block_entity_tick_target(pos)
        };
        let Some((state, block_entity)) = target else {
            world.block_entity_tickers().remove(holder, pos);
            return;
        };
        if block_entity.is_removed() {
            world.block_entity_tickers().remove(holder, pos);
            return;
        }

        let behavior = BLOCK_BEHAVIORS.get_behavior(state.get_block());
        let ticker = behavior.get_block_entity_ticker(&world, state, block_entity.get_type());
        let ticker = ticker.filter(|ticker| {
            let valid = ticker.accepts(block_entity.get_type());
            if !valid {
                tracing::error!(
                    block = %state.get_block().key,
                    block_entity_type = %block_entity.get_type().key,
                    ?pos,
                    "Block behavior returned a ticker for the wrong block-entity type"
                );
            }
            valid
        });
        world
            .block_entity_tickers()
            .reconcile(holder, block_entity, ticker);
    }

    pub(crate) fn activate_block_entities<'a>(
        &self,
        holders: impl IntoIterator<Item = &'a Arc<ChunkHolder>>,
    ) {
        for holder in holders {
            if !holder.load_level().is_some_and(is_full)
                || !self
                    .chunks
                    .read_sync(&holder.get_pos(), |_, active| Arc::ptr_eq(active, holder))
                    .unwrap_or(false)
                || !holder.is_full_status_initialized()
                || holder.published_status() != Some(ChunkStatus::Full)
            {
                continue;
            }
            let batch = {
                let Some(chunk) = holder.try_full_chunk() else {
                    continue;
                };
                chunk.prepare_block_entity_activation(holder)
            };
            let Some(batch) = batch else {
                continue;
            };
            for block_entity in batch.lifecycle_dispatchers {
                block_entity.dispatch_lifecycle_events();
            }
            for pos in batch.positions {
                {
                    let Some(chunk) = holder.try_full_chunk() else {
                        break;
                    };
                    chunk.reconcile_block_entity_game_event_listener(pos);
                }
                self.reconcile_block_entity_ticker(holder, pos);
            }
        }
    }

    fn finish_block_entity_unloads(&self) {
        let finalized = mem::take(&mut *self.finalized_block_entity_unloads.lock());
        if finalized.is_empty() {
            return;
        }

        let world = self.world_gen_context.world();
        for mut unload in finalized {
            let mut lifecycle_dispatchers = unload
                .holder
                .try_full_chunk()
                .map_or_default(|chunk| chunk.deactivate_block_entities(&unload.holder));
            world
                .block_entity_tickers()
                .remove_positions(&unload.holder, &unload.positions);
            lifecycle_dispatchers.append(&mut unload.lifecycle_dispatchers);
            for block_entity in lifecycle_dispatchers {
                block_entity.dispatch_lifecycle_events();
            }
        }
    }

    /// Places (or refreshes) the timeout ticket that keeps a thrown ender pearl's
    /// chunk loaded and ticking while it flies.
    ///
    /// Mirrors vanilla `ServerPlayer.placeEnderPearlTicket` →
    /// `chunkSource.addTicketWithRadius(ENDER_PEARL, chunk, 2)`. Re-placing the
    /// same ticket resets its countdown rather than stacking duplicates.
    // TODO: Steel records vanilla's FLAG_KEEP_DIMENSION_ACTIVE, but has no
    // idle-dimension system that consumes it yet.
    pub fn place_ender_pearl_ticket(&self, chunk: ChunkPos) {
        self.scheduling.add_or_refresh_ender_pearl_ticket(chunk);
    }
}

#[cfg(test)]
mod tests;
