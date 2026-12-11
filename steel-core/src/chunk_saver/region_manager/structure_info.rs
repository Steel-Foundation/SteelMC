use std::{fs::File as StdFile, io, sync::Arc};

use tokio::sync::oneshot;

use steel_utils::ChunkPos;

use super::{CorruptChunkData, RegionManager, RegionManagerInner, run_blocking_io};
use crate::{
    chunk::status::ChunkStatus,
    chunk_saver::{
        ChunkStructureInfo,
        format::{RegionHeader, RegionPos},
    },
};

impl RegionManagerInner {
    fn structure_payload_sync(&self, pos: ChunkPos) -> io::Result<Option<(Vec<u8>, ChunkStatus)>> {
        let region = RegionPos::from_chunk(pos.0.x, pos.0.y);
        let (x, z) = RegionPos::local_chunk_pos(pos.0.x, pos.0.y);
        let index = RegionHeader::chunk_index(x, z);
        // Serializes the read with writes to this region even when the file is not cached.
        let slot = self.get_or_insert_region_slot(region);
        let mut should_prune = false;
        let result = {
            let mut guard = slot.lock();
            let mut uncached_handle;
            let handle = if let Some(handle) = guard.as_mut() {
                handle
            } else {
                should_prune = true;
                let file = match StdFile::open(self.region_path(region)) {
                    Ok(file) => file,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        drop(guard);
                        self.try_prune_empty_slot(region, &slot);
                        return Ok(None);
                    }
                    Err(error) => {
                        drop(guard);
                        self.try_prune_empty_slot(region, &slot);
                        return Err(error);
                    }
                };
                uncached_handle = match Self::read_region_file_sync(file) {
                    Ok(handle) => handle,
                    Err(error) => {
                        drop(guard);
                        self.try_prune_empty_slot(region, &slot);
                        return Err(error.into());
                    }
                };
                &mut uncached_handle
            };
            let entry = handle.header.entries[index];
            if !entry.exists() || entry.status < ChunkStatus::StructureStarts {
                Ok(None)
            } else {
                let bytes = Self::read_chunk_data_sync(handle, entry)?;
                Ok(Some((bytes, entry.status)))
            }
        };
        if should_prune {
            self.try_prune_empty_slot(region, &slot);
        }
        result
    }
}

impl RegionManager {
    /// Scans structure metadata using an owned payload, with no region lease or
    /// gameplay chunk. Cancelled reads therefore cannot retain loading tickets.
    pub async fn read_structure_info(
        &self,
        pos: ChunkPos,
        thread_pool: &rayon::ThreadPool,
    ) -> io::Result<Option<ChunkStructureInfo>> {
        let inner = Arc::clone(&self.inner);
        let Some((compressed, status)) =
            run_blocking_io(move || inner.structure_payload_sync(pos)).await?
        else {
            return Ok(None);
        };
        let (sender, receiver) = oneshot::channel();
        thread_pool.spawn(move || {
            let result = Self::decode_structure_info(&compressed, status);
            if sender.send(result).is_err() {
                tracing::trace!(chunk = ?pos, "Discarding cancelled structure metadata scan");
            }
        });
        receiver
            .await
            .map_err(|_| io::Error::other("structure metadata decoder ended without a result"))?
    }

    fn decode_structure_info(
        compressed: &[u8],
        status: ChunkStatus,
    ) -> io::Result<Option<ChunkStructureInfo>> {
        Self::with_persistent_chunk(compressed, |persistent| {
            Ok(ChunkStructureInfo::from_persistent(persistent, status))
        })
        .map_err(|error| match error {
            CorruptChunkData::Decompression(error) => error,
            error => io::Error::new(io::ErrorKind::InvalidData, error),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::{
        env::temp_dir,
        io::{Seek, Write},
        sync::Weak,
    };

    use tokio::fs;

    use steel_registry::init_vanilla_registry;

    use super::*;
    use crate::chunk::{
        Chunk,
        section::{ChunkSection, Sections},
    };
    use crate::chunk_saver::{ChunkStorage, format::SECTOR_SIZE};

    #[tokio::test]
    async fn a_failed_structure_scan_leaves_corrupt_payloads_for_normal_chunk_recovery() {
        init_vanilla_registry();
        let root = temp_dir().join(format!(
            "steel-structure-corruption-{}",
            uuid::Uuid::new_v4()
        ));
        let manager = RegionManager::new(&root);
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .expect("decode pool");
        let pos = ChunkPos::new(0, 0);
        manager.acquire_chunk(pos).await.expect("region");
        let chunk = Chunk::new(
            Sections::from_owned(vec![ChunkSection::new_empty()].into_boxed_slice()),
            pos,
            0,
            16,
            Weak::new(),
        );
        let prepared =
            ChunkStorage::prepare_chunk_save(&chunk, ChunkStatus::StructureStarts, &[], true)
                .expect("snapshot");
        manager
            .save_chunk_data(prepared, &pool)
            .await
            .expect("save");
        {
            let slot = manager
                .inner
                .regions
                .read_sync(&RegionPos::from_chunk(0, 0), |_, slot| Arc::clone(slot))
                .expect("cached region");
            let mut guard = slot.lock();
            let handle = guard.as_mut().expect("open region handle");
            let entry = handle.header.entries[0];
            handle
                .file
                .seek(io::SeekFrom::Start(
                    u64::from(entry.sector_offset) * SECTOR_SIZE as u64,
                ))
                .expect("seek");
            handle
                .file
                .write_all(&[0; 4])
                .expect("corrupt compressed magic");
        }
        assert!(manager.read_structure_info(pos, &pool).await.is_err());
        assert!(manager.chunk_exists(pos).await.expect("slot is retained"));
        assert!(
            manager
                .load_chunk(pos, 0, 16, Weak::new(), &pool)
                .await
                .expect("normal recovery")
                .is_none()
        );
        assert!(
            !manager
                .chunk_exists(pos)
                .await
                .expect("normal recovery clears corruption")
        );
        manager.release_chunk(pos).await.expect("release");
        fs::remove_dir_all(root).await.expect("remove fixture");
    }
}
