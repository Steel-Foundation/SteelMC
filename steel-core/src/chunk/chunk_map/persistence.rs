use rayon::prelude::*;
use tokio::sync::oneshot;

use super::{
    Arc, Chunk, ChunkHolder, ChunkMap, ChunkPos, ChunkSaveDependency, ChunkStatus, ChunkStorage,
    ClearedBlockEntities, FinalizedBlockEntityUnload, FxHashSet, instrument, io, mem,
};
use crate::chunk_saver::PreparedChunkSave;
use crate::world::World;

enum SaveSnapshot {
    Prepared(Box<PreparedChunkSave>),
    Clean,
    Unavailable,
}

impl ChunkMap {
    /// Builds a persistent snapshot from `holder`, clearing and restoring the dirty flag as needed.
    ///
    /// When `guard_unloading` is true, coordinates with `ChunkHolder::try_begin_save_preparation`
    /// so a concurrent unload revival discards any in-flight snapshot.
    fn prepare_chunk_save_snapshot(
        holder: &Arc<ChunkHolder>,
        world: &World,
        guard_unloading: bool,
    ) -> SaveSnapshot {
        let save_preparation = if guard_unloading {
            let Some(guard) = holder.try_begin_save_preparation() else {
                return SaveSnapshot::Unavailable;
            };
            Some(guard)
        } else {
            None
        };

        // StructureStarts is the first persisted status; lower-status chunks hold no durable data.
        let Some(chunk) = holder.try_chunk(ChunkStatus::StructureStarts) else {
            return SaveSnapshot::Unavailable;
        };
        let Some(status) = holder.published_status() else {
            return SaveSnapshot::Unavailable;
        };

        let chunk_pos = holder.get_pos();
        let runtime_entities = world
            .entity_manager()
            .get_saveable_entities_for_chunk(chunk_pos);
        let force = world.entity_manager().has_save_pending_for_chunk(chunk_pos);
        let dirty = chunk.take_dirty();
        let prepared = if dirty || force {
            ChunkStorage::prepare_chunk_save(chunk, status, &runtime_entities, true)
        } else {
            None
        };

        let prepared = match save_preparation {
            Some(guard) => guard.finish(prepared).flatten(),
            None => prepared,
        };

        if let Some(prepared) = prepared {
            SaveSnapshot::Prepared(Box::new(prepared))
        } else if dirty || force {
            if dirty {
                chunk.mark_dirty();
            }
            SaveSnapshot::Unavailable
        } else {
            SaveSnapshot::Clean
        }
    }

    fn finish_chunk_save_result(
        holder: &ChunkHolder,
        world: &World,
        handled_runtime_entity_ids: &[i32],
        result: io::Result<()>,
    ) -> bool {
        match result {
            Ok(()) => {
                world
                    .entity_manager()
                    .on_chunk_saved(holder.get_pos(), handled_runtime_entity_ids);
                true
            }
            Err(error) => {
                tracing::error!(chunk = ?holder.get_pos(), "Failed to save chunk: {error}");
                Self::mark_chunk_dirty_for_save_retry(holder);
                false
            }
        }
    }

    fn try_save_chunk_sync(&self, chunk_holder: &Arc<ChunkHolder>, world: &World) -> bool {
        let chunk_pos = chunk_holder.get_pos();
        let snapshot = {
            let lifecycle = Arc::clone(&world.loot_lifecycle.read());
            let Some(_barrier) = lifecycle.try_save_barrier() else {
                return false;
            };
            if self.light_updates.lock().touches_chunk(chunk_pos) {
                return false;
            }
            Self::prepare_chunk_save_snapshot(chunk_holder, world, true)
        };

        if let SaveSnapshot::Prepared(mut prepared) = snapshot {
            let handled_runtime_entity_ids = mem::take(&mut prepared.handled_runtime_entity_ids);
            let result = self.storage.save_chunk_data_sync(*prepared);
            Self::finish_chunk_save_result(
                chunk_holder,
                world,
                &handled_runtime_entity_ids,
                result,
            );
        }
        true
    }

    async fn prepare_chunk_save_on_pool(
        self: &Arc<Self>,
        chunk_holder: &Arc<ChunkHolder>,
        world: &Arc<World>,
    ) -> Option<PreparedChunkSave> {
        let (sender, receiver) = oneshot::channel();
        let world = Arc::clone(world);
        let holder = Arc::clone(chunk_holder);
        self.chunk_encoding_pool.spawn(move || {
            let chunk_pos = holder.get_pos();
            let prepared = match Self::prepare_chunk_save_snapshot(&holder, &world, true) {
                SaveSnapshot::Prepared(prepared) => Some(*prepared),
                SaveSnapshot::Clean | SaveSnapshot::Unavailable => None,
            };

            if let Err(unsent) = sender.send(prepared) {
                if unsent.is_some() {
                    Self::mark_chunk_dirty_for_save_retry(&holder);
                }
                tracing::trace!(
                    chunk = ?chunk_pos,
                    "Discarding prepared chunk after its save task was canceled"
                );
            }
        });

        if let Ok(prepared) = receiver.await {
            prepared
        } else {
            Self::mark_chunk_dirty_for_save_retry(chunk_holder);
            tracing::error!(
                chunk = ?chunk_holder.get_pos(),
                "Chunk save preparation task ended without returning a result"
            );
            None
        }
    }

