use super::{
    AddEntityError, Arc, BLOCK_DROPS, BlockPos, ChunkPos, ChunkStatus, ChunkStorage, ControlFlow,
    DVec3, Direction, Entity, EntityChunkCallback, EntityChunkSaveAction, EntityLifecycleChanges,
    EntityOwnership, EntityTracker, EntityVisibility, ExperienceOrbEntity, FxHashSet,
    GameEventContext, GameEventDispatcher, GameEventListenerCount, GameEventListenerStorage,
    GameEventRef, ItemEntity, ItemStack, Living, NullEntityCallback, PartEntity, PersistentEntity,
    Player, RemovalReason, SectionPos, SharedEntity, SharedGameEventListener, SyncMutex, World,
    WorldAabb, WorldChangeRequest, block_entity_ticker, io, mem, vanilla_entities,
};
use crate::chunk_saver::region_file::run_blocking_io;
use crate::entity::prelude::*;
use crate::entity::{EntityCollisionCandidates, selector::EntitySelector};
use crate::save::SaveDurability;

/// Most entity columns serialized and queued for unload in one tick, keeping large
/// teleports from stalling the tick thread.
const MAX_ENTITY_UNLOADS_PER_TICK: usize = 256;
const MAX_ENTITY_UNLOADS_PER_PREGEN_STEP: usize = 2048;

/// Outcome of one tick-thread entity snapshot pass.
pub(crate) struct EntitySavePass {
    pub(crate) saved: usize,
    pub(crate) still_pending: FxHashSet<ChunkPos>,
    pub(crate) needs_load: Vec<ChunkPos>,
}

/// Outcome of loading pending entity columns off the tick thread during a save.
#[derive(Default)]
pub(crate) struct EntityColumnLoadOutcome {
    /// Columns whose disk read failed and must be skipped rather than overwritten.
    pub(crate) failed_chunks: FxHashSet<ChunkPos>,
    pub(crate) first_error: Option<io::Error>,
}

struct EntityColumnReadBatch {
    positions: Vec<ChunkPos>,
    outcome: SyncMutex<EntityColumnLoadOutcome>,
}

/// Entity columns waiting for the world's single column reader.
///
/// Reading a column takes microseconds, so a blocking task per chunk would spend far more time
/// starting threads than reading.
#[derive(Default)]
pub(super) struct EntityLoadQueue {
    positions: Vec<ChunkPos>,
    reader_running: bool,
}

/// Resets `EntityLoadQueue::reader_running` and fails any unstarted queued chunks if the reader
/// task exits abnormally (cancellation or panic).
struct EntityLoadReaderGuard {
    world: Arc<World>,
    finished_cleanly: bool,
}

impl Drop for EntityLoadReaderGuard {
    fn drop(&mut self) {
        if self.finished_cleanly {
            return;
        }
        let remaining = {
            let mut queue = self.world.entity_load_queue.lock();
            queue.reader_running = false;
            mem::take(&mut queue.positions)
        };
        if remaining.is_empty() {
            return;
        }
        let error = io::Error::other("entity column reader stopped unexpectedly");
        for pos in remaining {
            if self.world.entity_manager.is_chunk_pending(pos) {
                self.world.fail_entity_chunk_load(pos, &error, false);
            }
        }
    }
}

pub(super) struct NavigatingMobTracker {
    ids: SyncMutex<FxHashSet<i32>>,
}

impl NavigatingMobTracker {
    pub(super) fn new() -> Self {
        Self {
            ids: SyncMutex::new(FxHashSet::default()),
        }
    }

    pub(super) fn track(&self, entity: &SharedEntity) {
        if entity.is_type::<PathfinderLayer>() {
            self.ids.lock().insert(entity.id());
        }
    }

    pub(super) fn untrack(&self, entity_id: i32) {
        self.ids.lock().remove(&entity_id);
    }

    pub(super) fn ids(&self) -> Vec<i32> {
        self.ids.lock().iter().copied().collect()
    }
}

pub(super) fn nearest_player_distance_in_range(
    distance_sqr: f64,
    max_distance: f64,
    max_distance_sqr: f64,
) -> bool {
    max_distance < 0.0 || distance_sqr < max_distance_sqr
}

impl World {
    /// Returns the world-global block-entity ticker owner.
    #[must_use]
    pub(crate) const fn block_entity_tickers(
        &self,
    ) -> &block_entity_ticker::WorldBlockEntityTickers {
        &self.block_entity_tickers
    }

    /// Shares the counter used to skip game-event dispatch when no chunk has listeners.
    #[must_use]
    pub(crate) fn game_event_listener_count(&self) -> Arc<GameEventListenerCount> {
        Arc::clone(&self.game_event_listener_count)
    }

    /// Returns the entity tracker for managing player-entity visibility.
    #[must_use]
    pub const fn entity_tracker(&self) -> &EntityTracker {
        &self.entity_tracker
    }

    pub(super) fn attach_managed_entity_callback(self: &Arc<Self>, entity: &SharedEntity) {
        let callback = Arc::new(EntityChunkCallback::new(entity.id(), Arc::downgrade(self)));
        entity.set_level_callback(callback);
        self.entity_manager.commit_bounding_box_change(entity.id());
    }

    /// Starts tracking `entity`, as in vanilla `ServerLevel.EntityCallbacks.onTrackingStart`.
    pub(crate) fn add_entity_to_tracker(self: &Arc<Self>, entity: &SharedEntity) {
        self.register_entity_parts(entity);
        self.entity_tracker.add(
            entity,
            |chunk| self.get_packet_tracking_players(chunk),
            |id| self.players.get_by_entity_id(id),
        );
        self.navigating_mobs.track(entity);
    }

