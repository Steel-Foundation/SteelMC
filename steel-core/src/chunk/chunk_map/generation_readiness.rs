use super::{
    Arc, ChunkHolder, ChunkMap, ChunkPos, ChunkStatus, ChunkTicketLevel, FullNeighborhoodCounts,
    FullNeighborhoodError, FullNeighborhoodIndex, FullPublication, FxHashMap, Instant,
    LoadLevelChange, PackedChunkPos, PostProcessGenerationError, ReadinessReconcileResult,
    TickableChunk, TickingChunkSnapshot, TickingReadiness, generation_status, is_block_ticking,
    is_entity_ticking, is_full,
};
use crate::chunk::chunk_ticket_manager::full_status;
use crate::chunk::full_chunk::FullChunkRef;
use crate::entity::EntityVisibility;
use crate::world::World;

struct TickingReadinessCandidate {
    pos: ChunkPos,
    holder: Arc<ChunkHolder>,
    desired: TickingReadiness,
    target: TickingReadiness,
}

impl ChunkMap {
    /// Updates scheduling for a chunk based on its new level.
    ///
    /// Returns `true` if the chunk still has unfinished generation work toward its target status.
    #[inline]
    pub(super) fn update_chunk_level(
        self: &Arc<Self>,
        pos: ChunkPos,
        new_level: Option<ChunkTicketLevel>,
    ) -> bool {
        // Recover from unloading if possible, else create new holder.
        let (chunk_holder, initialize_simulation) =
            if let Some(holder) = self.chunks.read_sync(&pos, |_, holder| Arc::clone(holder)) {
                (holder, false)
            } else {
                let Some(level) = new_level else {
                    return false;
                };

                if let Some(entry) = self.unloading_chunks.remove_sync(&pos) {
                    let holder = entry.1;
                    let _ = self.chunks.insert_sync(pos, Arc::clone(&holder));
                    (holder, true)
                } else {
                    let holder = Arc::new(ChunkHolder::new_with_full_publications(
                        pos,
                        level,
                        None,
                        self.world_gen_context.min_y(),
                        self.world_gen_context.height(),
                        Arc::downgrade(&self.full_publications),
                    ));
                    let _ = self.chunks.insert_sync(pos, Arc::clone(&holder));
                    (holder, true)
                }
            };

        let Some(level) = new_level else {
            self.begin_chunk_unload(pos, &chunk_holder);
            return false;
        };

        let old = chunk_holder.swap_load_level(level);
        if initialize_simulation {
            chunk_holder.set_simulation_level(self.scheduling.simulation_level(pos));
        }
        if old != Some(level) {
            chunk_holder.update_highest_allowed_status(Some(level));
        }
        let full = chunk_holder.try_full_chunk();
        if let Some(full) = full {
            let world = self.world_gen_context.world();
            world.update_entity_chunk_visibility(pos, chunk_holder.entity_visibility());
            Self::register_pending_promotion_entities(&world, pos, full);
        }
        if is_full(level)
            && !old.is_some_and(is_full)
            && full.is_some()
            && chunk_holder.is_full_status_initialized()
        {
            self.full_publications.publish(&chunk_holder);
        }
        generation_status(Some(level)).is_some_and(|status| {
            self.generation_scheduler
                .register_or_update_chunk(pos, &chunk_holder, status)
        })
    }

    /// Tears an active holder down and moves it to `unloading_chunks` for deferred unload.
    fn begin_chunk_unload(&self, pos: ChunkPos, chunk_holder: &Arc<ChunkHolder>) {
        self.generation_scheduler.unregister_chunk(pos);
        chunk_holder.clear_generation_load_error();
        chunk_holder.clear_load_level();
        chunk_holder.set_simulation_level(None);
        chunk_holder.update_highest_allowed_status(None);

        // Stage any promoted worldgen entities before hiding so they enter `chunks_to_unload`.
        let world = self.world_gen_context.world();
        let full = chunk_holder.try_full_chunk();
        if let Some(full) = full {
            Self::register_pending_promotion_entities(&world, pos, full);
        }
        world.update_entity_chunk_visibility(pos, EntityVisibility::Hidden);
        world.flush_poi_column(pos);

        if let Some(full) = full {
            full.suspend_block_entities(chunk_holder);
        }

        if let Some((_, holder)) = self.chunks.remove_sync(&pos) {
            let _ = self.unloading_chunks.insert_sync(pos, holder);
        }
    }