    /// Saves a chunk to disk without removing it from `unloading_chunks`.
    #[instrument(level = "trace", skip(self, chunk_holder, _save_dependency, world), fields(chunk = ?chunk_holder.get_pos()))]
    async fn save_chunk(
        self: &Arc<Self>,
        chunk_holder: &Arc<ChunkHolder>,
        _save_dependency: ChunkSaveDependency,
        world: Arc<World>,
    ) {
        let chunk_pos = chunk_holder.get_pos();
        let prepared = {
            let lifecycle = Arc::clone(&world.loot_lifecycle.read());
            let _barrier = lifecycle.save_barrier().await;
            self.flush_queued_light_changes_touching_chunk_for_save(chunk_pos)
                .await;

            // Snapshot locking and persistence conversion run on the shared chunk encoding
            // pool so Tokio workers never block, and the loot barrier drops once the snapshot
            // is immutable.
            self.prepare_chunk_save_on_pool(chunk_holder, &world).await
        };

        if let Some(mut prepared) = prepared {
            let handled_runtime_entity_ids = mem::take(&mut prepared.handled_runtime_entity_ids);
            let result = self
                .storage
                .save_chunk_data(prepared, self.chunk_encoding_pool.as_ref())
                .await;
            Self::finish_chunk_save_result(
                chunk_holder,
                &world,
                &handled_runtime_entity_ids,
                result,
            );
        }
    }

    pub(super) fn mark_chunk_dirty_for_save_retry(chunk_holder: &ChunkHolder) {
        let Some(chunk) = chunk_holder.try_chunk(ChunkStatus::StructureStarts) else {
            return;
        };
        chunk.mark_dirty();
    }

    /// Processes chunks pending unload.
    ///
    /// For each unloading holder with `strong_count == 1`:
    /// - Dirty chunks are batched onto `chunk_encoding_pool` for parallel sync save
    ///   (falling back to async `save_chunk` if a loot barrier or queued light update blocks).
    /// - Clean chunks finalize block entities, release storage, and leave `unloading_chunks`.
    #[instrument(level = "trace", skip(self))]
    pub(super) fn process_unloads(self: &Arc<Self>) {
        let world = self.world_gen_context.world();
        self.propagate_queued_light_changes();
        let lifecycle = Arc::clone(&world.loot_lifecycle.read());
        let Some(_barrier) = lifecycle.try_save_barrier() else {
            return;
        };

        let mut dirty_batch = Vec::new();
        let mut finalized = Vec::new();
        {
            let light_updates = self.light_updates.lock();
            self.unloading_chunks.retain_sync(|pos, holder| {
                if light_updates.touches_chunk(*pos) {
                    return true;
                }

                if Arc::strong_count(holder) != 1 {
                    return true;
                }

                let is_dirty = holder
                    .try_chunk(ChunkStatus::StructureStarts)
                    .is_some_and(Chunk::is_dirty);
                let has_save_pending_entities =
                    world.entity_manager().has_save_pending_for_chunk(*pos);

                if is_dirty || has_save_pending_entities {
                    dirty_batch.push(holder.add_save_dependency());
                    return true;
                }

                let has_chunk = holder.try_chunk(ChunkStatus::Empty).is_some();
                finalized.push((*pos, Arc::clone(holder), has_chunk));
                false
            });
        }

        if !dirty_batch.is_empty() {
            let map_clone = Arc::clone(self);
            let save_world = Arc::clone(&world);
            let token = self.task_tracker.token();
            self.chunk_encoding_pool.spawn(move || {
                let _token = token;
                dirty_batch.into_par_iter().for_each(|save_dependency| {
                    let holder_clone = Arc::clone(save_dependency.holder());
                    if !map_clone.try_save_chunk_sync(&holder_clone, &save_world) {
                        let fallback_map = Arc::clone(&map_clone);
                        let fallback_world = Arc::clone(&save_world);
                        map_clone.task_tracker.spawn_on(
                            async move {
                                fallback_map
                                    .save_chunk(&holder_clone, save_dependency, fallback_world)
                                    .await;
                            },
                            map_clone.chunk_runtime.handle(),
                        );
                    }
                });
            });
        }

        let mut to_release = Vec::new();
        for (pos, holder, has_chunk) in finalized {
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
                    holder: Arc::clone(&holder),
                    lifecycle_dispatchers: cleared.lifecycle_dispatchers,
                    positions: cleared.positions,
                });

