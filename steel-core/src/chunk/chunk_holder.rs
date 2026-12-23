//! `ChunkHolder` manages chunk state and coordinates synchronous generation steps.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::{io, mem};
#[cfg(feature = "slow_chunk_gen")]
use std::{thread::sleep as thread_sleep, time::Duration};

use rustc_hash::FxHashSet;

use steel_utils::{
    BlockPos, ChunkPos, PackedSectionBlockPos, SectionPos,
    locks::{AsyncNotify, SyncMutex},
};

/// When `true`, each chunk generation stage sleeps after completing.
/// Set by the spawn progress display to make the terminal grid visible.
#[cfg(feature = "slow_chunk_gen")]
pub static SLOW_CHUNK_GEN: AtomicBool = AtomicBool::new(false);

#[cfg(feature = "slow_chunk_gen")]
const SLOW_CHUNK_GEN_DELAY: Duration = Duration::from_millis(200);

#[cfg(feature = "slow_chunk_gen")]
fn maybe_sleep_for_slow_chunk_gen() {
    if SLOW_CHUNK_GEN.load(Ordering::Relaxed) {
        thread_sleep(SLOW_CHUNK_GEN_DELAY);
    }
}

use crate::chunk::chunk_holder_cache::ChunkHolderCache;
use crate::chunk::chunk_pyramid::GENERATION_PYRAMID;
use crate::chunk::chunk_ticket_manager::{
    ChunkTicketLevel, generation_status, is_entity_ticking, is_full,
};
use crate::chunk::full_chunk_readiness::FullPublicationQueue;
use crate::chunk::light::{LightLayer, LightSectionRange};
use crate::chunk_saver::ChunkStorage;
use crate::entity::EntityVisibility;
use crate::worldgen::WorldGenContext;
use crate::{
    ChunkMap,
    chunk::{
        Chunk,
        chunk_pyramid::ChunkStep,
        full_chunk::{FullChunkPromotion, FullChunkRef},
        status::ChunkStatus,
    },
};

const STATUS_NONE: u8 = u8::MAX;
const UNPUBLISHED_STATUS: u8 = 0;
const NO_TICKET_LEVEL: u8 = u8::MAX;
const SAVE_LIFECYCLE_ACTIVE: u8 = 0;
const SAVE_LIFECYCLE_UNLOADING: u8 = 1;
const SAVE_LIFECYCLE_PREPARING: u8 = 2;

fn optional_ticket_level_raw(level: Option<ChunkTicketLevel>) -> u8 {
    level.map_or(NO_TICKET_LEVEL, ChunkTicketLevel::raw)
}

const fn optional_ticket_level_from_raw(raw: u8) -> Option<ChunkTicketLevel> {
    if raw == NO_TICKET_LEVEL {
        None
    } else {
        ChunkTicketLevel::new(raw)
    }
}

const fn encoded_published_status(status: ChunkStatus) -> u8 {
    status.get_index() as u8 + 1
}

fn decoded_published_status(status: u8) -> Option<ChunkStatus> {
    if status == UNPUBLISHED_STATUS {
        return None;
    }

    let decoded = ChunkStatus::from_index(usize::from(status - 1));
    assert!(
        decoded.is_some(),
        "invalid published chunk status: {status}"
    );
    decoded
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub(crate) enum TickingReadiness {
    Unready,
    BlockTicking,
    EntityTicking,
}

/// Exact ticking-readiness generation captured by concurrent consumers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TickingReadinessSnapshot(u64);

impl TickingReadinessSnapshot {
    #[must_use]
    pub(crate) const fn readiness(self) -> TickingReadiness {
        match self.0 & 0b11 {
            0 => TickingReadiness::Unready,
            1 => TickingReadiness::BlockTicking,
            2 => TickingReadiness::EntityTicking,
            _ => unreachable!(),
        }
    }

    #[must_use]
    pub(crate) const fn is_block_ticking(self) -> bool {
        matches!(
            self.readiness(),
            TickingReadiness::BlockTicking | TickingReadiness::EntityTicking
        )
    }

    #[must_use]
    pub(crate) const fn is_entity_ticking(self) -> bool {
        matches!(self.readiness(), TickingReadiness::EntityTicking)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PostProcessGenerationError {
    ChunkNotFull,
    WorldUnavailable,
}

#[derive(Debug, Default)]
struct ChangedLightSectionSets {
    sky: FxHashSet<SectionPos>,
    block: FxHashSet<SectionPos>,
}

/// Pending light sections to send to players tracking a chunk.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ChangedLightSections {
    /// Changed sky-light sections.
    pub sky: Vec<SectionPos>,
    /// Changed block-light sections.
    pub block: Vec<SectionPos>,
}

impl ChangedLightSections {
    /// Returns true when no light sections changed.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.sky.is_empty() && self.block.is_empty()
    }
}

/// Holds chunk data and coordinates generation state publication.
///
/// `published_status` is released only after the corresponding data and Full
/// tick containers are installed. Synchronous readers acquire it before
/// reading `data`; `status_changed` wakes async waiters so they can re-check
/// the atomic state.
pub struct ChunkHolder {
    data: OnceLock<Chunk>,
    published_status: AtomicU8,
    status_changed: AsyncNotify,
    /// Load failure on this chunk or one of its dependencies, retained for request waiters.
    generation_load_error: SyncMutex<Option<Arc<io::Error>>>,
    pos: ChunkPos,
    load_level: AtomicU8,
    simulation_level: AtomicU8,
    started_work: AtomicUsize,
    active_save_dependencies: AtomicUsize,
    /// Coordinates unloading revival with the short immutable save-preparation phase.
    save_lifecycle: AtomicU8,
    highest_allowed_status: AtomicU8,
    min_y: i32,
    height: i32,
    has_changed_sections: AtomicBool,
    queued_for_broadcast: AtomicBool,
    /// Monotonic revision for client-visible chunk packet content.
    packet_content_revision: AtomicU64,
    /// Packed ticking readiness generation. The low two bits store `TickingReadiness`.
    ticking_readiness: AtomicU64,
    /// Whether Full post-load initialization completed and was published for readiness.
    full_status_initialized: AtomicBool,
    full_publications: Weak<FullPublicationQueue>,
    /// Per-section sets of changed block positions, indexed by `(block_y - min_y) / 16`.
    changed_blocks_per_section: Box<[SyncMutex<FxHashSet<PackedSectionBlockPos>>]>,
    /// Changed light sections grouped by light layer.
    changed_light_sections: SyncMutex<ChangedLightSectionSets>,
}

/// Why a generation step did not publish its status.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ChunkStepError {
    /// The chunk's tickets no longer allow the status.
    #[error("the chunk may no longer reach this status")]
    Disallowed,
    /// Loading the chunk from storage failed.
    #[error(transparent)]
    Load(Arc<io::Error>),
}

