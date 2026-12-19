use super::{
    Arc, ChunkGenerationTask, ChunkHolder, ChunkMap, ChunkPos, ChunkStatus, ChunkTicketLevel,
    FullNeighborhoodCounts, FullNeighborhoodError, FullNeighborhoodIndex, FullPublication,
    FxHashMap, FxHashSet, GENERATION_THREAD_MULTIPLE, GenerationTaskPriority, Instant,
    LoadLevelChange, Ordering, PackedChunkPos, PostProcessGenerationError,
    ReadinessReconcileResult, RunningGenerationTaskPermit, TickableChunk, TickingChunkSnapshot,
    TickingReadiness, TickingReadinessCandidate, instrument, is_block_ticking, is_entity_ticking,
    is_full,
};
use crate::chunk::{chunk_generation_task::GenerationTaskBatch, chunk_ticket_manager::full_status};

impl ChunkMap {
    /// Schedules a new generation task.
    #[inline]
    #[instrument(level = "trace", skip(self, holders), fields(chunk = ?pos, target = ?target_status))]
    pub(crate) fn schedule_generation_task_b(
        self: &Arc<Self>,
        target_status: ChunkStatus,
        pos: ChunkPos,
        holders: &mut GenerationTaskBatch<'_>,
    ) -> Arc<ChunkGenerationTask> {
        let task = Arc::new(ChunkGenerationTask::new(
            pos,
            target_status,
            holders,
            Arc::clone(&self.generation_pool),
            self.cancel_token.child_token(),
        ));
        holders.tasks.push(Arc::clone(&task));
        task
    }

    /// Runs queued generation tasks.
    #[instrument(level = "trace", skip(self))]
    pub fn run_generation_tasks_b(&self) {
        if self.generation_refill_stopped.load(Ordering::Acquire) {
            return;
        }

        let mut pending = self.pending_generation_tasks.lock();
        if pending.is_empty() {
            return;
        }

        pending.retain(|task| !task.is_cancelled());
        if pending.is_empty() {
            return;
        }

        let running_tasks = self.running_generation_tasks.load(Ordering::Acquire);
        let max_running_tasks = self.max_running_generation_tasks();
        let available_slots = max_running_tasks.saturating_sub(running_tasks);
        if available_slots == 0 {
            tracing::trace!(
                pending = pending.len(),
                running_tasks,
                max_running_tasks,
                "Generation task cap reached"
            );
            return;
        }

        let task_count = pending.len().min(available_slots);
        if task_count < pending.len() {
            pending.sort_by_cached_key(|task| Self::generation_task_priority(task));
        }

        tracing::trace!(
            task_count,
            pending = pending.len(),
            running_tasks,
            max_running_tasks,
            "Running generation tasks"
        );
        let tasks = pending.drain(..task_count).collect::<Vec<_>>();
        self.running_generation_tasks
            .fetch_add(tasks.len(), Ordering::AcqRel);
        drop(pending); // Release lock before spawning

        for task in tasks {
            let permit = RunningGenerationTaskPermit {
                chunk_map: Arc::clone(&task.chunk_map),
                task: Arc::clone(&task),
            };
            self.task_tracker.spawn_on(
                async move {
                    let _permit = permit;
                    task.run().await;
                },
                self.chunk_runtime.handle(),
            );
        }
    }

    pub(crate) fn max_running_generation_tasks(&self) -> usize {
        self.generation_pool.current_num_threads().max(1) * GENERATION_THREAD_MULTIPLE
    }

    pub(super) fn generation_task_priority(task: &ChunkGenerationTask) -> GenerationTaskPriority {
        let holder = task.center_holder();
        GenerationTaskPriority::for_levels(holder.load_level(), holder.simulation_level())
    }