    /// Stops tracking an entity, as in vanilla `ServerLevel.EntityCallbacks.onTrackingEnd`.
    pub(crate) fn remove_entity_from_tracker(&self, entity: &dyn Entity) {
        let entity_id = entity.id();
        let parts = entity.parts();
        if !parts.is_empty() {
            let mut entity_parts = self.entity_parts.lock();
            for part in parts {
                entity_parts.remove(&part.id());
            }
        }
        self.entity_tracker.remove(entity_id, |player_id| {
            self.players.get_by_entity_id(player_id)
        });
        self.navigating_mobs.untrack(entity_id);
    }

    pub(crate) fn apply_entity_lifecycle_changes(
        self: &Arc<Self>,
        changes: EntityLifecycleChanges,
    ) {
        for entity in changes.tracking_stopped {
            self.remove_entity_from_tracker(entity.as_ref());
        }
        for entity in changes.tracking_started {
            self.add_entity_to_tracker(&entity);
        }
    }

    /// Publishes `entity`'s parts and binds them to it.
    fn register_entity_parts(&self, entity: &SharedEntity) {
        let parts = entity.parts();
        if parts.is_empty() {
            return;
        }

        let mut entity_parts = self.entity_parts.lock();
        for part in parts {
            part.part_base().bind_parent(entity);
            entity_parts.insert(part.id(), Arc::clone(part));
        }
    }

    pub(crate) fn register_loaded_entity(
        self: &Arc<Self>,
        entity: SharedEntity,
    ) -> Result<(), AddEntityError> {
        let lifecycle = self
            .entity_manager
            .add_live_entity(Arc::clone(&entity), EntityOwnership::ManagerOwned)?;
        self.attach_managed_entity_callback(&entity);
        self.apply_entity_lifecycle_changes(lifecycle);
        Ok(())
    }

    pub(crate) fn register_loaded_entity_tree(
        self: &Arc<Self>,
        entities: &[SharedEntity],
    ) -> Result<(), AddEntityError> {
        let lifecycle = self
            .entity_manager
            .add_live_entity_tree(entities, EntityOwnership::ManagerOwned)?;
        for entity in entities {
            self.attach_managed_entity_callback(entity);
        }
        self.apply_entity_lifecycle_changes(lifecycle);
        Ok(())
    }

    pub(crate) fn register_loaded_chunk_entities(
        self: &Arc<Self>,
        source_chunk: ChunkPos,
        persisted_status: ChunkStatus,
        entities: Vec<SharedEntity>,
    ) {
        for tree in Self::loaded_entity_trees(entities) {
            let Some(root) = tree.first() else {
                continue;
            };
            let root_id = root.id();
            let root_uuid = root.uuid();
            let root_type = root.entity_type();
            let root_pos = root.position();
            let root_chunk = ChunkPos::from_entity_pos(root_pos);

            if let Err(error) = self.register_loaded_entity_tree(&tree) {
                tracing::warn!(
                    source_chunk = ?source_chunk,
                    ?persisted_status,
                    root_id,
                    uuid = ?root_uuid,
                    entity_type = ?root_type.key,
                    position = ?root_pos,
                    entity_chunk = ?root_chunk,
                    entity_count = tree.len(),
                    "Discarding loaded chunk entity tree that could not be registered: {error}; source_chunk={source_chunk:?}, persisted_status={persisted_status:?}, root_id={root_id}, uuid={root_uuid}, entity_type={:?}, position={root_pos:?}, entity_chunk={root_chunk:?}, entity_count={}",
                    root_type.key,
                    tree.len(),
                );
                Self::discard_loaded_entity_tree(&tree);
            }
        }
    }

    pub(super) fn loaded_entity_trees(entities: Vec<SharedEntity>) -> Vec<Vec<SharedEntity>> {
        let mut seen = FxHashSet::default();
        let mut trees = Vec::new();

        for entity in &entities {
            if entity.is_passenger() {
                continue;
            }
            let mut tree = Vec::new();
            Self::collect_loaded_entity_tree(entity, &mut seen, &mut tree);
            if !tree.is_empty() {
                trees.push(tree);
            }
        }

        for entity in &entities {
            if seen.contains(&entity.id()) {
                continue;
            }
            let mut tree = Vec::new();
            Self::collect_loaded_entity_tree(entity, &mut seen, &mut tree);
            if !tree.is_empty() {
                trees.push(tree);
            }
        }

        trees
    }

    pub(super) fn collect_loaded_entity_tree(
        entity: &SharedEntity,
        seen: &mut FxHashSet<i32>,
        tree: &mut Vec<SharedEntity>,
    ) {
        if !seen.insert(entity.id()) {
            return;
        }
        tree.push(Arc::clone(entity));
        for passenger in entity.passengers() {
            Self::collect_loaded_entity_tree(&passenger, seen, tree);
        }
    }

    pub(super) fn discard_loaded_entity_tree(entities: &[SharedEntity]) {
        for entity in entities {
            entity.set_removed(RemovalReason::Discarded);
        }
    }

    pub(crate) fn has_full_chunk(&self, chunk_pos: ChunkPos) -> bool {
        self.chunk_map
            .with_full_chunk(chunk_pos, |_| true)
            .unwrap_or(false)
    }

    /// Adds a runtime entity to the world.
    pub fn try_add_entity(self: &Arc<Self>, entity: SharedEntity) -> Result<(), AddEntityError> {
        self.register_loaded_entity(entity)
    }

    /// Adds a fresh vehicle/passenger tree atomically after identity validation.
    pub(crate) fn try_add_fresh_entity_with_passengers(
        self: &Arc<Self>,
        root: SharedEntity,
    ) -> Result<(), AddEntityError> {
        let mut entities = Vec::new();
        let mut seen_ids = FxHashSet::default();
        Self::collect_fresh_entity_tree(&root, &mut seen_ids, &mut entities)?;
        self.register_loaded_entity_tree(&entities)
    }