struct StatusWorkClaim {
    holder: Arc<ChunkHolder>,
    status: ChunkStatus,
}

impl StatusWorkClaim {
    const fn new(holder: Arc<ChunkHolder>, status: ChunkStatus) -> Self {
        Self { holder, status }
    }
}

impl Drop for StatusWorkClaim {
    fn drop(&mut self) {
        self.holder.release_status_work_claim(self.status);
    }
}

pub(crate) struct ChunkSaveDependency {
    holder: Arc<ChunkHolder>,
}

impl ChunkSaveDependency {
    pub(crate) const fn holder(&self) -> &Arc<ChunkHolder> {
        &self.holder
    }
}

impl Drop for ChunkSaveDependency {
    fn drop(&mut self) {
        self.holder
            .active_save_dependencies
            .fetch_sub(1, Ordering::AcqRel);
    }
}

/// Reservation of a holder's save-preparation phase.
///
/// [`Self::finish`] discards the snapshot if revival won. Its strong reference prevents a second
/// preparation: `ChunkMap::process_unloads` requires a holder's strong count to be 1.
pub(crate) struct ChunkSavePreparationGuard {
    holder: Arc<ChunkHolder>,
    /// Whether the lifecycle was already handed back, so `Drop` does not repeat it.
    released: bool,
}

impl ChunkSavePreparationGuard {
    /// Ends the phase, returning `value` only if no revival reclaimed the holder meanwhile.
    #[must_use = "a snapshot prepared while losing a revival race must be discarded"]
    pub(crate) fn finish<T>(mut self, value: T) -> Option<T> {
        self.released = true;
        self.holder.end_save_preparation().then_some(value)
    }
}

impl Drop for ChunkSavePreparationGuard {
    fn drop(&mut self) {
        if self.released {
            return;
        }

        // The preparation bailed before a snapshot existed, so nothing escaped.
        let _ = self.holder.end_save_preparation();
    }
}

impl ChunkHolder {
    /// Gets the chunk position.
    pub const fn get_pos(&self) -> ChunkPos {
        self.pos
    }

    /// Gets the minimum Y coordinate of the world.
    pub const fn min_y(&self) -> i32 {
        self.min_y
    }

    /// Gets the total height of the world.
    pub const fn height(&self) -> i32 {
        self.height
    }

    /// Creates a new chunk holder.
    #[must_use]
    pub fn new(
        pos: ChunkPos,
        load_level: ChunkTicketLevel,
        simulation_level: Option<ChunkTicketLevel>,
        min_y: i32,
        height: i32,
    ) -> Self {
        Self::new_with_full_publications(
            pos,
            load_level,
            simulation_level,
            min_y,
            height,
            Weak::new(),
        )
    }

    pub(crate) fn new_with_full_publications(
        pos: ChunkPos,
        load_level: ChunkTicketLevel,
        simulation_level: Option<ChunkTicketLevel>,
        min_y: i32,
        height: i32,
        full_publications: Weak<FullPublicationQueue>,
    ) -> Self {
        let highest_allowed_status =
            generation_status(Some(load_level)).map_or(STATUS_NONE, |s| s.get_index() as u8);

        let section_count = (height / 16) as usize;
        let changed_blocks_per_section = (0..section_count)
            .map(|_| SyncMutex::new(FxHashSet::default()))
            .collect::<Box<[_]>>();

        Self {
            data: OnceLock::new(),
            published_status: AtomicU8::new(UNPUBLISHED_STATUS),
            status_changed: AsyncNotify::new(),
            generation_load_error: SyncMutex::new(None),
            pos,
            load_level: AtomicU8::new(load_level.raw()),
            simulation_level: AtomicU8::new(optional_ticket_level_raw(simulation_level)),
            started_work: AtomicUsize::new(usize::MAX),
            active_save_dependencies: AtomicUsize::new(0),
            save_lifecycle: AtomicU8::new(SAVE_LIFECYCLE_ACTIVE),
            highest_allowed_status: AtomicU8::new(highest_allowed_status),
            min_y,
            height,
            has_changed_sections: AtomicBool::new(false),
            queued_for_broadcast: AtomicBool::new(false),
            packet_content_revision: AtomicU64::new(0),
            ticking_readiness: AtomicU64::new(0),
            full_status_initialized: AtomicBool::new(false),
            full_publications,
            changed_blocks_per_section,
            changed_light_sections: SyncMutex::new(ChangedLightSectionSets::default()),
        }
    }

    /// Returns the current load ticket level.
    pub fn load_level(&self) -> Option<ChunkTicketLevel> {
        optional_ticket_level_from_raw(self.load_level.load(Ordering::Relaxed))
    }

    /// Stores the current load ticket level and returns the previous level.
    pub(crate) fn swap_load_level(&self, level: ChunkTicketLevel) -> Option<ChunkTicketLevel> {
        optional_ticket_level_from_raw(self.load_level.swap(level.raw(), Ordering::Relaxed))
    }

    /// Clears the current load ticket level.
    pub(crate) fn clear_load_level(&self) {
        self.load_level.store(NO_TICKET_LEVEL, Ordering::Relaxed);
    }

    /// Returns the current simulation ticket level.
    pub fn simulation_level(&self) -> Option<ChunkTicketLevel> {
        optional_ticket_level_from_raw(self.simulation_level.load(Ordering::Relaxed))
    }

