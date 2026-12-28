use std::collections::BTreeSet;

use rayon::prelude::*;
use tokio::sync::oneshot;

use steel_utils::ChunkPos;
use steel_utils::locks::{AsyncNotify, SyncMutex};

use super::{
    Arc, Chunk, ChunkHolder, ChunkMap, ChunkSaveDependency, ChunkStatus, ChunkStorage,
    ClearedBlockEntities, FinalizedBlockEntityUnload, instrument, io,
};
use crate::chunk_saver::PreparedChunkSave;
use crate::save::SaveDurability;
use crate::world::World;

#[derive(Default)]
struct InFlightUnloadSavesState {
    next_id: u64,
    active: BTreeSet<u64>,
}

/// Coordinates unload-triggered chunk saves with concurrent `/save-all` calls.
///
/// Each unload save batch acquires an `Arc<UnloadSaveBatch>` and clones it into any async
/// fallback `save_chunk` task before dropping the batch handle, so a batch stays active until
/// every write it spawned finishes or unwinds.
#[derive(Default)]
pub(super) struct InFlightUnloadSaves {
    state: SyncMutex<InFlightUnloadSavesState>,
    changed: AsyncNotify,
}

pub(super) struct UnloadSaveBatch {
    id: u64,
    tracker: Arc<InFlightUnloadSaves>,
}

impl Drop for UnloadSaveBatch {
    fn drop(&mut self) {
        self.tracker.state.lock().active.remove(&self.id);
        self.tracker.changed.notify_waiters();
    }
}

impl InFlightUnloadSaves {
    pub(super) fn begin(self: &Arc<Self>) -> Arc<UnloadSaveBatch> {
        let mut state = self.state.lock();
        let id = state.next_id;
        state.next_id += 1;
        state.active.insert(id);
        Arc::new(UnloadSaveBatch {
            id,
            tracker: Arc::clone(self),
        })
    }

    pub(super) fn current_cutoff(&self) -> u64 {
        self.state.lock().next_id
    }

    pub(super) async fn wait_before(&self, cutoff: u64) {
        self.changed
            .wait_for(|| {
                self.state
                    .lock()
                    .active
                    .first()
                    .is_none_or(|&oldest| oldest >= cutoff)
            })
            .await;
    }
}

enum SaveSnapshot {
    Prepared(Box<PreparedChunkSave>),
    Clean,
    Unavailable,
}

const PARALLEL_HOLDER_DROP_THRESHOLD: usize = 64;

enum ChunkSaveOutcome {
    Saved,
    Failed,
    Skipped,
}

impl ChunkMap {
    /// Builds a persistent snapshot from `holder`, clearing and restoring the dirty flag as needed.
    ///
    /// When `guard_unloading` is true, coordinates with `ChunkHolder::try_begin_save_preparation`
    /// so a concurrent unload revival discards any in-flight snapshot.
    fn prepare_chunk_save_snapshot(
        holder: &Arc<ChunkHolder>,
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

        let dirty = chunk.take_dirty();
        let prepared = if dirty {
            ChunkStorage::prepare_chunk_save(chunk, status, true)
        } else {
            None
        };

        let prepared = match save_preparation {
            Some(guard) => guard.finish(prepared).flatten(),
            None => prepared,
        };

        if let Some(prepared) = prepared {
            SaveSnapshot::Prepared(Box::new(prepared))
        } else if dirty {
            chunk.mark_dirty();
            SaveSnapshot::Unavailable
        } else {
            SaveSnapshot::Clean
        }
    }

    fn finish_chunk_save_result(holder: &ChunkHolder, result: io::Result<()>) -> bool {
        match result {
            Ok(()) => true,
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
            Self::prepare_chunk_save_snapshot(chunk_holder, true)
        };

        if let SaveSnapshot::Prepared(prepared) = snapshot {
            let result = self.storage.save_chunk_data_sync(*prepared);
            Self::finish_chunk_save_result(chunk_holder, result);
        }
        true
    }

