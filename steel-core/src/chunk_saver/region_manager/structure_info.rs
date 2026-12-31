use std::io;

use tokio::{fs::File, sync::oneshot};

use steel_utils::ChunkPos;

use super::{CorruptChunkData, RegionManager};
use crate::{
    chunk::status::ChunkStatus,
    chunk_saver::{
        ChunkStructureInfo,
        format::{RegionHeader, RegionPos},
    },
};

impl RegionManager {
    /// Scans structure metadata using an owned payload, with no region lease or
    /// gameplay chunk. Cancelled reads therefore cannot retain loading tickets.
    pub async fn read_structure_info(
        &self,
        pos: ChunkPos,
        thread_pool: &rayon::ThreadPool,
    ) -> io::Result<Option<ChunkStructureInfo>> {
        let Some((compressed, status)) = self.structure_payload(pos).await? else {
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

    async fn structure_payload(&self, pos: ChunkPos) -> io::Result<Option<(Vec<u8>, ChunkStatus)>> {
        let region = RegionPos::from_chunk(pos.0.x, pos.0.y);
        let (x, z) = RegionPos::local_chunk_pos(pos.0.x, pos.0.y);
        let index = RegionHeader::chunk_index(x, z);

        // Serializes the read with writes to the same region even when not cached,
        // without blocking I/O on unrelated regions.
        loop {
            let mut slot = self.lock_slot(region).await;
            if slot.is_closed() {
                continue;
            }
            if let Some(handle) = slot.handle_mut() {
                let entry = handle.header.entries[index];
                if !entry.exists() || entry.status < ChunkStatus::StructureStarts {
                    return Ok(None);
                }
                let bytes = Self::read_chunk_data(handle, entry).await?;
                return Ok(Some((bytes, entry.status)));
            }

            // This scan holds the region claim; read through a temporary handle and let
            // the guard evict the claim on drop, so uncached scans never retain open
            // region handles or mutate unsupported-version files.
            let file = match File::open(self.region_path(region)).await {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error),
            };
            let mut uncached_handle = Self::read_region_file(file).await?;
            let entry = uncached_handle.header.entries[index];
            if !entry.exists() || entry.status < ChunkStatus::StructureStarts {
                return Ok(None);
            }
            let bytes = Self::read_chunk_data(&mut uncached_handle, entry).await?;
            return Ok(Some((bytes, entry.status)));
        }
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
    use std::{env::temp_dir, sync::Weak};

    use tokio::{
        fs,
        io::{AsyncSeekExt, AsyncWriteExt},
    };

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
            let mut slot = manager.lock_slot(RegionPos::from_chunk(0, 0)).await;
            let handle = slot.handle_mut().expect("cached region should be open");
            let entry = handle.header.entries[0];
            handle
                .file
                .seek(io::SeekFrom::Start(
                    u64::from(entry.sector_offset) * SECTOR_SIZE as u64,
                ))
                .await
                .expect("seek");
            handle
                .file
                .write_all(&[0; 4])
                .await
                .expect("corrupt compressed magic");
            handle.file.flush().await.expect("flush");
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