    pub(super) fn prepare_ticking_readiness_demotions(
        &self,
        changes: &[LoadLevelChange],
    ) -> Result<bool, FullNeighborhoodError> {
        let changes = changes.iter().filter(|change| {
            // A holder can lose tickability or Full neighborhood membership only if its
            // previous level allowed Full. Level changes within one Full status are inert.
            change.old_level.is_some_and(is_full)
                && full_status(change.old_level) != full_status(change.new_level)
        });
        let new_levels = changes
            .clone()
            .map(|change| (change.pos, change.new_level))
            .collect::<FxHashMap<_, _>>();
        if new_levels.is_empty() {
            return Ok(false);
        }

        let removed_contributors = changes
            .clone()
            .filter(|change| !change.new_level.is_some_and(is_full))
            .filter_map(|change| {
                self.chunks
                    .read_sync(&change.pos, |_, holder| (change.pos, Arc::clone(holder)))
            })
            .collect::<Vec<_>>();
        let dirty = {
            let mut neighborhood = self.full_neighborhood.lock();
            for (pos, holder) in &removed_contributors {
                neighborhood.remove_contributor_if_matches(*pos, holder)?;
            }
            for change in changes {
                neighborhood.mark_dirty(change.pos);
            }
            neighborhood.dirty_counts_snapshot()
        };

        let candidates = self.readiness_candidates(&dirty, Some(&new_levels));
        let snapshot_changed = self.apply_readiness_demotions(&candidates);
        self.update_pending_readiness(&candidates);
        Ok(snapshot_changed)
    }

    #[cfg(test)]
    pub(super) fn reconcile_ticking_readiness(
        &self,
        changed_positions: &[ChunkPos],
    ) -> Result<bool, FullNeighborhoodError> {
        self.reconcile_ticking_readiness_measured(changed_positions)
            .map(|result| result.snapshot_changed)
    }

    pub(super) fn reconcile_ticking_readiness_measured(
        &self,
        changed_positions: &[ChunkPos],
    ) -> Result<ReadinessReconcileResult, FullNeighborhoodError> {
        let publications = self.full_publications.drain();
        if publications.is_empty() && changed_positions.is_empty() {
            return Ok(ReadinessReconcileResult::default());
        }
        let mut contributor_updates = FxHashMap::default();
        let mut activation_holders = FxHashMap::default();

        for &pos in changed_positions {
            contributor_updates.insert(pos, self.current_full_contributor(pos));
        }
        for publication in publications {
            if let Some(holder) = self.validate_full_publication(&publication) {
                contributor_updates.insert(publication.pos, Some(Arc::clone(&holder)));
                activation_holders.insert(publication.pos, holder);
            }
        }

        let dirty = {
            let mut neighborhood = self.full_neighborhood.lock();
            for &pos in changed_positions {
                neighborhood.mark_dirty(pos);
            }
            for (pos, holder) in &contributor_updates {
                neighborhood.reconcile_contributor(*pos, holder.as_ref())?;
            }
            neighborhood.take_dirty_counts()
        };

        let activation_holders = activation_holders.into_values().collect::<Vec<_>>();
        self.activate_full_holders(activation_holders);
        Ok(self.apply_final_readiness(dirty))
    }

