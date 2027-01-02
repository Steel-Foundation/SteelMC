use rayon::prelude::*;
use rustc_hash::FxHashMap;

use super::{
    Arc, Chunk, ChunkHolder, ChunkMap, ChunkPos, ChunkStatus, ChunkStorage, ClearedBlockEntities,
    FinalizedBlockEntityUnload, World, instrument, io,
};
use crate::chunk_saver::{PreparedChunkSave, RegionPos, region_file::run_blocking_io};
use crate::save::SaveDurability;

/// Most modified chunks copied for unloading in one live game tick, about 2 ms of work.
/// The rest wait, so a long teleport does not stall the tick.
const MAX_UNLOAD_COPIES_PER_TICK: usize = 256;
/// Higher per-step copy budget for offline/startup pregeneration where no 50 ms tick runs.
pub(super) const MAX_UNLOAD_COPIES_PER_PREGEN_STEP: usize = 2048;
const PARALLEL_UNLOAD_COPY_THRESHOLD: usize = 64;
const PARALLEL_HOLDER_DROP_THRESHOLD: usize = 64;

impl ChunkMap {
    fn copy_dirty_chunk_at(chunk: &Chunk, status: ChunkStatus) -> Option<PreparedChunkSave> {
        if !chunk.take_dirty() {
            return None;
        }
        let copy = ChunkStorage::prepare_chunk_save(chunk, status, true);
        if copy.is_none() {
            chunk.mark_dirty();
        }
        copy
    }

    /// Copies a modified chunk and clears its dirty flag.
    ///
    /// Returns `None` if there is nothing to save, or if the chunk cannot be copied right now
    /// and stays dirty.
    fn copy_dirty_chunk(holder: &ChunkHolder) -> Option<PreparedChunkSave> {
        // StructureStarts is the first persisted status; lower-status chunks hold no durable data.
        let (chunk, status) = holder.try_chunk_with_status(ChunkStatus::StructureStarts)?;
        Self::copy_dirty_chunk_at(chunk, status)
    }

    /// Finishes unloading chunks that nothing uses anymore, using the live-tick copy budget.
    pub(super) fn process_unloads(self: &Arc<Self>) {
        let _ = self.process_unloads_with_limit(MAX_UNLOAD_COPIES_PER_TICK);
    }

    /// Finishes unloading chunks that nothing uses anymore, copying at most `max_copies` dirty
    /// chunks. Returns whether the dirty-copy budget was reached while more dirty chunks remained.
    ///
    /// Modified chunks are snapshotted before leaving `unloading_chunks` and written in the
    /// background. A chunk that loads again before its copy is written is restored from that copy.
    #[instrument(level = "trace", skip(self))]
    pub(super) fn process_unloads_with_limit(self: &Arc<Self>, max_copies: usize) -> bool {
        let world = self.world_gen_context.world();
        self.propagate_queued_light_changes();

        let mut unloaded = Vec::new();
        let mut dirty_candidates = Vec::new();
        let mut more_dirty_remaining = false;
        {
            let light_updates = self.light_updates.lock();
            self.unloading_chunks.retain_sync(|pos, holder| {
                // Without other references, and with the map entry locked, this thread is the
                // holder's only user.
                if light_updates.touches_chunk(*pos) || Arc::strong_count(holder) != 1 {
                    return true;
                }
                if let Some((chunk, _)) = holder.try_chunk_with_status(ChunkStatus::StructureStarts)
                    && chunk.is_dirty()
                {
                    if dirty_candidates.len() == max_copies {
                        more_dirty_remaining = true;
                        return true;
                    }
                    // Keep the holder in `unloading_chunks` until its copy is queued in storage.
                    dirty_candidates.push((*pos, Arc::clone(holder)));
                    return true;
                }
                unloaded.push((*pos, Arc::clone(holder)));
                false
            });
        }

        let prepared_dirty: Vec<(ChunkPos, Arc<ChunkHolder>, Option<PreparedChunkSave>)> =
            if dirty_candidates.len() >= PARALLEL_UNLOAD_COPY_THRESHOLD {
                dirty_candidates
                    .into_par_iter()
                    .map(|(pos, holder)| {
                        let copy = Self::copy_dirty_chunk(&holder);
                        (pos, holder, copy)
                    })
                    .collect()
            } else {
                dirty_candidates
                    .into_iter()
                    .map(|(pos, holder)| {
                        let copy = Self::copy_dirty_chunk(&holder);
                        (pos, holder, copy)
                    })
                    .collect()
            };

        let mut to_write = Vec::with_capacity(prepared_dirty.len());
        for (pos, holder, copy) in prepared_dirty {
            let Some(copy) = copy else {
                continue;
            };
            // Queued before the holder leaves `unloading_chunks`, so a reader always finds one.
            self.storage.queue_save(copy);
            let _ = self.unloading_chunks.remove_sync(&pos);
            to_write.push(pos);
            unloaded.push((pos, holder));
        }

        let mut to_release = Vec::new();
        let mut deferred_drops = Vec::new();
        for (pos, holder) in unloaded {
            if holder.try_chunk(ChunkStatus::Empty).is_some() {
                to_release.push(pos);
            }
            self.finalize_unload(&world, pos, holder, &mut deferred_drops);
        }
        self.spawn_unload_writes(to_write, to_release, deferred_drops);
        more_dirty_remaining
    }

