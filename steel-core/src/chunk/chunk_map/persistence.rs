use rayon::prelude::*;
use tokio::sync::oneshot;

use super::{
    Arc, Chunk, ChunkHolder, ChunkMap, ChunkPos, ChunkStatus, ChunkStorage, ClearedBlockEntities,
    FinalizedBlockEntityUnload, World, instrument, io,
};
use crate::chunk_saver::PreparedChunkSave;
use crate::save::SaveDurability;

/// Most modified chunks copied for unloading in one tick, about 2 ms of work. The rest wait,
/// so a long teleport does not stall the tick.
const MAX_UNLOAD_COPIES_PER_TICK: usize = 256;

impl ChunkMap {
    /// Copies a modified chunk and clears its dirty flag.
    ///
    /// Returns `None` if there is nothing to save, or if the chunk cannot be copied right now
    /// and stays dirty.
    fn copy_dirty_chunk(holder: &ChunkHolder) -> Option<PreparedChunkSave> {
        // StructureStarts is the first persisted status; lower-status chunks hold no durable data.
        let chunk = holder.try_chunk(ChunkStatus::StructureStarts)?;
        let status = holder.published_status()?;
        if !chunk.take_dirty() {
            return None;
        }
        let copy = ChunkStorage::prepare_chunk_save(chunk, status, true);
        if copy.is_none() {
            chunk.mark_dirty();
        }
        copy
    }

    /// Finishes unloading chunks that nothing uses anymore.
    ///
    /// Modified chunks are copied here on the tick thread and written in the background. A chunk
    /// that loads again before its copy is written is restored from that copy.
    #[instrument(level = "trace", skip(self))]
    pub(super) fn process_unloads(self: &Arc<Self>) {
        let world = self.world_gen_context.world();
        self.propagate_queued_light_changes();

        // Taking a holder out of the map while nothing else references it makes this thread its
        // only user.
        let mut unloaded = Vec::new();
        let mut dirty_count = 0;
        {
            let light_updates = self.light_updates.lock();
            self.unloading_chunks.retain_sync(|pos, holder| {
                if light_updates.touches_chunk(*pos) || Arc::strong_count(holder) != 1 {
                    return true;
                }
                let is_dirty = holder
                    .try_chunk(ChunkStatus::StructureStarts)
                    .is_some_and(Chunk::is_dirty);
                if is_dirty {
                    if dirty_count == MAX_UNLOAD_COPIES_PER_TICK {
                        return true;
                    }
                    dirty_count += 1;
                }
                unloaded.push((*pos, Arc::clone(holder), is_dirty));
                false
            });
        }

        let mut to_write = Vec::new();
        let mut to_release = Vec::new();
        for (pos, holder, is_dirty) in unloaded {
            if is_dirty {
                let Some(copy) = Self::copy_dirty_chunk(&holder) else {
                    let _ = self.unloading_chunks.insert_sync(pos, holder);
                    continue;
                };
                self.storage.queue_save(copy);
                to_write.push(pos);
            }
            if holder.try_chunk(ChunkStatus::Empty).is_some() {
                to_release.push(pos);
            }
            self.finalize_unload(&world, pos, holder);
        }
        self.spawn_unload_writes(to_write, to_release);
    }

    fn finalize_unload(&self, world: &World, pos: ChunkPos, holder: Arc<ChunkHolder>) {
        let cleared = if let Some(full) = holder.try_full_chunk() {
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
        if to_release.is_empty() || !matches!(self.storage.as_ref(), ChunkStorage::Disk(_)) {
            return;
        }
        to_write.extend(self.storage.take_failed_writes());

        let storage = Arc::clone(&self.storage);
        let token = self.task_tracker.token();
        self.chunk_encoding_pool.spawn(move || {
            let _token = token;
            to_write.into_par_iter().for_each(|pos| {
                // Storage logs a failed write and keeps the chunk queued.
                let _ = storage.write_queued_sync(pos);
            });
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

    /// Copies every modified chunk into the write queue, blocking until all are copied.
    ///
    /// For a live save, call this on the tick that also captures players and entities, right
    /// after [`Self::try_ready_for_save_capture`] returned `true`. Otherwise an item moved in
    /// between is saved in both places or in neither.
    pub(crate) fn queue_modified_chunks(&self) -> usize {
        let mut holders = Vec::new();
        for map in [&self.chunks, &self.unloading_chunks] {
            map.iter_sync(|_, holder| {
                holders.push(Arc::clone(holder));
                true
            });
        }
        self.chunk_encoding_pool.install(|| {
            holders
                .into_par_iter()
                .filter_map(|holder| Self::copy_dirty_chunk(&holder))
                .map(|copy| self.storage.queue_save(copy))
                .count()
        })
    }

    /// Writes all queued chunks and region headers. Handles stay open.
    pub(crate) async fn flush_queued_chunks(&self, durability: SaveDurability) -> io::Result<()> {
        self.storage
            .flush_all(durability, &self.chunk_encoding_pool)
            .await
    }

    /// Saves all modified chunks, returning how many there were.
    ///
    /// Only for use while the world is not ticking; a live save calls
    /// [`Self::queue_modified_chunks`] on the tick thread instead.
    #[instrument(level = "info", skip(self), name = "save_all_chunks")]
    pub async fn save_all_chunks(
        self: &Arc<Self>,
        durability: SaveDurability,
    ) -> io::Result<usize> {
        self.flush_queued_light_changes_for_save().await;

        let (sender, receiver) = oneshot::channel();
        let map = Arc::clone(self);
        self.chunk_encoding_pool.spawn(move || {
            let _ = sender.send(map.queue_modified_chunks());
        });
        let saved = receiver
            .await
            .map_err(|_| io::Error::other("chunk copy task ended unexpectedly"))?;

        self.flush_queued_chunks(durability).await?;
        tracing::info!(saved, "Chunk save complete");
        Ok(saved)
    }

    /// Closes all region files. Queued chunks must have been flushed first.
    pub async fn close_storage(&self) -> io::Result<()> {
        self.storage.close_all().await
    }
}