    fn activate_full_holders(&self, mut activation_holders: Vec<Arc<ChunkHolder>>) {
        // Vanilla runs each Full-load callback from the main-executor task whose
        // ordering depends on asynchronous completion history. Steel deliberately
        // stabilizes this load-only cross-chunk tie by packed chunk position while
        // retaining each chunk's native block-entity map order.
        activation_holders.sort_unstable_by_key(|holder| PackedChunkPos::from(holder.get_pos()));
        let world = self.world_gen_context.world();
        for holder in &activation_holders {
            if let Some(full) = holder.try_full_chunk() {
                let pos = holder.get_pos();
                world.update_entity_chunk_visibility(pos, holder.entity_visibility());
                Self::register_pending_promotion_entities(&world, pos, full);
            }
        }
        self.activate_block_entities(&activation_holders);
    }

    pub(super) fn register_pending_promotion_entities(
        world: &Arc<World>,
        pos: ChunkPos,
        full: FullChunkRef<'_>,
    ) {
        let pending = full.take_pending_promotion_entities();
        if !pending.is_empty() {
            world.register_loaded_chunk_entities(pos, ChunkStatus::Full, pending);
        }
    }

    /// Rebuilds every gameplay ticking view from one optimized SCC traversal.
    ///
    /// This runs only after lifecycle/readiness changes, never as fixed per-tick
    /// bookkeeping. The published snapshot owns holders but never component guards,
    /// so callbacks cannot retain section or chunk-component locks.
    pub(crate) fn rebuild_ticking_chunk_snapshot(&self) -> usize {
        let mut block = Vec::new();
        let mut random_chunk_indices = Vec::new();
        let mut entity_indices = Vec::new();

        self.chunks.iter_sync(|pos, holder| {
            let Some(simulation_level) = holder.simulation_level() else {
                return true;
            };
            let readiness = holder.ticking_readiness_snapshot();
            if !simulation_level.is_block_ticking() || !readiness.is_block_ticking() {
                return true;
            }
            let Some(full) = holder.try_full_chunk() else {
                return true;
            };
            let randomly_ticking_sections =
                Arc::clone(full.common().sections.random_tick_sections());

            let index = block.len();
            block.push(TickableChunk {
                pos: *pos,
                holder: Arc::clone(holder),
                randomly_ticking_sections,
            });
            if simulation_level.is_entity_ticking() {
                random_chunk_indices.push(index);
                if readiness.is_entity_ticking() {
                    entity_indices.push(index);
                }
            }
            true
        });

        let reconciled = self
            .world_gen_context
            .world()
            .reconcile_active_scheduled_tick_chunks(block.iter().map(|chunk| chunk.pos));
        if let Err(error) = reconciled {
            panic!(
                "Full chunk scheduled-tick ownership invariant failed during ticking snapshot rebuild: {error:?}"
            );
        }

        let ticking_chunk_count = block.len();
        self.ticking_chunks.store(Arc::new(TickingChunkSnapshot {
            block: block.into_boxed_slice(),
            random_chunk_indices: random_chunk_indices.into_boxed_slice(),
            entity_indices: entity_indices.into_boxed_slice(),
        }));
        ticking_chunk_count
    }

    pub(super) fn ticking_snapshot_membership(
        readiness: TickingReadiness,
        simulation_level: Option<ChunkTicketLevel>,
    ) -> (bool, bool, bool) {
        let block = simulation_level.is_some_and(ChunkTicketLevel::is_block_ticking)
            && readiness != TickingReadiness::Unready;
        let random = block && simulation_level.is_some_and(ChunkTicketLevel::is_entity_ticking);
        let entity = random && readiness == TickingReadiness::EntityTicking;
        (block, random, entity)
    }

    // Readiness bookkeeping scans candidates once. Keep these lookups uncached so the
    // four-entry gameplay cache remains focused on repeated callback locality.
    fn current_full_contributor(&self, pos: ChunkPos) -> Option<Arc<ChunkHolder>> {
        let holder = self
            .chunks
            .read_sync(&pos, |_, holder| Arc::clone(holder))?;
        holder.is_full_contributor().then_some(holder)
    }