    /// Stores the current simulation ticket level.
    pub(crate) fn set_simulation_level(&self, level: Option<ChunkTicketLevel>) {
        self.simulation_level
            .store(optional_ticket_level_raw(level), Ordering::Relaxed);
    }

    pub(crate) fn entity_visibility(&self) -> EntityVisibility {
        if self.try_chunk(ChunkStatus::Full).is_none() {
            return EntityVisibility::Hidden;
        }

        if !self.load_level().is_some_and(is_full) {
            return EntityVisibility::Hidden;
        }

        if is_entity_ticking(self.simulation_level())
            && self.ticking_readiness_snapshot().is_entity_ticking()
        {
            EntityVisibility::Ticking
        } else {
            EntityVisibility::Tracked
        }
    }

    /// Updates the highest allowed generation status based on the ticket level.
    pub fn update_highest_allowed_status(&self, ticket_level: Option<ChunkTicketLevel>) {
        let new_status =
            generation_status(ticket_level).map_or(STATUS_NONE, |s| s.get_index() as u8);
        let previous = self
            .highest_allowed_status
            .swap(new_status, Ordering::Release);
        if previous != new_status {
            self.status_changed.notify_waiters();
        }
    }

    /// Records a block change at the given position.
    /// Returns `true` if this is the first change (chunk should be added to broadcast list).
    pub fn block_changed(&self, pos: BlockPos) -> bool {
        if !self.ticking_readiness_snapshot().is_block_ticking()
            || pos.0.y < self.min_y
            || pos.0.y >= self.min_y + self.height
        {
            return false;
        }

        let section_index = ((pos.0.y - self.min_y) / 16) as usize;
        if section_index >= self.changed_blocks_per_section.len() {
            return false;
        }

        let packed = SectionPos::section_relative_pos(pos);
        self.changed_blocks_per_section[section_index]
            .lock()
            .insert(packed);
        self.mark_packet_content_changed();
        self.has_changed_sections.store(true, Ordering::Release);

        !self.queued_for_broadcast.swap(true, Ordering::AcqRel)
    }

    /// Records a light-section change for a full chunk and marks saved light data dirty.
    ///
    /// Returns `true` if this is the first pending broadcast change for the chunk holder.
    pub fn light_changed(&self, layer: LightLayer, section_pos: SectionPos) -> bool {
        let Some(ready_for_packet) = self.mark_valid_light_section_dirty(section_pos) else {
            return false;
        };
        if !ready_for_packet {
            return false;
        }
        self.mark_packet_content_changed();

        let inserted = {
            let mut guard = self.changed_light_sections.lock();
            match layer {
                LightLayer::Sky => guard.sky.insert(section_pos),
                LightLayer::Block => guard.block.insert(section_pos),
            }
        };

        if !inserted {
            return false;
        }

        !self.queued_for_broadcast.swap(true, Ordering::AcqRel)
    }

    /// Marks saved light data dirty without queuing client-visible changes.
    pub fn mark_light_section_dirty(&self, section_pos: SectionPos) -> bool {
        self.mark_valid_light_section_dirty(section_pos).is_some()
    }

    fn mark_valid_light_section_dirty(&self, section_pos: SectionPos) -> Option<bool> {
        if section_pos.x() != self.pos.0.x || section_pos.z() != self.pos.0.y {
            return None;
        }

        let Ok(range) = LightSectionRange::from_world_height(self.min_y, self.height) else {
            return None;
        };
        range.section_index(section_pos.y())?;

        let status = self.published_status()?;
        let chunk = self.data.get()?;
        chunk.mark_dirty();
        Some(status == ChunkStatus::Full && self.ticking_readiness_snapshot().is_block_ticking())
    }

    /// Returns whether there are pending changes to broadcast.
    #[cfg(test)]
    pub(crate) fn has_changes_to_broadcast(&self) -> bool {
        self.queued_for_broadcast.load(Ordering::Acquire)
    }

    /// Allows later changes to enqueue this holder for a future broadcast.
    pub fn clear_broadcast_queued(&self) {
        self.queued_for_broadcast.store(false, Ordering::Release);
    }

    /// Takes all pending block changes, grouped by section index.
    /// Returns a vec of (`section_index`, set of packed positions).
    pub fn take_changed_blocks(&self) -> Vec<(usize, FxHashSet<PackedSectionBlockPos>)> {
        if !self.has_changed_sections.swap(false, Ordering::AcqRel) {
            return Vec::new();
        }

        let mut result = Vec::new();
        for (section_index, section_changes) in self.changed_blocks_per_section.iter().enumerate() {
            let mut guard = section_changes.lock();
            if !guard.is_empty() {
                result.push((section_index, mem::take(&mut *guard)));
            }
        }
        result
    }

    /// Takes all pending light-section changes.
    pub fn take_changed_light_sections(&self) -> ChangedLightSections {
        let mut guard = self.changed_light_sections.lock();
        ChangedLightSections {
            sky: guard.sky.drain().collect(),
            block: guard.block.drain().collect(),
        }
    }

    /// Marks the holder's client-visible chunk packet content as changed.
    pub fn mark_packet_content_changed(&self) {
        self.packet_content_revision.fetch_add(1, Ordering::AcqRel);
    }

    /// Returns the current client-visible content revision.
    pub fn packet_content_revision(&self) -> u64 {
        self.packet_content_revision.load(Ordering::Acquire)
    }

    #[must_use]
    pub(crate) fn ticking_readiness_snapshot(&self) -> TickingReadinessSnapshot {
        TickingReadinessSnapshot(self.ticking_readiness.load(Ordering::Acquire))
    }

    #[must_use]
    pub(crate) fn is_full_status_initialized(&self) -> bool {
        self.full_status_initialized.load(Ordering::Acquire)
    }