            world.unregister_full_chunk_ticks(pos);
            world.on_entity_chunk_unload_finalized(pos);
            if has_chunk {
                to_release.push(pos);
            }
        }

        if !to_release.is_empty() && matches!(self.storage.as_ref(), ChunkStorage::Disk(_)) {
            let map_clone = Arc::clone(self);
            let token = self.task_tracker.token();
            self.chunk_encoding_pool.spawn(move || {
                let _token = token;
                for pos in to_release {
                    if let Err(e) = map_clone.storage.release_chunk_sync(pos) {
                        tracing::error!(?pos, "Error releasing chunk: {e}");
                    }
                }
            });
        }
    }

    fn save_holder_for_shutdown(
        &self,
        holder: &Arc<ChunkHolder>,
        world: &World,
    ) -> (Option<ChunkPos>, bool) {
        let chunk_pos = holder.get_pos();
        match Self::prepare_chunk_save_snapshot(holder, world, false) {
            SaveSnapshot::Prepared(mut prepared) => {
                let handled_runtime_entity_ids =
                    mem::take(&mut prepared.handled_runtime_entity_ids);
                let _save_dependency = holder.add_save_dependency();
                let result = self.storage.save_chunk_data_sync(*prepared);
                if Self::finish_chunk_save_result(
                    holder,
                    world,
                    &handled_runtime_entity_ids,
                    result,
                ) {
                    (Some(chunk_pos), true)
                } else {
                    (None, false)
                }
            }
            SaveSnapshot::Clean => (Some(chunk_pos), false),
            SaveSnapshot::Unavailable => (None, false),
        }
    }

    /// Saves all dirty active and unloading chunks to disk and closes region handles.
    ///
    /// The save barrier does not exclude unload saves that are already running, so callers
    /// must drain `task_tracker` first or an older snapshot could overwrite a newer one.
    ///
    /// Returns the number of chunks saved.
    #[instrument(level = "info", skip(self), name = "save_all_chunks")]
    pub async fn save_all_chunks(self: &Arc<Self>) -> io::Result<usize> {
        let world = self.world_gen_context.world();
        let lifecycle = Arc::clone(&world.loot_lifecycle.read());
        let _barrier = lifecycle.save_barrier().await;

        self.flush_queued_light_changes_for_save().await;

        let all_chunks: Vec<Arc<ChunkHolder>> = {
            let mut seen = rustc_hash::FxHashSet::default();
            let mut chunks = Vec::new();
            self.chunks.iter_sync(|&pos, holder| {
                if seen.insert(pos) {
                    chunks.push(Arc::clone(holder));
                }
                true
            });
            self.unloading_chunks.iter_sync(|&pos, holder| {
                if seen.insert(pos) {
                    chunks.push(Arc::clone(holder));
                }
                true
            });
            chunks
        };
        let total_checked = all_chunks.len();

        tracing::info!(chunk_count = total_checked, "Saving chunks");

        let (sender, receiver) = oneshot::channel();
        let map_for_save = Arc::clone(self);
        let world_for_save = Arc::clone(&world);
        self.chunk_encoding_pool.spawn(move || {
            let results: Vec<(Option<ChunkPos>, bool)> = all_chunks
                .par_iter()
                .map(|holder| map_for_save.save_holder_for_shutdown(holder, &world_for_save))
                .collect();
            let _ = sender.send(results);
        });

        let results = receiver
            .await
            .map_err(|_| io::Error::other("shutdown chunk save task ended unexpectedly"))?;

        let mut saved_count = 0usize;
        let mut covered_chunk_positions = Vec::with_capacity(results.len());
        for (covered, saved) in results {
            if let Some(pos) = covered {
                covered_chunk_positions.push(pos);
            }
            saved_count += usize::from(saved);
        }

        let unsaved_entities = world
            .entity_manager()
            .saveable_entities_outside_chunks(&covered_chunk_positions);
        if !unsaved_entities.is_empty() {
            let chunk_count = unsaved_entities
                .iter()
                .map(|entity| entity.chunk)
                .collect::<FxHashSet<_>>()
                .len();
            let sample = unsaved_entities
                .iter()
                .take(16)
                .map(|entity| format!("{}:{}@{:?}", entity.entity_id, entity.uuid, entity.chunk))
                .collect::<Vec<_>>()
                .join(", ");
            tracing::warn!(
                entity_count = unsaved_entities.len(),
                chunk_count,
                sample = %sample,
                "Saveable runtime entities remain in chunks without save holders after chunk save"
            );
        }

        if let Err(e) = self.storage.close_all().await {
            tracing::error!("Failed to close region files: {e}");
        }

        tracing::info!(saved_count, total_checked, "Chunk save complete");

        Ok(saved_count)
    }
}