    fn collect_fresh_entity_tree(
        entity: &SharedEntity,
        seen_ids: &mut FxHashSet<i32>,
        entities: &mut Vec<SharedEntity>,
    ) -> Result<(), AddEntityError> {
        if !seen_ids.insert(entity.id()) {
            return Err(AddEntityError::DuplicateId {
                entity_id: entity.id(),
            });
        }
        entities.push(Arc::clone(entity));
        for passenger in entity.passengers() {
            Self::collect_fresh_entity_tree(&passenger, seen_ids, entities)?;
        }
        Ok(())
    }

    pub(crate) fn update_entity_chunk_visibility(
        self: &Arc<Self>,
        pos: ChunkPos,
        visibility: EntityVisibility,
    ) {
        let update = self.entity_manager.update_chunk_visibility(pos, visibility);
        self.apply_entity_lifecycle_changes(update.lifecycle);
        if update.request_load {
            self.request_entity_chunk_load(pos);
        }
    }

    fn fail_entity_chunk_load(&self, pos: ChunkPos, error: &io::Error, during_save: bool) {
        if during_save {
            tracing::error!(
                chunk = ?pos,
                "Failed to load entity column during save; skipping column to avoid overwriting disk data: {error}"
            );
        } else {
            tracing::error!(
                chunk = ?pos,
                "Failed to load entity column; leaving column unloaded to avoid overwriting disk data: {error}"
            );
        }
        self.entity_manager.clear_pending_chunk_load(pos);
        self.entity_load_notify.notify_waiters();
    }

    fn request_entity_chunk_load(self: &Arc<Self>, pos: ChunkPos) {
        match self.entity_store.try_load_cached_or_ram(pos) {
            Ok(Some(entities)) => {
                self.finish_entity_chunk_load(pos, entities);
                return;
            }
            Ok(None) => {}
            Err(error) => {
                self.fail_entity_chunk_load(pos, &error, false);
                return;
            }
        }

        {
            let mut queue = self.entity_load_queue.lock();
            queue.positions.push(pos);
            if mem::replace(&mut queue.reader_running, true) {
                return;
            }
        }
        let world = Arc::clone(self);
        self.chunk_map.task_tracker.spawn_on(
            async move {
                let mut guard = EntityLoadReaderGuard {
                    world: Arc::clone(&world),
                    finished_cleanly: false,
                };

                while let Some(positions) = world.next_entity_load_batch() {
                    world.read_entity_columns(positions, false).await;
                }

                guard.finished_cleanly = true;
            },
            self.chunk_map.chunk_runtime.handle(),
        );
    }

    /// Takes all queued entity columns, or marks the reader as stopped if there are none.
    fn next_entity_load_batch(&self) -> Option<Vec<ChunkPos>> {
        let mut queue = self.entity_load_queue.lock();
        if queue.positions.is_empty() {
            queue.reader_running = false;
            return None;
        }

        Some(mem::take(&mut queue.positions))
    }

    async fn read_entity_columns(
        self: &Arc<Self>,
        positions: Vec<ChunkPos>,
        during_save: bool,
    ) -> EntityColumnLoadOutcome {
        if positions.is_empty() {
            return EntityColumnLoadOutcome::default();
        }

        let batch = Arc::new(EntityColumnReadBatch {
            positions,
            outcome: SyncMutex::default(),
        });

        let world = Arc::clone(self);
        let reader_batch = Arc::clone(&batch);

        let read = move || {
            for &pos in &reader_batch.positions {
                match world.entity_store.load_column_sync(pos) {
                    Ok(entities) => {
                        world.pending_entity_loads.lock().push((pos, entities));
                        world.entity_load_notify.notify_waiters();
                    }
                    Err(error) => {
                        world.fail_entity_chunk_load(pos, &error, during_save);
                        let mut outcome = reader_batch.outcome.lock();
                        outcome.failed_chunks.insert(pos);
                        outcome.first_error.get_or_insert(error);
                    }
                }
            }

            Ok(())
        };

        let result = if self.entity_store.is_ram_only() {
            read()
        } else {
            run_blocking_io(read).await
        };

        let mut outcome = mem::take(&mut *batch.outcome.lock());

        // The reader panicked. Columns it did not finish must not stay pending forever.
        if let Err(error) = result {
            let finished: FxHashSet<ChunkPos> = self
                .pending_entity_loads
                .lock()
                .iter()
                .map(|&(pos, _)| pos)
                .collect();

            for &pos in &batch.positions {
                if !finished.contains(&pos)
                    && !outcome.failed_chunks.contains(&pos)
                    && self.entity_manager.is_chunk_pending(pos)
                {
                    self.fail_entity_chunk_load(pos, &error, during_save);
                    outcome.failed_chunks.insert(pos);
                }
            }

            outcome.first_error.get_or_insert(error);
        }

        outcome
    }

    fn finish_entity_chunk_load(
        self: &Arc<Self>,
        pos: ChunkPos,
        persistent_entities: Vec<PersistentEntity>,
    ) {
        if !persistent_entities.is_empty() {
            let level = Arc::downgrade(self);
            let mut restored = Vec::new();
            for persistent in &persistent_entities {
                restored.extend(ChunkStorage::persistent_to_entity_tree_at_level(
                    persistent, pos, &level,
                ));
            }
            if !restored.is_empty() {
                self.register_loaded_chunk_entities(pos, ChunkStatus::Full, restored);
            }
        }
        self.entity_manager.mark_chunk_loaded(pos);
        self.entity_load_notify.notify_waiters();
    }

    /// Drains completed async entity column loads onto the world.
    pub(crate) fn process_pending_entity_loads(self: &Arc<Self>) {
        let loaded = mem::take(&mut *self.pending_entity_loads.lock());
        for (pos, entities) in loaded {
            self.finish_entity_chunk_load(pos, entities);
        }
    }

    /// Saves and unloads queued hidden entity columns using the live-tick budget.
    pub(crate) fn process_entity_unloads(self: &Arc<Self>) {
        let _ = self.process_entity_unloads_with_limit(MAX_ENTITY_UNLOADS_PER_TICK);
    }