    /// Updates scheduling for a chunk based on its new level.
    ///
    /// Returns the holder for every loaded level and `None` only when unloading, so every
    /// position granted a level owns a live holder before `ChunkGenerationTask::new` reads it.
    #[inline]
    pub(super) fn update_chunk_level(
        self: &Arc<Self>,
        pos: ChunkPos,
        new_level: Option<ChunkTicketLevel>,
    ) -> Option<Arc<ChunkHolder>> {
        // Recover from unloading if possible, else create new holder.
        let (chunk_holder, initialize_simulation) =
            if let Some(holder) = self.chunks.read_sync(&pos, |_, holder| Arc::clone(holder)) {
                (holder, false)
            } else {
                let level = new_level?;

                if let Some(entry) = self.unloading_chunks.remove_sync(&pos) {
                    let holder = entry.1;
                    holder.revive_from_unloading();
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
            return None;
        };

        let old = chunk_holder.swap_load_level(level);
        if initialize_simulation {
            // Simulation level and readiness are paired snapshot-membership inputs.
            // This direct change stays inside `run_chunk_source_updates`; the later
            // readiness reconciliation must report its delta in `snapshot_dirty`
            // before the boundary publishes the snapshot.
            chunk_holder.set_simulation_level(self.scheduling.simulation_level(pos));
        }
        if old != Some(level) {
            chunk_holder.update_highest_allowed_status(Some(level));
        }
        if chunk_holder.try_chunk(ChunkStatus::Empty).is_some() {
            let world = self.world_gen_context.world();
            world.on_entity_chunk_loaded(pos);
            world.update_entity_chunk_visibility(pos, chunk_holder.entity_visibility());
        }
        if is_full(level)
            && !old.is_some_and(is_full)
            && chunk_holder.is_full_status_initialized()
            && chunk_holder.published_status() == Some(ChunkStatus::Full)
            && chunk_holder.try_chunk(ChunkStatus::Full).is_some()
        {
            self.full_publications.publish(&chunk_holder);
        }
        Some(chunk_holder)
    }

    /// Tears an active holder down and moves it to `unloading_chunks` for deferred unload.
    fn begin_chunk_unload(&self, pos: ChunkPos, chunk_holder: &Arc<ChunkHolder>) {
        chunk_holder.begin_unloading();
        chunk_holder.cancel_generation_task();
        chunk_holder.clear_load_level();
        // Keep this simulation change paired with the readiness demotion and
        // dirty-position reporting in the same scheduling boundary. Publishing
        // between those updates would leave the snapshot membership stale.
        chunk_holder.set_simulation_level(None);
        chunk_holder.update_highest_allowed_status(None);
        // Wake any await_chunk futures so generation tasks holding refs to
        // this chunk can detect the status is disallowed and exit.
        chunk_holder.wake_all_watchers();

        // Save dirty POIs, but leave the columns loaded (as vanilla does).
        let world = self.world_gen_context.world();
        world.on_entity_chunk_unload_start(pos);
        world.flush_poi_column(pos);

        if let Some(chunk) = chunk_holder.try_full_chunk() {
            chunk.suspend_block_entities(chunk_holder);
        }

        if let Some((_, holder)) = self.chunks.remove_sync(&pos) {
            let _ = self.unloading_chunks.insert_sync(pos, holder);
        }
    }

    pub(super) fn prepare_ticking_readiness_demotions(
        &self,
        changes: &[LoadLevelChange],
        snapshot_dirty: &mut Vec<ChunkPos>,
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
        let snapshot_changed = self.apply_readiness_demotions(&candidates, snapshot_dirty);
        self.update_pending_readiness(&candidates);
        Ok(snapshot_changed)
    }

    #[cfg(test)]
    pub(super) fn reconcile_ticking_readiness(
        &self,
        changed_positions: &[ChunkPos],
    ) -> Result<bool, FullNeighborhoodError> {
        self.reconcile_ticking_readiness_measured(changed_positions, &mut Vec::new())
            .map(|result| result.snapshot_changed)
    }

    pub(super) fn reconcile_ticking_readiness_measured(
        &self,
        changed_positions: &[ChunkPos],
        snapshot_dirty: &mut Vec<ChunkPos>,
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

        let mut activation_holders = activation_holders.into_values().collect::<Vec<_>>();
        // Vanilla runs each Full-load callback from the main-executor task whose
        // ordering depends on asynchronous completion history. Steel deliberately
        // stabilizes this load-only cross-chunk tie by packed chunk position while
        // retaining each chunk's native block-entity map order.
        activation_holders.sort_unstable_by_key(|holder| PackedChunkPos::from(holder.get_pos()));
        self.activate_block_entities(&activation_holders);
        Ok(self.apply_final_readiness(dirty, snapshot_dirty))
    }

    /// Computes the snapshot entry for one holder when it currently satisfies
    /// block-ticking membership. Shared by full rebuilds and incremental
    /// updates so both publish identical membership semantics.
    fn tickable_chunk_if_member(pos: ChunkPos, holder: &Arc<ChunkHolder>) -> Option<TickableChunk> {
        let simulation_level = holder.simulation_level()?;
        let readiness = holder.ticking_readiness_snapshot();
        if !simulation_level.is_block_ticking() || !readiness.is_block_ticking() {
            return None;
        }
        let full = holder.try_full_chunk()?;
        let (_, random, entity) =
            Self::ticking_snapshot_membership(readiness.readiness(), Some(simulation_level));
        Some(TickableChunk {
            pos,
            holder: Arc::clone(holder),
            randomly_ticking_sections: Arc::clone(full.common().sections.random_tick_sections()),
            random,
            entity,
        })
    }

    /// Builds the index views from entry flags so full rebuilds and incremental
    /// updates publish identical list semantics.
    fn assemble_ticking_snapshot(block: Vec<TickableChunk>) -> TickingChunkSnapshot {
        let mut random_chunk_indices = Vec::new();
        let mut entity_indices = Vec::new();
        for (index, entry) in block.iter().enumerate() {
            if entry.random {
                random_chunk_indices.push(index);
            }
            if entry.entity {
                entity_indices.push(index);
            }
        }
        TickingChunkSnapshot {
            block: block.into_boxed_slice(),
            random_chunk_indices: random_chunk_indices.into_boxed_slice(),
            entity_indices: entity_indices.into_boxed_slice(),
        }
    }

    /// Rebuilds every gameplay ticking view from one optimized SCC traversal.
    ///
    /// This runs only after lifecycle/readiness changes, never as fixed per-tick
    /// bookkeeping. The published snapshot owns holders but never component guards,
    /// so callbacks cannot retain section or chunk-component locks.
    pub(crate) fn rebuild_ticking_chunk_snapshot(&self) -> usize {
        let mut block = Vec::new();
        self.chunks.iter_sync(|pos, holder| {
            if let Some(tickable) = Self::tickable_chunk_if_member(*pos, holder) {
                block.push(tickable);
            }
            true
        });

        if let Err(error) = self
            .world_gen_context
            .world()
            .reconcile_active_scheduled_tick_chunks(block.iter().map(|chunk| chunk.pos))
        {
            panic!(
                "Full chunk scheduled-tick ownership invariant failed during ticking snapshot rebuild: {error:?}"
            );
        }

        let ticking_chunk_count = block.len();
        self.ticking_chunks
            .store(Arc::new(Self::assemble_ticking_snapshot(block)));
        ticking_chunk_count
    }

    /// Incrementally republishes the ticking snapshot after a lifecycle boundary.
    ///
    /// Callers push a position exactly where a membership delta is reported
    /// (simulation-level changes and readiness transitions), which is equivalent
    /// to the previous full-rebuild trigger: every membership input change
    /// reaches the snapshot through one of those deltas — Full presence gains
    /// promote readiness, unloads demote it or arrive as simulation changes, and
    /// active-presence changes ride along with them. The publish nevertheless
    /// re-derives membership from current holder state for the pushed positions,
    /// which absorbs net-zero delta chains and confirms each change against the
    /// published snapshot.
    ///
    /// Only `snapshot_dirty` positions are re-derived; every other entry is
    /// copied unchanged without re-reading its holder. Surviving entries keep
    /// their relative order, departed members are removed without reordering,
    /// and new members are appended at the end in dirty-list order, so
    /// scheduled-tick tie-break ranks stay stable for untouched chunks. The
    /// scheduler's active set and deadline indexes are updated for exactly the
    /// affected positions. Falls back to a full rebuild when publishing from an
    /// empty snapshot (preserving HEAD's initial traversal order), when holder
    /// identity at a position changed within one boundary, or when the scheduler
    /// reports an ownership-invariant violation.
    /// As with [`ChunkMap::advance_scheduling`], callers must not overlap
    /// [`ChunkMap::tick_game`].
    pub(crate) fn apply_ticking_snapshot_updates(&self, snapshot_dirty: &[ChunkPos]) -> usize {
        let current = self.ticking_chunks.load();
        if current.block.is_empty() && !snapshot_dirty.is_empty() {
            // Dirty-append order cannot reproduce HEAD's initial SCC traversal
            // order. Use the full traversal for the first publication and whenever
            // a previously emptied snapshot gains members again.
            return self.rebuild_ticking_chunk_snapshot();
        }
        let dirty = snapshot_dirty.iter().copied().collect::<FxHashSet<_>>();
        let mut block = Vec::with_capacity(current.block.len());
        let mut removed = Vec::new();
        let mut shifted = Vec::new();
        let mut added = Vec::new();
        let mut seen = FxHashSet::default();
        let mut changed = false;

        for (old_index, entry) in current.block.iter().enumerate() {
            let new_index = block.len();
            if dirty.contains(&entry.pos) {
                seen.insert(entry.pos);
                let fresh = self
                    .chunks
                    .read_sync(&entry.pos, |_, holder| Arc::clone(holder))
                    .and_then(|holder| Self::tickable_chunk_if_member(entry.pos, &holder));
                match fresh {
                    Some(fresh) if Arc::ptr_eq(&fresh.holder, &entry.holder) => {
                        changed |= fresh.random != entry.random || fresh.entity != entry.entity;
                        block.push(fresh);
                    }
                    // Holder identity at one position only changes across
                    // publishes; re-derive everything rather than risk a
                    // partially updated snapshot.
                    Some(_) => return self.rebuild_ticking_chunk_snapshot(),
                    None => {
                        changed = true;
                        removed.push(entry.pos);
                        continue;
                    }
                }
            } else {
                block.push(entry.clone());
            }
            if new_index != old_index {
                shifted.push((entry.pos, new_index));
            }
        }

        // Append new members in dirty-list order so multi-member publishes stay
        // deterministic for scheduled-tick tie-breaks.
        let mut processed = FxHashSet::default();
        for &pos in snapshot_dirty {
            if seen.contains(&pos) || !processed.insert(pos) {
                continue;
            }
            let fresh = self
                .chunks
                .read_sync(&pos, |_, holder| Arc::clone(holder))
                .and_then(|holder| Self::tickable_chunk_if_member(pos, &holder));
            let Some(fresh) = fresh else {
                continue;
            };
            changed = true;
            added.push((pos, block.len()));
            block.push(fresh);
        }

        if !changed {
            return current.block.len();
        }

        if !removed.is_empty() || !shifted.is_empty() || !added.is_empty() {
            let world = self.world_gen_context.world();
            if let Err(error) =
                world.update_active_scheduled_tick_chunks(&removed, &shifted, &added)
            {
                tracing::error!(
                    ?error,
                    "Scheduled-tick index invariant failed during incremental snapshot update; rebuilding"
                );
                return self.rebuild_ticking_chunk_snapshot();
            }
        }

        let ticking_chunk_count = block.len();
        self.ticking_chunks
            .store(Arc::new(Self::assemble_ticking_snapshot(block)));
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
    pub(super) fn current_full_contributor(&self, pos: ChunkPos) -> Option<Arc<ChunkHolder>> {
        let holder = self
            .chunks
            .read_sync(&pos, |_, holder| Arc::clone(holder))?;
        if !holder.load_level().is_some_and(is_full)
            || !holder.is_full_status_initialized()
            || holder.published_status() != Some(ChunkStatus::Full)
            || holder.try_chunk(ChunkStatus::Full).is_none()
        {
            return None;
        }
        Some(holder)
    }

    pub(super) fn validate_full_publication(
        &self,
        publication: &FullPublication,
    ) -> Option<Arc<ChunkHolder>> {
        let published_holder = publication.holder.upgrade()?;
        let active_holder = self
            .chunks
            .read_sync(&publication.pos, |_, holder| Arc::clone(holder))?;
        if !Arc::ptr_eq(&published_holder, &active_holder)
            || !active_holder.load_level().is_some_and(is_full)
            || !active_holder.is_full_status_initialized()
            || active_holder.published_status() != Some(ChunkStatus::Full)
            || active_holder.try_chunk(ChunkStatus::Full).is_none()
        {
            return None;
        }
        Some(active_holder)
    }

    pub(super) fn readiness_candidates(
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

    pub(super) fn target_ticking_readiness(
        holder: &ChunkHolder,
        level: Option<ChunkTicketLevel>,
        counts: FullNeighborhoodCounts,
    ) -> TickingReadiness {
        if !holder.is_full_status_initialized()
            || holder.published_status() != Some(ChunkStatus::Full)
            || holder.try_chunk(ChunkStatus::Full).is_none()
        {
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

    pub(super) fn apply_readiness_demotions(
        &self,
        candidates: &[TickingReadinessCandidate],
        snapshot_dirty: &mut Vec<ChunkPos>,
    ) -> bool {
        let world = self.world_gen_context.world();
        let mut snapshot_changed = false;
        for candidate in candidates {
            let current = candidate.holder.ticking_readiness_snapshot().readiness();
            if current <= candidate.target {
                continue;
            }
            let Some(previous) = candidate
                .holder
                .transition_ticking_readiness(candidate.target)
            else {
                continue;
            };
            let simulation_level = candidate.holder.simulation_level();
            let membership_changed = Self::ticking_snapshot_membership(previous, simulation_level)
                != Self::ticking_snapshot_membership(candidate.target, simulation_level);
            if membership_changed {
                snapshot_changed = true;
                snapshot_dirty.push(candidate.pos);
            }
            world.update_entity_chunk_visibility(
                candidate.pos,
                candidate.holder.entity_visibility(),
            );
        }
        snapshot_changed
    }

    pub(super) fn apply_final_readiness(
        &self,
        dirty: Vec<(ChunkPos, FullNeighborhoodCounts)>,
        snapshot_dirty: &mut Vec<ChunkPos>,
    ) -> ReadinessReconcileResult {
        if dirty.is_empty() {
            return ReadinessReconcileResult::default();
        }

        let candidates = self.readiness_candidates(&dirty, None);
        let mut result = ReadinessReconcileResult {
            snapshot_changed: self.apply_readiness_demotions(&candidates, snapshot_dirty),
            candidate_count: candidates.len(),
            ..ReadinessReconcileResult::default()
        };
        self.update_pending_readiness(&candidates);

        let world = self.world_gen_context.world();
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
            }

            if current == TickingReadiness::Unready
                && let Err(error) = world.unpack_scheduled_ticks(candidate.pos)
            {
                panic!(
                    "Full chunk scheduled-tick ownership invariant failed during readiness activation: {error:?}"
                );
            }

            let Some(previous) = candidate
                .holder
                .transition_ticking_readiness(candidate.target)
            else {
                continue;
            };
            let simulation_level = candidate.holder.simulation_level();
            let membership_changed = Self::ticking_snapshot_membership(previous, simulation_level)
                != Self::ticking_snapshot_membership(candidate.target, simulation_level);
            if membership_changed {
                result.snapshot_changed = true;
                snapshot_dirty.push(candidate.pos);
            }
            world.update_entity_chunk_visibility(
                candidate.pos,
                candidate.holder.entity_visibility(),
            );
        }

        self.update_pending_readiness(&candidates);
        result
    }

    pub(super) fn update_pending_readiness(&self, candidates: &[TickingReadinessCandidate]) {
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

    pub(super) fn log_postprocessing_failure(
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
        let world = self.world_gen_context.world();
        self.chunks.iter_sync(|pos, holder| {
            if holder
                .transition_ticking_readiness(TickingReadiness::Unready)
                .is_some()
            {
                world.update_entity_chunk_visibility(*pos, holder.entity_visibility());
            }
            true
        });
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
            let contributor = if holder.load_level().is_some_and(is_full)
                && holder.is_full_status_initialized()
                && holder.published_status() == Some(ChunkStatus::Full)
                && holder.try_chunk(ChunkStatus::Full).is_some()
            {
                Some(holder)
            } else {
                None
            };
            rebuilt.reconcile_contributor(*pos, contributor)?;
        }
        let dirty = rebuilt.take_dirty_counts();
        *self.full_neighborhood.lock() = rebuilt;
        let mut activation_holders = active.iter().map(|(_, holder)| holder).collect::<Vec<_>>();
        activation_holders.sort_unstable_by_key(|holder| PackedChunkPos::from(holder.get_pos()));
        self.activate_block_entities(activation_holders);
        // Error-recovery path: callers force a full snapshot rebuild, so the
        // incremental dirty set is irrelevant here.
        Ok(self.apply_final_readiness(dirty, &mut Vec::new()))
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
