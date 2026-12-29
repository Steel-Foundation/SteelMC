use std::io;

use tokio::sync::oneshot;

use steel_utils::ChunkPos;

use super::{CorruptChunkData, RegionManager};
use crate::{
    chunk::status::ChunkStatus,
    chunk_saver::{
        ChunkStructureInfo,
        format::PersistentChunkStructurePrefix,
        region_file::{decompress_payload, region_location, run_blocking_io},
    },
};

enum StructureScanPayload {
    Unknown,
    CompletedEmpty,
    Encoded(Vec<u8>, ChunkStatus),
}

impl RegionManager {
    fn structure_payload_sync(&self, pos: ChunkPos) -> io::Result<StructureScanPayload> {
        let (region, index) = region_location(pos);
        // Serializes the read with writes to this region even when the file is not cached.
        self.core.with_slot(region, |slot| {
            let mut uncached_handle;
            let handle = if let Some(handle) = slot.as_mut() {
                handle
            } else {
                let Some(opened) = self.core.open_existing_readonly_sync(region)? else {
                    return Ok(StructureScanPayload::Unknown);
                };
                uncached_handle = opened;
                &mut uncached_handle
            };
            let entry = handle.table.entries[index];
            let Some(status) = entry.chunk_status() else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("region chunk table entry {index} has invalid chunk flags"),
                ));
            };
            if !entry.exists() || status < ChunkStatus::StructureStarts {
                Ok(StructureScanPayload::Unknown)
            } else if !entry.has_structures() {
                Ok(StructureScanPayload::CompletedEmpty)
            } else {
                let bytes = self.core.read_entry_bytes_sync(handle, entry)?;
                Ok(StructureScanPayload::Encoded(bytes, status))
            }
        })
    }

    /// Scans structure metadata using an owned payload, with no region lease or
    /// gameplay chunk. Cancelled reads therefore cannot retain loading tickets.
    pub async fn read_structure_info(
        &self,
        pos: ChunkPos,
        thread_pool: &rayon::ThreadPool,
    ) -> io::Result<Option<ChunkStructureInfo>> {
        if let Some((_, copy)) = self.queue.get(pos) {
            return Ok(ChunkStructureInfo::from_persistent(
                &copy.persistent,
                copy.status,
            ));
        }
        let manager = self.clone();
        let (compressed, status) =
            match run_blocking_io(move || manager.structure_payload_sync(pos)).await? {
                StructureScanPayload::Unknown => return Ok(None),
                StructureScanPayload::CompletedEmpty => {
                    return Ok(Some(ChunkStructureInfo::empty()));
                }
                StructureScanPayload::Encoded(bytes, status) => (bytes, status),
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
        let data = decompress_payload(compressed)?;
        let prefix: PersistentChunkStructurePrefix =
            wincode::deserialize(&data).map_err(|error| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    CorruptChunkData::Deserialization(error),
                )
            })?;
        Ok(ChunkStructureInfo::from_starts(
            &prefix.structure_starts,
            status,
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::{
        env::temp_dir,
        io::{Seek, Write},
        sync::{Arc, Weak},
    };

    use tokio::fs;

    use steel_registry::init_vanilla_registry;

    use super::*;
    use crate::chunk::{
        Chunk,
        section::{ChunkSection, Sections},
    };
    use crate::chunk_saver::{
        CHUNK_FLAG_HAS_STRUCTURES, ChunkStorage,
        format::{RegionPos, SECTOR_SIZE},
    };

    #[tokio::test]
    async fn structure_scan_reads_start_from_chunk_prefix_without_decoding_sections() {
        use glam::IVec3;

        use steel_registry::structure::TerrainAdjustment;
        use steel_registry::vanilla_structures;
        use steel_utils::{BoundingBox, Identifier};
        use steel_worldgen::structure::{
            ProceduralPieceData, StructurePiece, StructurePiecePayload, StructureStart,
        };

        init_vanilla_registry();
        let root = temp_dir().join(format!("steel-structure-prefix-{}", uuid::Uuid::new_v4()));
        let manager = RegionManager::new(&root);
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .expect("decode pool");
        let pos = ChunkPos::new(2, -1);
        manager.acquire_chunk(pos).await.expect("region");
        let chunk = Chunk::new(
            Sections::from_owned(vec![ChunkSection::new_empty()].into_boxed_slice()),
            pos,
            0,
            16,
            Weak::new(),
        );
        let structure_key = vanilla_structures::STRUCTURE_BURIED_TREASURE.key.clone();
        chunk.structure_starts_mut().insert(
            structure_key.clone(),
            StructureStart::new(
                structure_key,
                pos,
                vec![StructurePiece {
                    piece_type: Identifier::vanilla_static("btp"),
                    bounding_box: BoundingBox::new(
                        IVec3::new(32, 60, -16),
                        IVec3::new(33, 61, -15),
                    ),
                    gen_depth: 0,
                    orientation: None,
                    payload: StructurePiecePayload::Procedural(ProceduralPieceData::BuriedTreasure),
                    ground_level_delta: 0,
                    projection: None,
                    junctions: Vec::new(),
                }],
                TerrainAdjustment::None,
            ),
        );
        let prepared = ChunkStorage::prepare_chunk_save(&chunk, ChunkStatus::StructureStarts, true)
            .expect("snapshot");
        manager.save_chunk_data_sync(prepared).expect("save");
        manager.release_chunk(pos).await.expect("release");

        let info = manager
            .read_structure_info(pos, &pool)
            .await
            .expect("prefix scan should succeed")
            .expect("structure starts should be present");
        assert!(info.contains(&vanilla_structures::STRUCTURE_BURIED_TREASURE.key, true));
        fs::remove_dir_all(root).await.expect("remove fixture");
    }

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
        let prepared = ChunkStorage::prepare_chunk_save(&chunk, ChunkStatus::StructureStarts, true)
            .expect("snapshot");
        manager.save_chunk_data_sync(prepared).expect("save");
        {
            let slot = manager
                .core
                .regions
                .read_sync(&RegionPos::from_chunk(0, 0), |_, slot| Arc::clone(slot))
                .expect("cached region");
            let mut guard = slot.lock();
            let handle = guard.as_mut().expect("open region handle");
            // Mark the entry as having structures so structure_info reads and decodes the payload.
            handle.table.entries[0].flags |= CHUNK_FLAG_HAS_STRUCTURES;
            let entry = handle.table.entries[0];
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