    async fn prepare_chunk_save_on_pool(
        self: &Arc<Self>,
        chunk_holder: &Arc<ChunkHolder>,
    ) -> Option<PreparedChunkSave> {
        let (sender, receiver) = oneshot::channel();
        let holder = Arc::clone(chunk_holder);
        self.chunk_encoding_pool.spawn(move || {
            let chunk_pos = holder.get_pos();
            let prepared = match Self::prepare_chunk_save_snapshot(&holder, true) {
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
    #[instrument(level = "trace", skip(self, chunk_holder, _save_dependency, _unload_batch, world), fields(chunk = ?chunk_holder.get_pos()))]
    async fn save_chunk(
        self: &Arc<Self>,
        chunk_holder: &Arc<ChunkHolder>,
        _save_dependency: ChunkSaveDependency,
        _unload_batch: Arc<UnloadSaveBatch>,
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
            self.prepare_chunk_save_on_pool(chunk_holder).await
        };

        if let Some(prepared) = prepared {
            let result = self
                .storage
                .save_chunk_data(prepared, self.chunk_encoding_pool.as_ref())
                .await;
            Self::finish_chunk_save_result(chunk_holder, result);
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

        // Begin the batch before claiming holders so a concurrent `save_all_chunks` cutoff
        // always covers any chunk this batch takes.
        let unload_batch = self.in_flight_unload_saves.begin();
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

                if is_dirty {
                    dirty_batch.push(holder.add_save_dependency());
                    return true;
                }

                let has_chunk = holder.try_chunk(ChunkStatus::Empty).is_some();
                finalized.push((*pos, Arc::clone(holder), has_chunk));
                false
            });
        }

        if dirty_batch.is_empty() {
            drop(unload_batch);
        } else {
            let map_clone = Arc::clone(self);
            let save_world = Arc::clone(&world);
            let token = self.task_tracker.token();
            self.chunk_encoding_pool.spawn(move || {
                let _token = token;
                let unload_batch = unload_batch;
                dirty_batch.into_par_iter().for_each(|save_dependency| {
                    let holder_clone = Arc::clone(save_dependency.holder());
                    if !map_clone.try_save_chunk_sync(&holder_clone, &save_world) {
                        let fallback_map = Arc::clone(&map_clone);
                        let fallback_world = Arc::clone(&save_world);
                        let fallback_batch = Arc::clone(&unload_batch);
                        map_clone.task_tracker.spawn_on(
                            async move {
                                fallback_map
                                    .save_chunk(
                                        &holder_clone,
                                        save_dependency,
                                        fallback_batch,
                                        fallback_world,
                                    )
                                    .await;
                            },
                            map_clone.chunk_runtime.handle(),
                        );
                    }
                });
            });
        }

        self.finalize_unloaded_holders(&world, finalized);
    }

    fn finalize_unloaded_holders(
        self: &Arc<Self>,
        world: &World,
        finalized: Vec<(ChunkPos, Arc<ChunkHolder>, bool)>,
    ) {
        let mut to_release = Vec::new();
        let mut deferred_drops = Vec::new();
        for (pos, holder, has_chunk) in finalized {
            let mut cleared = if let Some(full) = holder.try_full_chunk() {
                full.clear_all_block_entities_staged()
            } else if let Some(chunk) = holder.try_chunk(ChunkStatus::Empty) {
                chunk.clear_all_block_entities();
                ClearedBlockEntities::default()
            } else {
                ClearedBlockEntities::default()
            };
            if cleared.positions.is_empty() && cleared.lifecycle_dispatchers.is_empty() {
                let pending = holder
                    .try_full_chunk()
                    .map_or_default(|full| full.deactivate_block_entities(&holder));
                if pending.is_empty() {
                    deferred_drops.push(holder);
                } else {
                    cleared.lifecycle_dispatchers = pending;
                    self.finalized_block_entity_unloads
                        .lock()
                        .push(FinalizedBlockEntityUnload {
                            holder,
                            lifecycle_dispatchers: cleared.lifecycle_dispatchers,
                            positions: cleared.positions,
                        });
                }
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
            if has_chunk {
                to_release.push(pos);
            }
        }

        let release_disk =
            !to_release.is_empty() && matches!(self.storage.as_ref(), ChunkStorage::Disk(_));
        if release_disk || !deferred_drops.is_empty() {
            let map_clone = Arc::clone(self);
            let token = self.task_tracker.token();
            self.chunk_encoding_pool.spawn(move || {
                let _token = token;
                if deferred_drops.len() >= PARALLEL_HOLDER_DROP_THRESHOLD {
                    deferred_drops.into_par_iter().for_each(drop);
                } else {
                    drop(deferred_drops);
                }
                if release_disk {
                    for pos in to_release {
                        if let Err(e) = map_clone.storage.release_chunk_sync(pos) {
                            tracing::error!(?pos, "Error releasing chunk: {e}");
                        }
                    }
                }
            });
        }
    }

    fn save_holder_sync(
        &self,
        holder: &Arc<ChunkHolder>,
        guard_unloading: bool,
    ) -> ChunkSaveOutcome {
        match Self::prepare_chunk_save_snapshot(holder, guard_unloading) {
            SaveSnapshot::Prepared(prepared) => {
                let _save_dependency = holder.add_save_dependency();
                let result = self.storage.save_chunk_data_sync(*prepared);
                if Self::finish_chunk_save_result(holder, result) {
                    ChunkSaveOutcome::Saved
                } else {
                    ChunkSaveOutcome::Failed
                }
            }
            SaveSnapshot::Clean | SaveSnapshot::Unavailable => ChunkSaveOutcome::Skipped,
        }
    }

    /// Saves all dirty active and unloading chunks and writes open region headers.
    ///
    /// Keeps region handles open so this is safe for both live `/save-all` and shutdown.
    ///
    /// Returns the number of chunks saved.
    #[instrument(level = "info", skip(self), name = "save_all_chunks")]
    pub async fn save_all_chunks(
        self: &Arc<Self>,
        durability: SaveDurability,
    ) -> io::Result<usize> {
        let world = self.world_gen_context.world();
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
        // Holding `all_chunks` pins every holder's `Arc::strong_count >= 2`, so no new
        // `process_unloads` batch can claim them. Draining older unload batches first ensures
        // any write that already cleared a holder's dirty flag has either landed on disk or
        // re-marked the holder dirty for retry below.
        let unload_cutoff = self.in_flight_unload_saves.current_cutoff();
        self.in_flight_unload_saves.wait_before(unload_cutoff).await;

        // Taken only after the drain: a batch falling back to `save_chunk` needs this barrier,
        // and cannot share it while loot is waiting.
        let lifecycle = Arc::clone(&world.loot_lifecycle.read());
        let barrier = lifecycle.save_barrier().await;

        self.flush_queued_light_changes_for_save().await;

        let total_checked = all_chunks.len();

        tracing::info!(chunk_count = total_checked, ?durability, "Saving chunks");

        let (sender, receiver) = oneshot::channel();
        let map_for_save = Arc::clone(self);
        self.chunk_encoding_pool.spawn(move || {
            let (saved_count, failed_count) = all_chunks
                .par_iter()
                .map(
                    |holder| match map_for_save.save_holder_sync(holder, false) {
                        ChunkSaveOutcome::Saved => (1, 0),
                        ChunkSaveOutcome::Failed => (0, 1),
                        ChunkSaveOutcome::Skipped => (0, 0),
                    },
                )
                .reduce(|| (0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
            let _ = sender.send((saved_count, failed_count));
        });

        let (saved_count, failed_count) = receiver
            .await
            .map_err(|_| io::Error::other("chunk save task ended unexpectedly"))?;

        drop(barrier);
        self.storage.flush_all(durability).await?;

        if failed_count > 0 {
            return Err(io::Error::other(format!(
                "failed to save {failed_count} chunk(s)"
            )));
        }

        tracing::info!(saved_count, total_checked, "Chunk save complete");

        Ok(saved_count)
    }

    /// Flushes and closes all underlying chunk region handles.
    pub async fn close_storage(&self) -> io::Result<()> {
        self.storage.close_all().await
    }
}
