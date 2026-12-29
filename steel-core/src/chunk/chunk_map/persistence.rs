use super::{
    Arc, Chunk, ChunkHolder, ChunkMap, ChunkPos, ChunkStatus, ChunkStorage, ClearedBlockEntities,
    FinalizedBlockEntityUnload, World, instrument, io,
};
use crate::chunk_saver::{PreparedChunkSave, region_file::run_blocking_io};
use crate::save::SaveDurability;

/// Most modified chunks copied for unloading in one tick, about 2 ms of work. The rest wait,
/// so a long teleport does not stall the tick.
const MAX_UNLOAD_COPIES_PER_TICK: usize = 256;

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
        let chunk = holder.try_chunk(ChunkStatus::StructureStarts)?;
        let status = holder.published_status()?;
        Self::copy_dirty_chunk_at(chunk, status)
    }

    /// Finishes unloading chunks that nothing uses anymore.
    ///
    /// Modified chunks are copied here on the tick thread and written in the background. A chunk
    /// that loads again before its copy is written is restored from that copy.
    #[instrument(level = "trace", skip(self))]
    pub(super) fn process_unloads(self: &Arc<Self>) {
        let world = self.world_gen_context.world();
        self.propagate_queued_light_changes();

        let mut unloaded = Vec::new();
        let mut to_write = Vec::new();
        {
            let light_updates = self.light_updates.lock();
            self.unloading_chunks.retain_sync(|pos, holder| {
                // Without other references, and with the map entry locked, this thread is the
                // holder's only user.
                if light_updates.touches_chunk(*pos) || Arc::strong_count(holder) != 1 {
                    return true;
                }
                let is_dirty = holder
                    .try_chunk(ChunkStatus::StructureStarts)
                    .is_some_and(Chunk::is_dirty);
                if is_dirty {
                    if to_write.len() == MAX_UNLOAD_COPIES_PER_TICK {
                        return true;
                    }
                    let Some(copy) = Self::copy_dirty_chunk(holder) else {
                        return true;
                    };
                    // Queued before the holder leaves the map, so a reader always finds one.
                    self.storage.queue_save(copy);
                    to_write.push(*pos);
                }
                unloaded.push((*pos, Arc::clone(holder)));
                false
            });
        }

        let mut to_release = Vec::new();
        for (pos, holder) in unloaded {
            if holder.try_chunk(ChunkStatus::Empty).is_some() {
                to_release.push(pos);
            }
            self.finalize_unload(&world, pos, holder);
        }
        self.spawn_unload_writes(to_write, to_release);
    }

    fn finalize_unload(&self, world: &Arc<World>, pos: ChunkPos, holder: Arc<ChunkHolder>) {
        let cleared = if let Some(full) = holder.try_full_chunk() {
            Self::register_pending_promotion_entities(world, pos, full);
            full.clear_all_block_entities_staged()
        } else if let Some(chunk) = holder.try_chunk(ChunkStatus::Empty) {
            chunk.clear_all_block_entities();
            ClearedBlockEntities::default()
        } else {
            ClearedBlockEntities::default()
        };
        self.finalized_block_entity_unloads
            .lock()
            .push(FinalizedBlockEntityUnload {
                holder,
                lifecycle_dispatchers: cleared.lifecycle_dispatchers,
                positions: cleared.positions,
            });
        world.unregister_full_chunk_ticks(pos);
    }

    /// Writes queued chunks in the background, then lets their region files close.
    fn spawn_unload_writes(
        self: &Arc<Self>,
        mut to_write: Vec<ChunkPos>,
        to_release: Vec<ChunkPos>,
    ) {
        if !matches!(self.storage.as_ref(), ChunkStorage::Disk(_)) {
            return;
        }
        to_write.extend(self.storage.take_due_retries());
        if to_write.is_empty() && to_release.is_empty() {
            return;
        }

        let storage = Arc::clone(&self.storage);
        let token = self.task_tracker.token();
        self.chunk_runtime.spawn_blocking(move || {
            let _token = token;
            for pos in to_write {
                // Storage logs a failed write and keeps the chunk queued.
                let _ = storage.write_queued_sync(pos);
            }
            for pos in to_release {
                if let Err(error) = storage.release_chunk_sync(pos) {
                    tracing::error!(?pos, "Error releasing chunk: {error}");
                }
            }
        });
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