    pub(crate) fn transition_ticking_readiness(
        &self,
        target: TickingReadiness,
    ) -> Option<TickingReadiness> {
        let mut current = self.ticking_readiness.load(Ordering::Acquire);
        loop {
            let snapshot = TickingReadinessSnapshot(current);
            let previous = snapshot.readiness();
            if previous == target {
                return None;
            }

            let generation = current >> 2;
            assert!(
                generation != u64::MAX >> 2,
                "chunk ticking readiness generation exhausted"
            );
            let next_generation = generation + 1;
            let next = (next_generation << 2) | target as u64;
            match self.ticking_readiness.compare_exchange(
                current,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Some(previous),
                Err(observed) => current = observed,
            }
        }
    }

    /// Checks if the given status is disallowed.
    pub fn is_status_disallowed(&self, status: ChunkStatus) -> bool {
        let allowed = self.highest_allowed_status.load(Ordering::Acquire);
        if allowed == STATUS_NONE {
            return true;
        }
        status.get_index() > allowed as usize
    }

    /// Gets access to the chunk if it has reached the given status.
    #[inline]
    pub fn try_chunk(&self, status: ChunkStatus) -> Option<&Chunk> {
        let published = self.published_status.load(Ordering::Acquire);
        (published >= encoded_published_status(status))
            .then(|| self.data.get())
            .flatten()
    }