    /// Saves and unloads queued hidden entity columns using the larger pregen budget.
    pub(crate) fn process_entity_unloads_for_pregen(self: &Arc<Self>) -> bool {
        self.process_entity_unloads_with_limit(MAX_ENTITY_UNLOADS_PER_PREGEN_STEP)
    }

    /// Saves and unloads at most `max_unloads` queued hidden entity columns.
    ///
    /// Returns whether the unload budget was reached while more candidates remained.
    fn process_entity_unloads_with_limit(self: &Arc<Self>, max_unloads: usize) -> bool {
        let mut to_write = Vec::new();
        let mut unloaded_count = 0usize;
        let mut more_remaining = false;

        for pos in self.entity_manager.chunks_to_unload() {
            if unloaded_count == max_unloads {
                more_remaining = true;
                break;
            }
            match self.entity_manager.prepare_chunk_unload(pos) {
                EntityChunkSaveAction::Store {
                    saveable_roots,
                    unloaded_entities,
                    tracking_stopped,
                } => {
                    if self.persist_and_detach_entity_column(
                        pos,
                        &saveable_roots,
                        unloaded_entities,
                        tracking_stopped,
                    ) {
                        to_write.push(pos);
                    }
                    unloaded_count += 1;
                    self.entity_load_notify.notify_waiters();
                }
                EntityChunkSaveAction::UnloadOnly {
                    unloaded_entities,
                    tracking_stopped,
                } => {
                    self.detach_unloaded_entities(unloaded_entities, tracking_stopped);
                    unloaded_count += 1;
                }
                EntityChunkSaveAction::RequestLoad => {
                    self.request_entity_chunk_load(pos);
                }
                EntityChunkSaveAction::PendingLoad | EntityChunkSaveAction::NoOp => {}
            }
        }

        self.spawn_entity_unload_writes(to_write);
        more_remaining
    }

    /// Writes queued columns, along with those whose last write failed.
    fn spawn_entity_unload_writes(&self, mut to_write: Vec<ChunkPos>) {
        to_write.extend(self.entity_store.take_due_retries());
        if to_write.is_empty() {
            return;
        }
        // The store logs a failed write and keeps the column queued.
        if self.entity_store.is_ram_only() {
            for pos in to_write {
                let _ = self.entity_store.write_queued_sync(pos);
            }
            return;
        }

        let entity_store = Arc::clone(&self.entity_store);
        let token = self.chunk_map.task_tracker.token();
        self.chunk_map.chunk_runtime.spawn_blocking(move || {
            let _token = token;
            for pos in to_write {
                let _ = entity_store.write_queued_sync(pos);
            }
        });
    }

    /// Queues a column for writing and detaches its unloaded entities. Returns whether anything
    /// was queued.
    fn persist_and_detach_entity_column(
        self: &Arc<Self>,
        pos: ChunkPos,
        saveable_roots: &[SharedEntity],
        unloaded_entities: Vec<SharedEntity>,
        tracking_stopped: Vec<SharedEntity>,
    ) -> bool {
        // Serialize before `set_removed(UnloadedToChunk)` clears passenger links.
        let persistent = ChunkStorage::entities_to_persistent(saveable_roots);
        let queued = self.entity_store.queue_save(pos, persistent);
        self.detach_unloaded_entities(unloaded_entities, tracking_stopped);
        queued
    }

