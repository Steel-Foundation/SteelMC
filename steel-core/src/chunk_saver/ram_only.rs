use std::{
    future::{Future, ready},
    io,
    sync::Weak,
};

use rustc_hash::FxHashMap;

use steel_utils::{ChunkPos, locks::SyncRwLock};

use super::{ChunkStorage, ChunkStructureInfo, LoadedChunk, PreparedChunkSave};
use crate::world::World;

/// In-memory chunk storage.
///
/// This storage implementation doesn't
/// persist any data to disk. It's designed for test worlds and minigame worlds:
/// - It has chunk generation which can be disabled with `EmptyChunkGen`
/// - It will save all the data so perfectly for minigames
///
/// TODO:
/// Will later have the option to load a world from storage and clone it for easy world handling
pub struct RamOnlyStorage {
    /// This saves every chunk, and it saves the changes in the world to make it possible to run the server fully in memory
    saved_chunks: SyncRwLock<FxHashMap<ChunkPos, SimpleRAMChunk>>,
}

/// Represents a simple in-memory prepared chunk save.
///
/// This structure is used to manage the in-memory representation of a chunk in a system,
/// including its saved data and current processing or usage status.
pub struct SimpleRAMChunk {
    /// A `PreparedChunkSave` instance that holds the saved state of the chunk.
    pub prepared: PreparedChunkSave,
}

impl RamOnlyStorage {
    pub(super) fn read_structure_info(&self, pos: ChunkPos) -> Option<ChunkStructureInfo> {
        self.saved_chunks.read().get(&pos).and_then(|saved| {
            ChunkStructureInfo::from_persistent(&saved.prepared.persistent, saved.prepared.status)
        })
    }

    /// Creates a new RAM-only storage which can be used for minigames, etc.
    ///
    /// This should be used for a RAM storage solution of a map and every world generation should be supported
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
        let Some(storage) = guard.get(&pos) else {
            return Ok(None);
        };
        Ok(Some(ChunkStorage::try_persistent_to_chunk(
            &storage.prepared.persistent,
            pos,
            storage.prepared.status,
            min_y,
            height,
            level,
        )?))
    }

    /// Loads a chunk from storage.
    pub fn load_chunk(
        &self,
        pos: ChunkPos,
        min_y: i32,
        height: i32,
        level: Weak<World>,
    ) -> impl Future<Output = io::Result<Option<LoadedChunk>>> {
        ready(self.load_chunk_sync(pos, min_y, height, level))
    }

    /// Saves prepared chunk data synchronously to RAM storage.
    pub fn save_chunk_data_sync(&self, prepared: PreparedChunkSave) -> bool {
        self.saved_chunks
            .write()
            .insert(prepared.pos, SimpleRAMChunk { prepared });
        true
    }

    /// Saves prepared chunk data to storage.
    pub fn save_chunk_data(
        &self,
        prepared: PreparedChunkSave,
    ) -> impl Future<Output = io::Result<bool>> {
        ready(Ok(self.save_chunk_data_sync(prepared)))
    }

    /// Checks synchronously if a chunk exists in RAM storage.
    pub fn chunk_exists_sync(&self, pos: ChunkPos) -> bool {
        self.saved_chunks.read().contains_key(&pos)
    }

    /// Checks if a chunk exists in storage.
    pub fn chunk_exists(&self, pos: ChunkPos) -> impl Future<Output = io::Result<bool>> {
        ready(Ok(self.chunk_exists_sync(pos)))
    }
}