    fn finalize_unload(
        &self,
        world: &Arc<World>,
        pos: ChunkPos,
        holder: Arc<ChunkHolder>,
        deferred_drops: &mut Vec<Arc<ChunkHolder>>,
    ) {
        let cleared = if let Some(full) = holder.try_full_chunk() {
            Self::register_pending_promotion_entities(world, pos, full);
            let mut cleared = full.clear_all_block_entities_staged();
            if cleared.positions.is_empty() && cleared.lifecycle_dispatchers.is_empty() {
                cleared.lifecycle_dispatchers = full.deactivate_block_entities(&holder);
            }
            cleared
        } else if let Some(chunk) = holder.try_chunk(ChunkStatus::Empty) {
            chunk.clear_all_block_entities();
            ClearedBlockEntities::default()
        } else {
            ClearedBlockEntities::default()
        };
        if cleared.positions.is_empty() && cleared.lifecycle_dispatchers.is_empty() {
            deferred_drops.push(holder);
        } else {
            self.finalized_block_entity_unloads
                .lock()
                .push(FinalizedBlockEntityUnload {
                    holder,
                    lifecycle_dispatchers: cleared.lifecycle_dispatchers,
                    positions: cleared.positions,
                });
        }
        world.unregister_full_chunk_ticks(pos);
    }

    /// Writes queued chunks in the background, drops unloaded holders off-tick, and lets
    /// their region files close.
    fn spawn_unload_writes(
        self: &Arc<Self>,
        mut to_write: Vec<ChunkPos>,
        to_release: Vec<ChunkPos>,
        deferred_drops: Vec<Arc<ChunkHolder>>,
    ) {
        let is_disk = matches!(self.storage.as_ref(), ChunkStorage::Disk(_));
        if is_disk {
            to_write.extend(self.storage.take_due_retries());
        } else {
            to_write.clear();
        }
        let has_disk_work = is_disk && (!to_write.is_empty() || !to_release.is_empty());
        if !has_disk_work && deferred_drops.is_empty() {
            return;
        }

        if !has_disk_work {
            let token = self.task_tracker.token();
            self.chunk_runtime.spawn_blocking(move || {
                let _token = token;
                Self::drop_unloaded_holders(deferred_drops);
            });
            return;
        }

        // Partition disk writes and releases by region file so each region's handle stays
        // uncontended while independent regions compress and flush in parallel.
        let mut by_region: FxHashMap<RegionPos, (Vec<ChunkPos>, Vec<ChunkPos>)> =
            FxHashMap::default();
        for pos in to_write {
            by_region
                .entry(RegionPos::from_chunk(pos.0.x, pos.0.y))
                .or_default()
                .0
                .push(pos);
        }
        for pos in to_release {
            by_region
                .entry(RegionPos::from_chunk(pos.0.x, pos.0.y))
                .or_default()
                .1
                .push(pos);
        }

        let mut pending_drops = Some(deferred_drops);
        for (_, (region_writes, region_releases)) in by_region {
            let storage = Arc::clone(&self.storage);
            let token = self.task_tracker.token();
            let drops = pending_drops.take().unwrap_or_default();
            self.chunk_runtime.spawn_blocking(move || {
                let _token = token;
                if !drops.is_empty() {
                    Self::drop_unloaded_holders(drops);
                }
                for pos in region_writes {
                    // Storage logs a failed write and keeps the chunk queued.
                    let _ = storage.write_queued_sync(pos);
                }
                for pos in region_releases {
                    if let Err(error) = storage.release_chunk_sync(pos) {
                        tracing::error!(?pos, "Error releasing chunk: {error}");
                    }
                }
            });
        }
    }