    /// Stops tracking and detaches entities the manager already removed on chunk unload.
    fn detach_unloaded_entities(
        &self,
        unloaded_entities: Vec<SharedEntity>,
        tracking_stopped: Vec<SharedEntity>,
    ) {
        for entity in tracking_stopped {
            self.remove_entity_from_tracker(entity.as_ref());
        }
        for entity in unloaded_entities {
            entity.set_level_callback(Arc::new(NullEntityCallback));
            entity.set_removed(RemovalReason::UnloadedToChunk);
            if let Some(living) = entity.cast::<Living<'_>>() {
                living.clear_combat_history();
            }
        }
    }

    /// Merges finished column loads, then finds columns that must be loaded before a live save
    /// can capture their entities. See [`WorldEntityManager::request_loads_for_save`].
    ///
    /// [`WorldEntityManager::request_loads_for_save`]: crate::entity::WorldEntityManager::request_loads_for_save
    pub(crate) fn request_entity_loads_for_save(
        self: &Arc<Self>,
        skipped: &FxHashSet<ChunkPos>,
    ) -> (Vec<ChunkPos>, FxHashSet<ChunkPos>) {
        self.process_pending_entity_loads();
        self.entity_manager.request_loads_for_save(skipped)
    }

    /// Queues every entity column except `skipped` for writing and unloads hidden ones.
    ///
    /// A live server only calls this through `Server::try_capture_live_save`, once
    /// [`Self::request_entity_loads_for_save`] reports nothing pending. A column still loading
    /// then has no live entities to save, so its stored copy is already current.
    pub(crate) fn capture_entities_for_save(self: &Arc<Self>, skipped: &FxHashSet<ChunkPos>) {
        let columns = self
            .entity_manager
            .chunks_to_save()
            .into_iter()
            .filter(|pos| !skipped.contains(pos))
            .collect();
        let pass = self.run_entity_save_pass_locked(Some(columns), false);
        debug_assert!(
            pass.needs_load.is_empty(),
            "columns with unloaded entities must be loaded before capture"
        );
    }

    fn run_entity_save_pass_locked(
        self: &Arc<Self>,
        remaining: Option<FxHashSet<ChunkPos>>,
        request_loads: bool,
    ) -> EntitySavePass {
        let chunks =
            remaining.unwrap_or_else(|| self.entity_manager.chunks_to_save().into_iter().collect());
        let mut saved = 0usize;
        let mut still_pending = FxHashSet::default();
        let mut needs_load = Vec::new();

        for pos in chunks {
            let action = if request_loads {
                self.entity_manager.prepare_chunk_save(pos)
            } else {
                self.entity_manager.prepare_loaded_chunk_save(pos)
            };
            match action {
                EntityChunkSaveAction::Store {
                    saveable_roots,
                    unloaded_entities,
                    tracking_stopped,
                } => {
                    if self.persist_and_detach_entity_column(
                        pos,
                        &saveable_roots,
                        unloaded_entities,
                        tracking_stopped,
                    ) {
                        saved += 1;
                    }
                }
                EntityChunkSaveAction::UnloadOnly {
                    unloaded_entities,
                    tracking_stopped,
                } => {
                    self.detach_unloaded_entities(unloaded_entities, tracking_stopped);
                }
                EntityChunkSaveAction::RequestLoad => {
                    needs_load.push(pos);
                    still_pending.insert(pos);
                }
                EntityChunkSaveAction::PendingLoad => {
                    still_pending.insert(pos);
                }
                EntityChunkSaveAction::NoOp => {}
            }
        }

        EntitySavePass {
            saved,
            still_pending,
            needs_load,
        }
    }

    /// Loads `needs_load` columns off-tick and waits for any other pending loads in
    /// `still_pending` to push their results into `pending_entity_loads`.
    ///
    /// On a disk read error, clears the chunk's `Pending` state back to absent and records it
    /// in [`EntityColumnLoadOutcome::failed_chunks`] instead of marking it `Loaded` as empty,
    /// preventing the next pass from overwriting unreadable disk entities.
    pub(crate) async fn load_pending_entity_columns(
        self: &Arc<Self>,
        needs_load: Vec<ChunkPos>,
        still_pending: &FxHashSet<ChunkPos>,
    ) -> EntityColumnLoadOutcome {
        let outcome = self.read_entity_columns(needs_load, true).await;

        self.entity_load_notify
            .wait_for(|| {
                !self.pending_entity_loads.lock().is_empty()
                    || !still_pending.iter().any(|pos| {
                        !outcome.failed_chunks.contains(pos)
                            && self.entity_manager.is_chunk_pending(*pos)
                    })
            })
            .await;

        outcome
    }

    /// Flushes entity column writes already queued on the tick thread.
    pub(crate) async fn flush_prepared_entities(
        &self,
        durability: SaveDurability,
    ) -> io::Result<()> {
        self.entity_store.flush_all(durability).await
    }

    /// Saves all loaded and populated entity columns, unloading hidden ones.
    ///
    /// Intended for shutdown and direct tests where the game tick loop is not concurrently
    /// mutating entities. Live `/save-all` captures on the tick thread via
    /// [`Self::capture_entities_for_save`] before flushing off-tick.
    pub async fn save_all_entities(
        self: &Arc<Self>,
        durability: SaveDurability,
    ) -> io::Result<usize> {
        let mut remaining: Option<FxHashSet<ChunkPos>> = None;
        let mut saved = 0usize;
        let mut first_load_error = None;

        loop {
            let pass = {
                self.process_pending_entity_loads();
                self.run_entity_save_pass_locked(remaining, true)
            };
            saved += pass.saved;

            if pass.still_pending.is_empty() {
                break;
            }

            let load_outcome = self
                .load_pending_entity_columns(pass.needs_load, &pass.still_pending)
                .await;
            if let Some(error) = load_outcome.first_error
                && first_load_error.is_none()
            {
                first_load_error = Some(error);
            }
            let mut next_remaining = pass.still_pending;
            for failed in load_outcome.failed_chunks {
                next_remaining.remove(&failed);
            }
            if next_remaining.is_empty() {
                break;
            }
            remaining = Some(next_remaining);
        }

        let flush_result = self.entity_store.flush_all(durability).await;
        if let Some(error) = first_load_error {
            return Err(error);
        }
        flush_result?;
        Ok(saved)
    }

    /// Spawns an item entity at the given position.
    ///
    /// This is a convenience method for dropping items in the world.
    ///
    /// Returns `None` if the item stack is empty.
    pub fn spawn_item(self: &Arc<Self>, pos: DVec3, item: ItemStack) -> Option<Arc<ItemEntity>> {
        self.spawn_item_with_velocity(pos, item, ItemEntity::default_spawn_velocity())
    }

    /// Spawns an item entity at the given position with initial velocity.
    ///
    /// Returns `None` if the item stack is empty.
    pub fn spawn_item_with_velocity(
        self: &Arc<Self>,
        pos: DVec3,
        item: ItemStack,
        velocity: DVec3,
    ) -> Option<Arc<ItemEntity>> {
        use crate::entity::next_entity_id;

        if item.is_empty() {
            return None;
        }

        let entity_id = next_entity_id();
        let entity = ItemEntity::with_item_and_velocity(
            &vanilla_entities::ITEM,
            entity_id,
            pos,
            item,
            velocity,
            Arc::downgrade(self),
        );
        if let Err(error) = self.try_add_entity(Arc::<ItemEntity>::clone(&entity)) {
            log::warn!("Failed to spawn item entity: {error}");
            return None;
        }
        Some(entity)
    }

    /// Drops an item at a block position with random offset and velocity.
    ///
    /// Mirrors vanilla's `Block.popResource()`. Used for block drops.
    /// The item spawns near the center of the block with slight random offset
    /// and small random velocity.
    pub fn pop_resource(
        self: &Arc<Self>,
        pos: BlockPos,
        item: ItemStack,
    ) -> Option<Arc<ItemEntity>> {
        use steel_registry::vanilla_entities;

        if item.is_empty() {
            return None;
        }

        // Respect doTileDrops gamerule
        if !self.get_game_rule(&BLOCK_DROPS) {
            return None;
        }

        // Vanilla uses EntityType.ITEM dimensions for offset calculation
        let half_height = f64::from(vanilla_entities::ITEM.dimensions.height) / 2.0;

        // Random offset within block (vanilla: nextDouble(-0.25, 0.25))
        let x = f64::from(pos.x()) + 0.5 + rand::random_range(-0.25..0.25);
        let y = f64::from(pos.y()) + 0.5 + rand::random_range(-0.25..0.25) - half_height;
        let z = f64::from(pos.z()) + 0.5 + rand::random_range(-0.25..0.25);

        let entity = self.spawn_item(DVec3::new(x, y, z), item)?;
        entity.set_default_pickup_delay();
        Some(entity)
    }

    /// Spawns experience at a block position when block drops are enabled.
    ///
    /// Mirrors Vanilla's `Block.popExperience`.
    pub fn pop_experience(self: &Arc<Self>, pos: BlockPos, amount: i32) {
        if amount <= 0 || !self.get_game_rule(&BLOCK_DROPS) {
            return;
        }

        ExperienceOrbEntity::award(
            self,
            DVec3::new(
                f64::from(pos.x()) + 0.5,
                f64::from(pos.y()) + 0.5,
                f64::from(pos.z()) + 0.5,
            ),
            amount,
        );
    }

    /// Drops an item from a block face with directional velocity.
    ///
    /// Mirrors vanilla's `Block.popResourceFromFace()`. Used for items ejected
    /// from a specific side of a block.
    pub fn pop_resource_from_face(
        self: &Arc<Self>,
        pos: BlockPos,
        face: Direction,
        item: ItemStack,
    ) -> Option<Arc<ItemEntity>> {
        use steel_registry::vanilla_entities;

        if item.is_empty() {
            return None;
        }

        if !self.get_game_rule(&BLOCK_DROPS) {
            return None;
        }

        let half_width = f64::from(vanilla_entities::ITEM.dimensions.width) / 2.0;
        let half_height = f64::from(vanilla_entities::ITEM.dimensions.height) / 2.0;

        let (step_x, step_y, step_z) = face.offset();

        // Position calculation (vanilla logic)
        let x = f64::from(pos.x())
            + 0.5
            + if step_x == 0 {
                rand::random_range(-0.25..0.25)
            } else {
                f64::from(step_x) * (0.5 + half_width)
            };
        let y = f64::from(pos.y())
            + 0.5
            + if step_y == 0 {
                rand::random_range(-0.25..0.25)
            } else {
                f64::from(step_y) * (0.5 + half_height)
            }
            - half_height;
        let z = f64::from(pos.z())
            + 0.5
            + if step_z == 0 {
                rand::random_range(-0.25..0.25)
            } else {
                f64::from(step_z) * (0.5 + half_width)
            };

        // Velocity in direction of face
        let delta_x = if step_x == 0 {
            rand::random_range(-0.1..0.1)
        } else {
            f64::from(step_x) * 0.1
        };
        let delta_y = if step_y == 0 {
            rand::random_range(0.0..0.1)
        } else {
            f64::from(step_y) * 0.1 + 0.1
        };
        let delta_z = if step_z == 0 {
            rand::random_range(-0.1..0.1)
        } else {
            f64::from(step_z) * 0.1
        };

        let entity = self.spawn_item_with_velocity(
            DVec3::new(x, y, z),
            item,
            DVec3::new(delta_x, delta_y, delta_z),
        )?;
        entity.set_default_pickup_delay();
        Some(entity)
    }

    /// Gets an entity by its network ID.
    ///
    /// Returns `None` if the entity is not live in the world.
    #[must_use]
    pub fn get_entity_by_id(&self, id: i32) -> Option<SharedEntity> {
        self.entity_manager.get_by_id(id)
    }

    /// Returns true if this exact entity is live in the world manager.
    pub(crate) fn contains_live_entity(&self, entity: &SharedEntity) -> bool {
        self.entity_manager.contains_live_entity(entity)
    }

    /// Queues a world change from world-local code for server safe-point processing.
    pub fn queue_world_change(&self, entity: SharedEntity, request: WorldChangeRequest) {
        self.pending_world_changes.lock().push((entity, request));
    }

    pub(crate) fn drain_world_changes(&self) -> Vec<(SharedEntity, WorldChangeRequest)> {
        mem::take(&mut *self.pending_world_changes.lock())
    }

    /// Gets an entity by its network ID if it is visible to vanilla gameplay lookups.
    ///
    /// Returns `None` if the entity is not live or is hidden in an inaccessible chunk.
    #[must_use]
    pub fn get_accessible_entity_by_id(&self, id: i32) -> Option<SharedEntity> {
        self.entity_manager.get_accessible_by_id(id)
    }

    /// Gets an entity by its UUID.
    ///
    /// Returns `None` if the entity is not live in the world.
    #[must_use]
    pub fn get_entity_by_uuid(&self, uuid: &uuid::Uuid) -> Option<SharedEntity> {
        self.entity_manager.get_by_uuid(uuid)
    }

    /// Gets an entity, falling back to a multipart part (vanilla `ServerLevel.getEntityOrPart`).
    /// Use this for client-supplied IDs, since clients target the parts they synthesize.
    #[must_use]
    pub fn get_accessible_entity_or_part_by_id(&self, id: i32) -> Option<SharedEntity> {
        if let Some(entity) = self.entity_manager.get_accessible_by_id(id) {
            return Some(entity);
        }
        self.entity_parts
            .lock()
            .get(&id)
            .map(|part| Arc::clone(part) as SharedEntity)
    }

    /// Gets all entities intersecting the given bounding box.
    ///
    /// Only returns entities in loaded chunks.
    #[must_use]
    pub fn get_entities_in_aabb(&self, aabb: &WorldAabb) -> Vec<SharedEntity> {
        self.get_entities_in_aabb_matching(aabb, |_| true)
    }

    /// Gets entities intersecting the given bounding box and matching `predicate`.
    ///
    /// Only returns entities in loaded chunks.
    #[must_use]
    pub fn get_entities_in_aabb_matching(
        &self,
        aabb: &WorldAabb,
        mut predicate: impl FnMut(&dyn Entity) -> bool,
    ) -> Vec<SharedEntity> {
        let mut entities = self
            .entity_manager
            .get_entities_in_aabb_matching(aabb, &mut predicate);
        self.append_parts_in_aabb(aabb, None, &mut predicate, &mut entities);
        entities
    }

    /// Gets entities intersecting `aabb` and matching `predicate`, reaching parts only
    /// through a parent in `aabb` without testing their own boxes (vanilla
    /// `Level.getEntitiesOfClass` and its `EntityTypeTest` overload).
    ///
    /// Only returns entities in loaded chunks.
    #[must_use]
    pub fn get_entities_of_class_matching(
        &self,
        aabb: &WorldAabb,
        mut predicate: impl FnMut(&dyn Entity) -> bool,
    ) -> Vec<SharedEntity> {
        let mut output = Vec::new();
        for entity in self.entity_manager.get_entities_in_aabb(aabb) {
            if predicate(entity.as_ref()) {
                output.push(Arc::clone(&entity));
            }
            for part in entity.parts() {
                if predicate(part.as_ref()) {
                    output.push(Arc::clone(part) as SharedEntity);
                }
            }
        }
        output
    }

    /// Gets entities in `aabb` matching `predicate`, excluding `except` and its parts
    /// (vanilla `Level.getEntities(Entity, AABB, Predicate)`).
    #[must_use]
    pub fn get_entities_in_aabb_excluding(
        &self,
        aabb: &WorldAabb,
        except: &dyn Entity,
        mut predicate: impl FnMut(&dyn Entity) -> bool,
    ) -> Vec<SharedEntity> {
        let except_id = except.id();
        let mut entities = self
            .entity_manager
            .get_entities_in_aabb_matching(aabb, |entity| {
                entity.id() != except_id && predicate(entity)
            });
        self.append_parts_in_aabb(aabb, Some(except_id), &mut predicate, &mut entities);
        entities
    }

    /// Visits the parts intersecting `aabb` and matching `predicate`, skipping `except_id`
    /// and its parts. Each part's own box is tested, as in vanilla's predicate overload.
    fn visit_parts_in_aabb(
        &self,
        aabb: &WorldAabb,
        except_id: Option<i32>,
        predicate: &mut impl FnMut(&dyn Entity) -> bool,
        mut visit: impl FnMut(&Arc<dyn PartEntity>) -> ControlFlow<()>,
    ) {
        // Snapshot first: `predicate` and `visit` may query the world again, and the
        // lock is not reentrant.
        let parts = {
            let entity_parts = self.entity_parts.lock();
            if entity_parts.is_empty() {
                return;
            }
            entity_parts.values().cloned().collect::<Vec<_>>()
        };

        for part in &parts {
            if let Some(except_id) = except_id
                && (part.id() == except_id
                    || part.parent().is_some_and(|parent| parent.id() == except_id))
            {
                continue;
            }
            if part.is_removed()
                || !aabb.intersects(part.bounding_box())
                || !predicate(part.as_ref())
            {
                continue;
            }
            if visit(part).is_break() {
                return;
            }
        }
    }

    /// Appends the multipart sub-entities intersecting `aabb` to `output`.
    fn append_parts_in_aabb(
        &self,
        aabb: &WorldAabb,
        except_id: Option<i32>,
        predicate: &mut impl FnMut(&dyn Entity) -> bool,
        output: &mut Vec<SharedEntity>,
    ) {
        self.visit_parts_in_aabb(aabb, except_id, predicate, |part| {
            output.push(Arc::clone(part) as SharedEntity);
            ControlFlow::Continue(())
        });
    }

    /// Returns whether any entity intersects the given bounding box and matches `predicate`.
    ///
    /// Only checks entities in loaded chunks.
    #[must_use]
    pub fn has_entity_in_aabb_matching(
        &self,
        aabb: &WorldAabb,
        mut predicate: impl FnMut(&dyn Entity) -> bool,
    ) -> bool {
        if self
            .entity_manager
            .has_entity_in_aabb_matching(aabb, &mut predicate)
        {
            return true;
        }

        let mut found = false;
        self.visit_parts_in_aabb(aabb, None, &mut predicate, |_| {
            found = true;
            ControlFlow::Break(())
        });
        found
    }

    /// Gets matching entity bounding boxes intersecting the given bounding box.
    ///
    /// Only checks entities in loaded chunks.
    #[must_use]
    pub fn get_entity_bounding_boxes_in_aabb_matching(
        &self,
        aabb: &WorldAabb,
        mut predicate: impl FnMut(&dyn Entity) -> bool,
    ) -> Vec<WorldAabb> {
        let mut boxes = self
            .entity_manager
            .get_entity_bounding_boxes_in_aabb_matching(aabb, &mut predicate);

        self.visit_parts_in_aabb(aabb, None, &mut predicate, |part| {
            boxes.push(part.bounding_box());
            ControlFlow::Continue(())
        });
        boxes
    }

    /// Gets entity shapes for movement collision through the selected conservative broad phase.
    #[must_use]
    pub(crate) fn get_movement_collision_boxes_in_aabb_matching(
        &self,
        aabb: &WorldAabb,
        candidates: EntityCollisionCandidates,
        predicate: impl FnMut(&dyn Entity) -> bool,
    ) -> Vec<WorldAabb> {
        self.entity_manager
            .get_movement_collision_boxes_in_aabb_matching(aabb, candidates, predicate)
    }

    /// Returns whether the selected movement-collision broad phase has a matching entity.
    #[must_use]
    pub(crate) fn has_movement_collision_in_aabb_matching(
        &self,
        aabb: &WorldAabb,
        candidates: EntityCollisionCandidates,
        predicate: impl FnMut(&dyn Entity) -> bool,
    ) -> bool {
        self.entity_manager
            .has_movement_collision_in_aabb_matching(aabb, candidates, predicate)
    }

    /// Gets the nearest entity intersecting the given bounding box and matching `predicate`.
    ///
    /// Only returns entities in loaded chunks.
    #[must_use]
    pub fn nearest_entity_in_aabb_matching(
        &self,
        aabb: &WorldAabb,
        origin: DVec3,
        mut predicate: impl FnMut(&dyn Entity) -> bool,
    ) -> Option<SharedEntity> {
        let nearest =
            self.entity_manager
                .nearest_entity_in_aabb_matching(aabb, origin, &mut predicate);
        let mut best = nearest.map(|entity| {
            let distance = entity.position().distance_squared(origin);
            (entity, distance)
        });

        self.visit_parts_in_aabb(aabb, None, &mut predicate, |part| {
            let distance = part.position().distance_squared(origin);
            if best.as_ref().is_none_or(|(_, current)| distance < *current) {
                best = Some((Arc::clone(part) as SharedEntity, distance));
            }
            ControlFlow::Continue(())
        });
        best.map(|(entity, _)| entity)
    }

    /// Gets the nearest player to `position` within `max_distance`.
    #[must_use]
    pub fn nearest_player(
        &self,
        position: DVec3,
        max_distance: f64,
        mut predicate: impl FnMut(&Player) -> bool,
    ) -> Option<Arc<Player>> {
        let max_distance_sqr = max_distance * max_distance;
        let mut nearest: Option<(Arc<Player>, f64)> = None;
        self.players.iter_players(|_, player| {
            if predicate(player) {
                let distance_sqr = player.position().distance_squared(position);
                if nearest_player_distance_in_range(distance_sqr, max_distance, max_distance_sqr)
                    && nearest
                        .as_ref()
                        .is_none_or(|(_, current)| distance_sqr < *current)
                {
                    nearest = Some((Arc::clone(player), distance_sqr));
                }
            }
            true
        });
        nearest.map(|(player, _)| player)
    }

    /// Gets the squared distance to the nearest player, if any player is present.
    #[must_use]
    pub fn nearest_player_distance_sqr(&self, position: DVec3) -> Option<f64> {
        let mut nearest = None;
        self.players.iter_players(|_, player| {
            if player.is_spectator() {
                return true;
            }
            let distance_sqr = player.position().distance_squared(position);
            if nearest.is_none_or(|current| distance_sqr < current) {
                nearest = Some(distance_sqr);
            }
            true
        });
        nearest
    }

    /// Gets entities matching vanilla's pushable entity selector for `pusher`.
    ///
    /// Vanilla also checks team collision rules; Steel has no teams yet, so this
    /// currently matches the null-team path where collision is allowed.
    #[must_use]
    pub fn get_pushable_entities(
        &self,
        pusher: &dyn Entity,
        aabb: &WorldAabb,
    ) -> Vec<SharedEntity> {
        self.get_entities_in_aabb_excluding(aabb, pusher, EntitySelector::pushable_by(pusher))
    }

    pub(crate) fn filter_pushable_entities(
        pusher: &dyn Entity,
        entities: Vec<SharedEntity>,
    ) -> Vec<SharedEntity> {
        let predicate = EntitySelector::pushable_by(pusher);

        entities
            .into_iter()
            .filter(|entity| predicate(entity.as_ref()))
            .collect()
    }

    /// Registers a game event listener in a chunk section.
    pub fn register_game_event_listener(
        &self,
        section_pos: SectionPos,
        listener: SharedGameEventListener,
    ) {
        let chunk_pos = ChunkPos::new(section_pos.x(), section_pos.z());
        let registry = self.game_event_listener_storage(chunk_pos);
        if let Some(registry) = registry {
            registry.register(section_pos.y(), listener);
        }
    }

    /// Unregisters a game event listener from a chunk section.
    pub fn unregister_game_event_listener(
        &self,
        section_pos: SectionPos,
        listener: &SharedGameEventListener,
    ) -> bool {
        let chunk_pos = ChunkPos::new(section_pos.x(), section_pos.z());
        let registry = self.game_event_listener_storage(chunk_pos);
        registry.is_some_and(|registry| registry.unregister(section_pos.y(), listener))
    }

    /// Returns a stable registry handle without retaining the chunk holder read guard.
    pub(super) fn game_event_listener_storage(
        &self,
        chunk_pos: ChunkPos,
    ) -> Option<Arc<GameEventListenerStorage>> {
        self.chunk_map.with_full_chunk(chunk_pos, |chunk| {
            Arc::clone(&chunk.game_event_listeners().registry)
        })
    }

    /// Dispatches a game event to all listeners in range.
    pub fn game_event(
        self: &Arc<Self>,
        event: GameEventRef,
        pos: BlockPos,
        context: &GameEventContext,
    ) {
        self.game_event_at(
            event,
            DVec3::new(
                f64::from(pos.x()) + 0.5,
                f64::from(pos.y()) + 0.5,
                f64::from(pos.z()) + 0.5,
            ),
            context,
        );
    }

    /// Dispatches a game event from an exact world position.
    pub fn game_event_at(
        self: &Arc<Self>,
        event: GameEventRef,
        source_pos: DVec3,
        context: &GameEventContext,
    ) {
        if !self.game_event_listener_count.has_any() {
            return;
        }
        let radius = event.notification_radius.max(0);
        let center = BlockPos::from(source_pos);
        let section_min_x = SectionPos::block_to_section_coord(center.x() - radius);
        let section_min_y = SectionPos::block_to_section_coord(center.y() - radius);
        let section_min_z = SectionPos::block_to_section_coord(center.z() - radius);
        let section_max_x = SectionPos::block_to_section_coord(center.x() + radius);
        let section_max_y = SectionPos::block_to_section_coord(center.y() + radius);
        let section_max_z = SectionPos::block_to_section_coord(center.z() + radius);
        let mut dispatcher = GameEventDispatcher::new(self, event, source_pos, context);

        for section_x in section_min_x..=section_max_x {
            for section_z in section_min_z..=section_max_z {
                let registry =
                    self.game_event_listener_storage(ChunkPos::new(section_x, section_z));
                if let Some(registry) = registry {
                    dispatcher.visit_chunk(&registry, section_min_y, section_max_y);
                }
            }
        }

        dispatcher.finish();
    }
}