    /// Gets the Full-only capability after Full status is published.
    #[must_use]
    pub fn try_full_chunk(&self) -> Option<FullChunkRef<'_>> {
        self.try_chunk(ChunkStatus::Full)
            .map(FullChunkRef::from_full_context)
    }

    /// Returns whether Full chunk data is published and post-load initialization completed.
    #[inline]
    #[must_use]
    pub(crate) fn is_full_ready(&self) -> bool {
        self.try_chunk(ChunkStatus::Full).is_some() && self.is_full_status_initialized()
    }

    /// Returns whether this holder actively contributes to Full neighborhood readiness.
    #[inline]
    #[must_use]
    pub(crate) fn is_full_contributor(&self) -> bool {
        self.load_level().is_some_and(is_full) && self.is_full_ready()
    }

    /// Waits for publication, a load failure, or loss of the requested status.
    pub(crate) async fn await_chunk_or_load_error(
        &self,
        status: ChunkStatus,
    ) -> io::Result<Option<&Chunk>> {
        self.status_changed
            .wait_until(|| {
                if let Some(chunk) = self.try_chunk(status) {
                    return Some(Ok(Some(chunk)));
                }
                if self.is_status_disallowed(status) {
                    return Some(Ok(None));
                }
                self.generation_load_error()
                    .map(|error| Err(io::Error::new(error.kind(), error)))
            })
            .await
    }

    /// Returns the published status of the chunk.
    pub fn published_status(&self) -> Option<ChunkStatus> {
        decoded_published_status(self.published_status.load(Ordering::Acquire))
    }

    /// Returns whether vanilla timed tickets may age for this chunk.
    #[must_use]
    pub fn is_ready_for_saving(&self) -> bool {
        self.active_save_dependencies.load(Ordering::Acquire) == 0
    }

    pub(crate) fn add_save_dependency(self: &Arc<Self>) -> ChunkSaveDependency {
        self.active_save_dependencies.fetch_add(1, Ordering::AcqRel);
        ChunkSaveDependency {
            holder: Arc::clone(self),
        }
    }

    /// Moves an active holder into the unloading lifecycle.
    pub(crate) fn begin_unloading(&self) {
        let result = self.save_lifecycle.compare_exchange(
            SAVE_LIFECYCLE_ACTIVE,
            SAVE_LIFECYCLE_UNLOADING,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
        assert!(
            result.is_ok(),
            "an active chunk holder entered unloading from an invalid lifecycle"
        );
    }

    /// Reserves the unloading holder while its immutable save input is assembled.
    pub(crate) fn try_begin_save_preparation(
        self: &Arc<Self>,
    ) -> Option<ChunkSavePreparationGuard> {
        self.save_lifecycle
            .compare_exchange(
                SAVE_LIFECYCLE_UNLOADING,
                SAVE_LIFECYCLE_PREPARING,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .ok()
            .map(|_| ChunkSavePreparationGuard {
                holder: Arc::clone(self),
                released: false,
            })
    }

    /// Leaves the preparing lifecycle, reporting whether the phase still owned the holder.
    fn end_save_preparation(&self) -> bool {
        self.save_lifecycle
            .compare_exchange(
                SAVE_LIFECYCLE_PREPARING,
                SAVE_LIFECYCLE_UNLOADING,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }

    /// Reactivates an unloading holder even while a save snapshot is in flight.
    /// A single `try_update` handles preparation finishing concurrently, which could make
    /// separate CAS attempts for `PREPARING` and `UNLOADING` both fail.
    pub(crate) fn revive_from_unloading(&self) {
        let previous =
            self.save_lifecycle
                .try_update(Ordering::AcqRel, Ordering::Acquire, |lifecycle| {
                    (lifecycle != SAVE_LIFECYCLE_ACTIVE).then_some(SAVE_LIFECYCLE_ACTIVE)
                });
        debug_assert!(
            previous.is_ok(),
            "an already active chunk holder was revived from unloading"
        );
    }

    /// Runs the step producing `status` on the calling generation thread.
    ///
    /// Returns the status reached, which is beyond `status` when `Empty` loads a saved chunk.
    pub(crate) fn run_step(
        self: &Arc<Self>,
        status: ChunkStatus,
        chunk_map: &Arc<ChunkMap>,
        cache: &Arc<ChunkHolderCache>,
    ) -> Result<ChunkStatus, ChunkStepError> {
        if status == ChunkStatus::Empty {
            self.run_empty_step(chunk_map)
        } else {
            self.run_generated_step(GENERATION_PYRAMID.get_step_to(status), chunk_map, cache)
        }
    }

    fn abort_if_empty_disallowed(&self, storage: &ChunkStorage) -> Result<(), ChunkStepError> {
        if !self.is_status_disallowed(ChunkStatus::Empty) {
            return Ok(());
        }
        if let Err(error) = storage.release_chunk_sync(self.pos) {
            tracing::error!(
                chunk = ?self.pos,
                "Failed to release canceled chunk storage task: {error}",
            );
        }
        Err(ChunkStepError::Disallowed)
    }

    /// Loads the chunk from storage, or starts a new one if none is saved.
    fn run_empty_step(
        self: &Arc<Self>,
        chunk_map: &Arc<ChunkMap>,
    ) -> Result<ChunkStatus, ChunkStepError> {
        let target_status = ChunkStatus::Empty;
        if self.is_status_disallowed(target_status) {
            return Err(ChunkStepError::Disallowed);
        }

        let Some(_status_claim) = self.claim_status_work(target_status) else {
            return self.published_status().ok_or(ChunkStepError::Disallowed);
        };

        let storage = &chunk_map.storage;
        let context = &chunk_map.world_gen_context;

        let chunk_exists = match storage.acquire_chunk_sync(self.pos) {
            Ok(exists) => exists,
            Err(error) => {
                tracing::error!(
                    chunk = ?self.pos,
                    "Failed to acquire chunk storage before load/generation: {error}",
                );
                return Err(ChunkStepError::Load(Arc::new(error)));
            }
        };

        self.abort_if_empty_disallowed(storage)?;

        if chunk_exists && let Some(loaded_status) = self.load_saved_chunk(context, storage)? {
            return Ok(loaded_status);
        }

        self.abort_if_empty_disallowed(storage)?;

        let step = GENERATION_PYRAMID.get_step_to(ChunkStatus::Empty);
        let empty_cache = ChunkHolderCache::empty();
        let world = context.world();
        (step.task)(context.as_ref(), step, &empty_cache, self);
        self.finish_generation_status(target_status);
        world.on_entity_chunk_loaded(self.pos);

        #[cfg(feature = "slow_chunk_gen")]
        maybe_sleep_for_slow_chunk_gen();

        Ok(target_status)
    }

    fn load_saved_chunk(
        self: &Arc<Self>,
        context: &Arc<WorldGenContext>,
        storage: &ChunkStorage,
    ) -> Result<Option<ChunkStatus>, ChunkStepError> {
        let poi_loaded = context.world().load_poi_column_sync(self.pos);
        if let Err(error) = poi_loaded {
            tracing::error!(
                chunk = ?self.pos,
                "Failed to load POI column before chunk load: {error}"
            );
        }

        let loaded = match storage.load_chunk_sync(
            self.pos,
            self.min_y(),
            self.height(),
            context.weak_world(),
        ) {
            Ok(Some(loaded)) => loaded,
            Ok(None) => {
                tracing::warn!(
                    chunk = ?self.pos,
                    "Chunk storage entry disappeared or was discarded as corrupt; regenerating it",
                );
                return Ok(None);
            }
            Err(error) => {
                tracing::error!(
                    chunk = ?self.pos,
                    "Failed to load existing chunk; aborting generation to avoid overwriting saved data: {error}",
                );
                if let Err(release_error) = storage.release_chunk_sync(self.pos) {
                    tracing::error!(
                        chunk = ?self.pos,
                        "Failed to release chunk storage after load failure: {release_error}",
                    );
                }
                return Err(ChunkStepError::Load(Arc::new(error)));
            }
        };

        let loaded_status = loaded.status;
        self.abort_if_empty_disallowed(storage)?;

        self.store_and_publish_chunk_status(loaded.chunk, loaded_status);
        let world = context.world();
        world.on_entity_chunk_loaded(self.pos);
        world.update_entity_chunk_visibility(self.pos, self.entity_visibility());
        if !loaded.pending_entities.is_empty() {
            world.register_loaded_chunk_entities(self.pos, loaded_status, loaded.pending_entities);
        }
        if loaded_status == ChunkStatus::Full {
            self.publish_full();
        }

        #[cfg(feature = "slow_chunk_gen")]
        maybe_sleep_for_slow_chunk_gen();

        Ok(Some(loaded_status))
    }

    fn run_generated_step(
        self: &Arc<Self>,
        step: &ChunkStep,
        chunk_map: &Arc<ChunkMap>,
        cache: &Arc<ChunkHolderCache>,
    ) -> Result<ChunkStatus, ChunkStepError> {
        let target_status = step.target_status;
        if self.is_status_disallowed(target_status) {
            return Err(ChunkStepError::Disallowed);
        }

        let Some(_status_claim) = self.claim_status_work(target_status) else {
            return self
                .published_status()
                .filter(|published| *published >= target_status)
                .ok_or(ChunkStepError::Disallowed);
        };

        let Some(parent_status) = target_status.parent() else {
            panic!("Target status must have parent if not Empty");
        };
        let has_parent = self
            .published_status()
            .is_some_and(|status| parent_status <= status);
        assert!(has_parent, "Parent chunk missing");

        (step.task)(chunk_map.world_gen_context.as_ref(), step, cache, self);
        self.finish_generation_status(target_status);

        #[cfg(feature = "slow_chunk_gen")]
        maybe_sleep_for_slow_chunk_gen();

        Ok(target_status)
    }

    fn claim_status_work(self: &Arc<Self>, status: ChunkStatus) -> Option<StatusWorkClaim> {
        let status_index = status.get_index();
        let parent_index = status.parent().map_or(usize::MAX, ChunkStatus::get_index);

        let previous_started = self.started_work.compare_exchange(
            parent_index,
            status_index,
            Ordering::SeqCst,
            Ordering::SeqCst,
        );

        match previous_started {
            Ok(_) => Some(StatusWorkClaim::new(Arc::clone(self), status)),
            Err(current) => {
                if current != usize::MAX && current >= status_index {
                    None
                } else {
                    panic!(
                        "Unexpected started work status: {current:?} (index {current}) while trying to start: {status:?} (index {status_index})"
                    );
                }
            }
        }
    }

    fn release_status_work_claim(&self, status: ChunkStatus) {
        let status_index = status.get_index();
        let rollback_index = self
            .published_status()
            .map_or(usize::MAX, ChunkStatus::get_index);

        if rollback_index != usize::MAX && rollback_index >= status_index {
            return;
        }

        let _ = self.started_work.compare_exchange(
            status_index,
            rollback_index,
            Ordering::SeqCst,
            Ordering::SeqCst,
        );
    }

    fn mark_status_work_published(&self, status: ChunkStatus) {
        let status_index = status.get_index();
        let mut current = self.started_work.load(Ordering::Acquire);

        loop {
            if current != usize::MAX && current >= status_index {
                return;
            }

            match self.started_work.compare_exchange(
                current,
                status_index,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => return,
                Err(next) => current = next,
            }
        }
    }

    /// Upgrades the chunk to a full chunk.
    ///
    /// If the chunk is already Full (e.g., loaded from disk), this is a no-op.
    ///
    /// # Panics
    /// Panics if no chunk has been installed or Full runtime initialization repeats.
    pub(crate) fn upgrade_to_full(&self) {
        if self.published_status() == Some(ChunkStatus::Full) {
            return;
        }
        let Some(chunk) = self.data.get() else {
            panic!("cannot promote an uninitialized chunk holder");
        };
        let FullChunkPromotion {
            chunk: full,
            pending_entities,
        } = chunk.promote_to_full();
        if let Some(world) = full.get_level() {
            world.register_loaded_chunk_entities(chunk.pos, ChunkStatus::Full, pending_entities);
        }
    }

    /// Runs Full-load post-processing and returns the number of packed positions attempted.
    pub(crate) fn post_process_generation(&self) -> Result<usize, PostProcessGenerationError> {
        let Some(full) = self.try_full_chunk() else {
            return Err(PostProcessGenerationError::ChunkNotFull);
        };
        let world = full
            .get_level()
            .ok_or(PostProcessGenerationError::WorldUnavailable)?;
        let post_process_position_count = full.post_process_generation(&world);
        full.promote_pending_block_entities();
        Ok(post_process_position_count)
    }

    /// Marks the chunk dirty if advancing status, registers Full ticks, and publishes `status`.
    fn finish_generation_status(self: &Arc<Self>, status: ChunkStatus) {
        if let Some(stored_chunk) = self.data.get()
            && self
                .published_status()
                .is_none_or(|published| published < status)
        {
            stored_chunk.mark_dirty();
        }

        if status == ChunkStatus::Full {
            self.register_full_chunk_ticks();
        }

        self.mark_status_work_published(status);
        self.publish_generated_status(status);

        if status == ChunkStatus::Full {
            self.publish_full();
        }
    }

    #[cfg(test)]
    pub(crate) fn finish_generation_status_for_test(self: &Arc<Self>, status: ChunkStatus) {
        self.finish_generation_status(status);
    }

    /// Installs initial chunk data and publishes `status`.
    ///
    /// # Panics
    ///
    /// Panics if `status` claims Full without initialized Full runtime state, or if
    /// initialized Full runtime state is paired with a lower status.
    pub fn insert_chunk(self: &Arc<Self>, chunk: Chunk, status: ChunkStatus) {
        self.store_and_publish_chunk_status(chunk, status);
        if status == ChunkStatus::Full {
            self.publish_full();
        }
    }

    fn store_and_publish_chunk_status(&self, chunk: Chunk, status: ChunkStatus) {
        assert_eq!(
            self.published_status.load(Ordering::Acquire),
            UNPUBLISHED_STATUS,
            "initial chunk installation cannot replace published data"
        );
        assert_eq!(
            status == ChunkStatus::Full,
            chunk.full_runtime().is_some(),
            "initial chunk status must match its Full runtime state"
        );
        assert!(
            self.data.set(chunk).is_ok(),
            "initial chunk installation cannot replace existing data"
        );
        if status == ChunkStatus::Full {
            self.register_full_chunk_ticks();
        }
        self.mark_status_work_published(status);
        self.published_status
            .store(encoded_published_status(status), Ordering::Release);
        self.status_changed.notify_waiters();
    }

    fn publish_generated_status(&self, status: ChunkStatus) {
        let encoded = encoded_published_status(status);
        let previous = self.published_status.fetch_max(encoded, Ordering::Release);
        if previous < encoded {
            self.status_changed.notify_waiters();
        }
    }

    /// Registers tick queues before Full status becomes observable to waiters.
    fn register_full_chunk_ticks(&self) {
        let Some(chunk) = self.data.get() else {
            panic!("Full status must have installed chunk data");
        };
        assert!(
            chunk.full_runtime().is_some(),
            "Full status must expose a Full chunk view"
        );
        let full = FullChunkRef::from_full_context(chunk);
        let Some(world) = full.get_level() else {
            // Focused holder tests construct chunks without a live world. Real
            // loaded/generated chunks always carry the WorldGenContext world.
            return;
        };
        if let Err(error) = world.register_full_chunk_ticks(full) {
            panic!("Full chunk scheduled-tick registration invariant failed: {error:?}");
        }
    }

    fn publish_full(self: &Arc<Self>) {
        let Some(full) = self.try_full_chunk() else {
            return;
        };
        if let Some(world) = full.get_level() {
            world.update_entity_chunk_visibility(self.pos, self.entity_visibility());
        }
        self.full_status_initialized.store(true, Ordering::Release);
        if let Some(publications) = self.full_publications.upgrade() {
            publications.publish(self);
        }
    }

    /// Installs initial chunk data without publishing a status yet.
    ///
    /// Called by the `Empty` stage task right before `finish_generation_status` publishes it.
    pub(crate) fn insert_chunk_no_notify(&self, chunk: Chunk) {
        assert!(
            self.data.set(chunk).is_ok(),
            "initial chunk installation cannot replace existing data"
        );
    }

    /// Records a load error on this holder or one of its dependencies and wakes waiters.
    pub(crate) fn record_generation_load_error(&self, error: Arc<io::Error>) {
        *self.generation_load_error.lock() = Some(error);
        self.status_changed.notify_waiters();
    }

    pub(crate) fn clear_generation_load_error(&self) {
        *self.generation_load_error.lock() = None;
    }

    pub(crate) fn generation_load_error(&self) -> Option<Arc<io::Error>> {
        self.generation_load_error.lock().as_ref().map(Arc::clone)
    }
}

#[cfg(test)]
mod tests {
    use std::{task::Poll, time::Duration as TestDuration};

    use tokio::time::sleep as test_sleep;

    use steel_registry::{init_vanilla_registry, vanilla_blocks, vanilla_fluids};

    use super::*;
    use crate::behavior::init_behaviors;
    use crate::chunk::Chunk;
    use crate::chunk::section::{ChunkSection, Sections};
    use crate::test_support::fresh_test_world;
    use crate::world::tick_scheduler::TickPriority;

    fn init_chunk_test_registry() {
        init_vanilla_registry();
        init_behaviors();
    }

    fn test_holder() -> Arc<ChunkHolder> {
        Arc::new(ChunkHolder::new(
            ChunkPos::new(0, 0),
            ChunkTicketLevel::FULL_CHUNK,
            Some(ChunkTicketLevel::FULL_CHUNK),
            0,
            16,
        ))
    }

    fn test_proto_chunk() -> Chunk {
        Chunk::new(
            Sections::from_owned(vec![ChunkSection::new_empty()].into_boxed_slice()),
            ChunkPos::new(0, 0),
            0,
            16,
            Weak::new(),
        )
    }

    #[test]
    fn insert_chunk_publishes_the_authoritative_status() {
        init_chunk_test_registry();
        let holder = test_holder();
        let proto = Chunk::new(
            Sections::from_owned(vec![ChunkSection::new_empty()].into_boxed_slice()),
            ChunkPos::new(0, 0),
            0,
            16,
            Weak::new(),
        );

        holder.insert_chunk(proto, ChunkStatus::Light);

        let Some(chunk) = holder.try_chunk(ChunkStatus::Light) else {
            panic!("inserted chunk should be available at published status");
        };
        assert_eq!(holder.published_status(), Some(ChunkStatus::Light));
        assert!(chunk.full_runtime().is_none());
    }

    #[test]
    #[should_panic(expected = "initial chunk status must match its Full runtime state")]
    fn insert_chunk_rejects_full_status_for_proto_data() {
        init_chunk_test_registry();
        test_holder().insert_chunk(test_proto_chunk(), ChunkStatus::Full);
    }

    #[test]
    fn full_readiness_publication_waits_for_post_load_initialization() {
        init_chunk_test_registry();
        let publications = Arc::new(FullPublicationQueue::default());
        let holder = Arc::new(ChunkHolder::new_with_full_publications(
            ChunkPos::new(0, 0),
            ChunkTicketLevel::FULL_CHUNK,
            None,
            0,
            16,
            Arc::downgrade(&publications),
        ));
        let full = test_proto_chunk();
        let _ = full.promote_to_full();

        holder.store_and_publish_chunk_status(full, ChunkStatus::Full);

        assert_eq!(holder.published_status(), Some(ChunkStatus::Full));
        assert!(!holder.is_full_status_initialized());
        assert!(publications.drain().is_empty());

        holder.publish_full();

        assert!(holder.is_full_status_initialized());
        assert_eq!(publications.drain().len(), 1);
    }

    #[test]
    fn generated_full_status_is_accessible_when_readiness_is_published() {
        init_chunk_test_registry();
        let holder = test_holder();
        holder.insert_chunk(test_proto_chunk(), ChunkStatus::Light);
        holder.upgrade_to_full();

        assert_eq!(holder.entity_visibility(), EntityVisibility::Hidden);
        assert!(!holder.is_full_status_initialized());

        holder.finish_generation_status(ChunkStatus::Full);

        assert_eq!(holder.entity_visibility(), EntityVisibility::Tracked);
        assert!(holder.is_full_status_initialized());
    }

    #[test]
    fn late_lower_generation_completion_does_not_regress_published_status() {
        init_chunk_test_registry();
        let holder = test_holder();
        holder.insert_chunk(test_proto_chunk(), ChunkStatus::Light);

        holder.finish_generation_status(ChunkStatus::Spawn);
        holder.finish_generation_status(ChunkStatus::Features);

        assert_eq!(holder.published_status(), Some(ChunkStatus::Spawn));
        assert!(holder.try_chunk(ChunkStatus::Spawn).is_some());
    }

    #[tokio::test]
    async fn status_waiter_observes_publication_after_subscribing() {
        init_chunk_test_registry();
        let holder = test_holder();
        let waiter = holder.await_chunk_or_load_error(ChunkStatus::Empty);

        holder.insert_chunk(test_proto_chunk(), ChunkStatus::Empty);

        assert!(waiter.await.expect("waiter should succeed").is_some());
    }

    #[tokio::test]
    async fn pending_status_waiters_wake_after_publication() {
        init_chunk_test_registry();
        let holder = test_holder();
        let first_waiter = holder.await_chunk_or_load_error(ChunkStatus::Empty);
        let second_waiter = holder.await_chunk_or_load_error(ChunkStatus::Empty);
        tokio::pin!(first_waiter, second_waiter);
        assert!(matches!(futures::poll!(&mut first_waiter), Poll::Pending));
        assert!(matches!(futures::poll!(&mut second_waiter), Poll::Pending));

        let publishing_holder = Arc::clone(&holder);
        let publish_task = tokio::spawn(async move {
            publishing_holder.insert_chunk(test_proto_chunk(), ChunkStatus::Empty);
        });

        let (first_status, second_status) = tokio::select! {
            biased;
            () = test_sleep(TestDuration::from_secs(1)) => {
                panic!("pending status waiters were not woken by publication");
            }
            statuses = async { tokio::join!(&mut first_waiter, &mut second_waiter) } => statuses,
        };
        assert!(first_status.expect("first waiter should succeed").is_some());
        assert!(
            second_status
                .expect("second waiter should succeed")
                .is_some()
        );
        assert!(publish_task.await.is_ok());
    }

    #[test]
    fn full_registration_transfers_prepublication_block_and_fluid_ticks() {
        init_chunk_test_registry();
        let world_fixture = fresh_test_world("prepublication_tick_transfer");
        let world = &world_fixture.world;
        let chunk_pos = ChunkPos::new(0, 0);
        let min_y = world.get_min_y();
        let height = world.get_height();
        let sections = (0..height / 16)
            .map(|_| ChunkSection::new_empty())
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let proto = Chunk::new(
            Sections::from_owned(sections),
            chunk_pos,
            min_y,
            height,
            Arc::downgrade(world),
        );
        let block_pos = BlockPos::new(1, min_y + 1, 1);
        let fluid_pos = BlockPos::new(2, min_y + 1, 2);
        proto.schedule_block_tick(block_pos, &vanilla_blocks::STONE, TickPriority::High);
        proto.schedule_fluid_tick(fluid_pos, &vanilla_fluids::WATER, TickPriority::Low);

        let holder = Arc::new(ChunkHolder::new(
            chunk_pos,
            ChunkTicketLevel::FULL_CHUNK,
            Some(ChunkTicketLevel::FULL_CHUNK),
            min_y,
            height,
        ));
        let _ = world
            .chunk_map
            .chunks
            .insert_sync(chunk_pos, Arc::clone(&holder));
        holder.insert_chunk(proto, ChunkStatus::Light);
        holder.upgrade_to_full();

        assert!(!world.has_registered_full_chunk_ticks(chunk_pos));
        holder.finish_generation_status(ChunkStatus::Full);

        assert!(world.has_registered_full_chunk_ticks(chunk_pos));
        assert!(world.has_scheduled_block_tick(block_pos, &vanilla_blocks::STONE));
        assert!(world.has_scheduled_fluid_tick(fluid_pos, &vanilla_fluids::WATER));
    }

    #[test]
    fn client_deltas_require_confirmed_block_readiness() {
        init_chunk_test_registry();
        let holder = test_holder();
        let full = test_proto_chunk();
        let _ = full.promote_to_full();
        holder.insert_chunk(full, ChunkStatus::Full);
        let pos = BlockPos::new(1, 1, 1);
        let section_pos = SectionPos::new(0, 0, 0);
        let revision = holder.packet_content_revision();
        let chunk = holder
            .try_chunk(ChunkStatus::Full)
            .expect("the test holder should contain a Full chunk");
        chunk.clear_dirty();

        assert!(!holder.block_changed(pos));
        assert!(!holder.light_changed(LightLayer::Block, section_pos));
        assert_eq!(holder.packet_content_revision(), revision);
        assert!(
            holder
                .try_chunk(ChunkStatus::Full)
                .is_some_and(Chunk::is_dirty),
            "pre-readiness light changes must still be persisted"
        );

        holder.transition_ticking_readiness(TickingReadiness::BlockTicking);

        assert!(holder.light_changed(LightLayer::Block, section_pos));
        assert_eq!(holder.packet_content_revision(), revision + 1);
        holder.clear_broadcast_queued();
        assert!(holder.block_changed(pos));
        assert_eq!(holder.packet_content_revision(), revision + 2);
    }

    #[test]
    fn unpublished_status_claim_rolls_back_to_unloaded() {
        let holder = test_holder();
        let claim = holder
            .claim_status_work(ChunkStatus::Empty)
            .expect("empty status should be claimable");

        assert!(holder.claim_status_work(ChunkStatus::Empty).is_none());

        drop(claim);

        let retry = holder
            .claim_status_work(ChunkStatus::Empty)
            .expect("abandoned empty status should be claimable again");
        drop(retry);
    }

    #[test]
    fn unpublished_child_claim_rolls_back_to_published_parent() {
        init_chunk_test_registry();
        let holder = test_holder();
        holder.insert_chunk(test_proto_chunk(), ChunkStatus::Empty);

        let claim = holder
            .claim_status_work(ChunkStatus::StructureStarts)
            .expect("child status should be claimable after parent is published");

        drop(claim);

        let retry = holder
            .claim_status_work(ChunkStatus::StructureStarts)
            .expect("abandoned child status should be claimable again");
        drop(retry);
    }

    #[test]
    fn empty_claim_can_publish_a_higher_loaded_status() {
        init_chunk_test_registry();
        let holder = test_holder();
        let empty_claim = holder
            .claim_status_work(ChunkStatus::Empty)
            .expect("empty status should be claimable");

        holder.insert_chunk(test_proto_chunk(), ChunkStatus::StructureStarts);
        drop(empty_claim);

        let next_claim = holder
            .claim_status_work(ChunkStatus::StructureReferences)
            .expect("next status should be claimable from loaded status");
        drop(next_claim);
    }

    #[test]
    fn save_dependency_controls_ready_for_saving() {
        let holder = test_holder();
        assert!(holder.is_ready_for_saving());

        let first = holder.add_save_dependency();
        let second = holder.add_save_dependency();
        assert!(!holder.is_ready_for_saving());

        drop(first);
        assert!(!holder.is_ready_for_saving());

        drop(second);
        assert!(holder.is_ready_for_saving());
    }

    #[test]
    fn revival_wins_over_an_in_flight_save_preparation() {
        let holder = test_holder();
        holder.begin_unloading();
        let preparation = holder
            .try_begin_save_preparation()
            .expect("an unloading holder should begin save preparation");

        holder.revive_from_unloading();

        assert!(
            preparation.finish(()).is_none(),
            "a preparation that lost the revival race must discard its snapshot"
        );
        assert!(holder.try_begin_save_preparation().is_none());
    }

    #[test]
    fn an_uncontested_save_preparation_keeps_its_snapshot() {
        let holder = test_holder();
        holder.begin_unloading();
        let preparation = holder
            .try_begin_save_preparation()
            .expect("an unloading holder should begin save preparation");

        assert_eq!(preparation.finish(7), Some(7));
        assert!(
            holder.try_begin_save_preparation().is_some(),
            "finishing an uncontested phase must return the holder to the unloading lifecycle"
        );
    }

    #[test]
    fn a_revived_holder_refuses_a_new_save_preparation() {
        let holder = test_holder();
        holder.begin_unloading();

        holder.revive_from_unloading();

        assert!(holder.try_begin_save_preparation().is_none());
    }
}