    fn validate_full_publication(&self, publication: &FullPublication) -> Option<Arc<ChunkHolder>> {
        let published_holder = publication.holder.upgrade()?;
        let active_holder = self
            .chunks
            .read_sync(&publication.pos, |_, holder| Arc::clone(holder))?;
        (Arc::ptr_eq(&published_holder, &active_holder) && active_holder.is_full_contributor())
            .then_some(active_holder)
    }

    fn readiness_candidates(
        &self,
        dirty: &[(ChunkPos, FullNeighborhoodCounts)],
        new_levels: Option<&FxHashMap<ChunkPos, Option<ChunkTicketLevel>>>,
    ) -> Vec<TickingReadinessCandidate> {
        dirty
            .iter()
            .filter_map(|(pos, counts)| {
                let holder = self.chunks.read_sync(pos, |_, holder| Arc::clone(holder))?;
                let load_level = match new_levels.and_then(|levels| levels.get(pos)) {
                    Some(level) => *level,
                    None => holder.load_level(),
                };
                let desired = Self::desired_ticking_readiness(load_level);
                let target = Self::target_ticking_readiness(&holder, load_level, *counts);
                Some(TickingReadinessCandidate {
                    pos: *pos,
                    holder,
                    desired,
                    target,
                })
            })
            .collect()
    }

    const fn desired_ticking_readiness(level: Option<ChunkTicketLevel>) -> TickingReadiness {
        if is_entity_ticking(level) {
            TickingReadiness::EntityTicking
        } else if is_block_ticking(level) {
            TickingReadiness::BlockTicking
        } else {
            TickingReadiness::Unready
        }
    }

    fn target_ticking_readiness(
        holder: &ChunkHolder,
        level: Option<ChunkTicketLevel>,
        counts: FullNeighborhoodCounts,
    ) -> TickingReadiness {
        if !holder.is_full_ready() {
            return TickingReadiness::Unready;
        }
        if is_entity_ticking(level) && counts.entity_ticking_ready() {
            TickingReadiness::EntityTicking
        } else if is_block_ticking(level) && counts.block_ticking_ready() {
            TickingReadiness::BlockTicking
        } else {
            TickingReadiness::Unready
        }
    }

    fn transition_candidate_readiness(
        candidate: &TickingReadinessCandidate,
        world: &Arc<World>,
    ) -> bool {
        let Some(previous) = candidate
            .holder
            .transition_ticking_readiness(candidate.target)
        else {
            return false;
        };
        let simulation_level = candidate.holder.simulation_level();
        world.update_entity_chunk_visibility(candidate.pos, candidate.holder.entity_visibility());
        Self::ticking_snapshot_membership(previous, simulation_level)
            != Self::ticking_snapshot_membership(candidate.target, simulation_level)
    }

    fn apply_readiness_demotions(&self, candidates: &[TickingReadinessCandidate]) -> bool {
        let world = self.world_gen_context.world();
        let mut snapshot_changed = false;
        for candidate in candidates {
            let current = candidate.holder.ticking_readiness_snapshot().readiness();
            if current > candidate.target {
                snapshot_changed |= Self::transition_candidate_readiness(candidate, &world);
            }
        }
        snapshot_changed
    }

    fn apply_final_readiness(
        &self,
        dirty: Vec<(ChunkPos, FullNeighborhoodCounts)>,
    ) -> ReadinessReconcileResult {
        if dirty.is_empty() {
            return ReadinessReconcileResult::default();
        }

        let candidates = self.readiness_candidates(&dirty, None);
        let mut result = ReadinessReconcileResult {
            snapshot_changed: self.apply_readiness_demotions(&candidates),
            candidate_count: candidates.len(),
            ..ReadinessReconcileResult::default()
        };
        self.update_pending_readiness(&candidates);

        let world = self.world_gen_context.world();
        let mut any_promoted = false;
        for candidate in &candidates {
            let current = candidate.holder.ticking_readiness_snapshot().readiness();
            if current >= candidate.target {
                continue;
            }

            if current == TickingReadiness::Unready {
                let start = Instant::now();
                let post_process_result = candidate.holder.post_process_generation();
                result.post_process_generation += start.elapsed();
                let post_process_position_count = match post_process_result {
                    Ok(count) => count,
                    Err(error) => {
                        Self::log_postprocessing_failure(candidate, error);
                        continue;
                    }
                };
                result.post_process_chunk_count += 1;
                result.post_process_position_count += post_process_position_count;

                if let Err(error) = world.unpack_scheduled_ticks(candidate.pos) {
                    panic!(
                        "Full chunk scheduled-tick ownership invariant failed during readiness activation: {error:?}"
                    );
                }
            }

            result.snapshot_changed |= Self::transition_candidate_readiness(candidate, &world);
            any_promoted = true;
        }

        if any_promoted {
            self.update_pending_readiness(&candidates);
        }
        result
    }

