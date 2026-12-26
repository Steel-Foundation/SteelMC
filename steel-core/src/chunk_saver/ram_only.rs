use std::{io, sync::Weak};

use rustc_hash::FxHashMap;

use steel_utils::{ChunkPos, locks::SyncRwLock};

use super::{ChunkStorage, ChunkStructureInfo, LoadedChunk, PreparedChunkSave};
use crate::world::World;

/// In-memory chunk storage for tests and ephemeral worlds.
pub struct RamOnlyStorage {
    saved_chunks: SyncRwLock<FxHashMap<ChunkPos, PreparedChunkSave>>,
}

impl RamOnlyStorage {
    pub(super) fn read_structure_info(&self, pos: ChunkPos) -> Option<ChunkStructureInfo> {
        self.saved_chunks
            .read()
            .get(&pos)
            .and_then(|saved| ChunkStructureInfo::from_persistent(&saved.persistent, saved.status))
    }

    /// Creates an empty in-memory chunk store.
    #[must_use]
    pub fn empty_world() -> Self {
        Self {
            saved_chunks: SyncRwLock::new(FxHashMap::default()),
        }
    }

    /// Loads a chunk synchronously from RAM storage.
    pub fn load_chunk_sync(
        &self,
        pos: ChunkPos,
        min_y: i32,
        height: i32,
        level: Weak<World>,
    ) -> io::Result<Option<LoadedChunk>> {
        let guard = self.saved_chunks.read();
        let Some(saved) = guard.get(&pos) else {
            return Ok(None);
        };
        Ok(Some(ChunkStorage::try_persistent_to_chunk(
            &saved.persistent,
            pos,
            saved.status,
            min_y,
            height,
            level,
        )?))
    }

    /// Saves prepared chunk data synchronously to RAM storage.
    pub fn save_chunk_data_sync(&self, prepared: PreparedChunkSave) {
        self.saved_chunks.write().insert(prepared.pos, prepared);
    }

    /// Checks synchronously if a chunk exists in RAM storage.
    pub fn chunk_exists_sync(&self, pos: ChunkPos) -> bool {
        self.saved_chunks.read().contains_key(&pos)
    }
}