    fn drop_unloaded_holders(deferred_drops: Vec<Arc<ChunkHolder>>) {
        if deferred_drops.len() >= PARALLEL_HOLDER_DROP_THRESHOLD {
            deferred_drops.into_par_iter().for_each(drop);
        } else {
            drop(deferred_drops);
        }
    }

    /// Applies queued light changes and returns whether every chunk can be copied now. Retry on
    /// a later tick if not.
    pub(crate) fn try_ready_for_save_capture(&self) -> bool {
        self.propagate_queued_light_changes();
        self.light_updates.lock().is_idle()
    }

    /// Copies every modified Full chunk into the write queue, for a save while the world ticks.
    ///
    /// Like vanilla, leaves chunks that are still generating for their unload. A live server only
    /// calls this through `Server::try_capture_live_save`, which captures everything together.
    pub(crate) fn queue_modified_full_chunks(&self) -> usize {
        let mut queued = 0;
        for map in [&self.chunks, &self.unloading_chunks] {
            map.iter_sync(|_, holder| {
                // Read the Full capability once so a concurrent worker promoting to Full with
                // staged entities cannot slip between the pending-entity check and the save copy.
                let Some(full) = holder.try_full_chunk() else {
                    return true;
                };
                if full.has_pending_promotion_entities() {
                    return true;
                }
                if let Some(copy) = Self::copy_dirty_chunk_at(full.common(), ChunkStatus::Full) {
                    self.storage.queue_save(copy);
                    queued += 1;
                }
                true
            });
        }
        queued
    }

    fn queue_modified_chunks_for_shutdown(&self) -> usize {
        let mut queued = 0;
        for map in [&self.chunks, &self.unloading_chunks] {
            map.iter_sync(|_, holder| {
                if let Some(copy) = Self::copy_dirty_chunk(holder) {
                    self.storage.queue_save(copy);
                    queued += 1;
                }
                true
            });
        }
        queued
    }

    fn drain_all_pending_promotion_entities(&self) {
        let mut pending = Vec::new();
        for map in [&self.chunks, &self.unloading_chunks] {
            map.iter_sync(|pos, holder| {
                if let Some(full) = holder.try_full_chunk() {
                    let entities = full.take_pending_promotion_entities();
                    if !entities.is_empty() {
                        pending.push((*pos, entities));
                    }
                }
                true
            });
        }
        if pending.is_empty() {
            return;
        }
        let world = self.world_gen_context.world();
        for (pos, entities) in pending {
            world.register_loaded_chunk_entities(pos, ChunkStatus::Full, entities);
        }
    }

    /// Writes all queued chunks and region headers. Handles stay open.
    pub(crate) async fn flush_queued_chunks(&self, durability: SaveDurability) -> io::Result<()> {
        self.storage.flush_all(durability).await
    }

    /// Saves all modified chunks, returning how many there were.
    ///
    /// Only for use while the world neither ticks nor generates; a live save calls
    /// [`Self::queue_modified_full_chunks`] on the tick thread instead.
    #[instrument(level = "info", skip(self), name = "save_all_chunks")]
    pub async fn save_all_chunks(
        self: &Arc<Self>,
        durability: SaveDurability,
    ) -> io::Result<usize> {
        self.flush_queued_light_changes_for_save().await;
        self.drain_all_pending_promotion_entities();

        let map = Arc::clone(self);
        let saved = run_blocking_io(move || Ok(map.queue_modified_chunks_for_shutdown())).await?;

        self.flush_queued_chunks(durability).await?;
        tracing::info!(saved, "Chunk save complete");
        Ok(saved)
    }

    /// Closes all region files. Queued chunks must have been flushed first.
    pub async fn close_storage(&self) -> io::Result<()> {
        self.storage.close_all().await
    }
}