    fn update_pending_readiness(&self, candidates: &[TickingReadinessCandidate]) {
        let mut neighborhood = self.full_neighborhood.lock();
        for candidate in candidates {
            let confirmed = candidate.holder.ticking_readiness_snapshot().readiness();
            if confirmed < candidate.desired {
                neighborhood.ensure_pending_readiness(candidate.pos, &candidate.holder);
            } else {
                neighborhood.clear_pending_readiness(candidate.pos);
            }
        }
    }

    fn log_postprocessing_failure(
        candidate: &TickingReadinessCandidate,
        error: PostProcessGenerationError,
    ) {
        tracing::error!(
            chunk = ?candidate.pos,
            ?error,
            desired = ?candidate.desired,
            target = ?candidate.target,
            load_level = ?candidate.holder.load_level(),
            "Failed to prepare Full chunk for ticking readiness"
        );
    }

    pub(super) fn clear_all_ticking_readiness(&self) {
        let mut updates = Vec::new();
        self.chunks.iter_sync(|pos, holder| {
            if holder
                .transition_ticking_readiness(TickingReadiness::Unready)
                .is_some()
            {
                updates.push((*pos, holder.entity_visibility()));
            }
            true
        });
        if updates.is_empty() {
            return;
        }
        let world = self.world_gen_context.world();
        for (pos, visibility) in updates {
            world.update_entity_chunk_visibility(pos, visibility);
        }
    }

    pub(super) fn rebuild_ticking_readiness(
        &self,
    ) -> Result<ReadinessReconcileResult, FullNeighborhoodError> {
        self.full_publications.drain();
        let mut active = Vec::new();
        self.chunks.iter_sync(|pos, holder| {
            active.push((*pos, Arc::clone(holder)));
            true
        });

        let mut rebuilt = FullNeighborhoodIndex::default();
        for (pos, holder) in &active {
            rebuilt.mark_dirty(*pos);
            let contributor = holder.is_full_contributor().then_some(holder);
            rebuilt.reconcile_contributor(*pos, contributor)?;
        }
        let dirty = rebuilt.take_dirty_counts();
        *self.full_neighborhood.lock() = rebuilt;
        let activation_holders = active
            .into_iter()
            .map(|(_, holder)| holder)
            .collect::<Vec<_>>();
        self.activate_full_holders(activation_holders);
        Ok(self.apply_final_readiness(dirty))
    }

    pub(super) fn recover_ticking_readiness_index(
        &self,
        error: FullNeighborhoodError,
    ) -> ReadinessReconcileResult {
        tracing::error!(
            ?error,
            "Full-neighborhood index invariant failed; rebuilding from active chunks"
        );
        self.clear_all_ticking_readiness();
        *self.full_neighborhood.lock() = FullNeighborhoodIndex::default();
        match self.rebuild_ticking_readiness() {
            Ok(result) => result,
            Err(rebuild_error) => {
                tracing::error!(
                    ?rebuild_error,
                    "Failed to rebuild Full-neighborhood index; ticking readiness remains revoked"
                );
                self.clear_all_ticking_readiness();
                *self.full_neighborhood.lock() = FullNeighborhoodIndex::default();
                ReadinessReconcileResult::default()
            }
        }
    }
}
