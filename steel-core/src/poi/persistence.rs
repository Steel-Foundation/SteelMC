//! POI columns live in their own region files so searches don't load chunks.

use std::{io, path::PathBuf};

use wincode::{SchemaRead, SchemaWrite};

use steel_utils::{ChunkPos, Identifier};

use crate::chunk_saver::ColumnStorage;
use crate::save::SaveDurability;

/// Magic bytes for POI region files: "STLP" (Steel POI).
const POI_REGION_MAGIC: [u8; 4] = *b"STLP";

/// POI region format version, independent from the chunk format.
///
/// Also increment this when a chunk format change discards old chunks, because
/// a saved column keeps its regenerated chunk from being scanned for POIs.
/// v2: Discarded columns saved for chunks older than chunk format v26.
/// v3: Page-aligned 16-byte unified region table and 512-byte sidecar sectors.
/// v4: 8-byte region table entries.
/// v5: Recorded MC `data_version`; discarded columns for chunks older than chunk format v29.
const POI_FORMAT_VERSION: u16 = 5;

/// Every POI saved for one chunk column.
#[derive(Debug, Clone, SchemaWrite, SchemaRead)]
pub struct PersistentPoiColumn {
    /// Minecraft data version (`steel_utils::version::DATA_VERSION`) that wrote this column.
    pub data_version: i32,
    /// Saved POIs in the column.
    pub records: Vec<PersistentPoiRecord>,
}

/// A POI as written to disk.
#[derive(Debug, Clone, SchemaWrite, SchemaRead)]
pub struct PersistentPoiRecord {
    /// X within the chunk, 0-15.
    pub x: u8,
    /// World-space Y.
    pub y: i16,
    /// Z within the chunk, 0-15.
    pub z: u8,
    /// Registry key of the POI type.
    pub poi_type: Identifier,
    /// Tickets left when saved.
    pub free_tickets: u32,
}

/// Persistent backend for POI chunk columns.
pub struct PoiStorage {
    backend: ColumnStorage,
}

impl PoiStorage {
    /// Opens a store backed by region files.
    #[must_use]
    pub fn disk(base_path: impl Into<PathBuf>) -> Self {
        Self {
            backend: ColumnStorage::disk(base_path, POI_REGION_MAGIC, POI_FORMAT_VERSION),
        }
    }

    /// Creates a store that keeps columns only in memory.
    #[must_use]
    pub fn ram_only() -> Self {
        Self {
            backend: ColumnStorage::ram_only(),
        }
    }

    /// Loads a POI column synchronously, if it exists.
    pub fn load_column_sync(&self, pos: ChunkPos) -> io::Result<Option<PersistentPoiColumn>> {
        self.backend
            .load_column_sync(pos)?
            .map(|data| decode_column(&data))
            .transpose()
    }

    /// Loads a POI column, if it exists.
    pub async fn load_column(&self, pos: ChunkPos) -> io::Result<Option<PersistentPoiColumn>> {
        self.backend
            .load_column(pos)
            .await?
            .map(|data| decode_column(&data))
            .transpose()
    }

    /// Writes a POI column, deleting the on-disk entry when the column is empty.
    pub async fn save_column(&self, pos: ChunkPos, column: &PersistentPoiColumn) -> io::Result<()> {
        if column.records.is_empty() {
            return self.backend.delete_column(pos).await;
        }
        let data = encode_column(column)?;
        self.backend.save_column(pos, data).await
    }

    /// Writes a batch of dirty POI columns and flushes the store in one blocking task,
    /// returning each saved `(pos, revision)` pair and the first error encountered (if any).
    pub async fn save_columns(
        &self,
        snapshots: Vec<(ChunkPos, u64, PersistentPoiColumn)>,
        durability: SaveDurability,
    ) -> (Vec<(ChunkPos, u64)>, Option<io::Error>) {
        let mut entries = Vec::with_capacity(snapshots.len());
        let mut first_error = None;
        for (pos, revision, column) in snapshots {
            let payload = if column.records.is_empty() {
                None
            } else {
                match encode_column(&column) {
                    Ok(data) => Some(data),
                    Err(error) => {
                        tracing::error!(chunk = ?pos, "Failed to encode POI column: {error}");
                        if first_error.is_none() {
                            first_error = Some(error);
                        }
                        continue;
                    }
                }
            };
            entries.push((pos, (pos, revision), payload));
        }

        let (saved, batch_error) = self.backend.save_or_delete_batch(entries, durability).await;
        (saved, first_error.or(batch_error))
    }

    /// Syncs open region files for [`SaveDurability::Synced`]. Handles stay open.
    pub async fn flush_all(&self, durability: SaveDurability) -> io::Result<()> {
        self.backend.flush_all(durability).await
    }

    /// Flushes and closes all backend handles.
    pub async fn close_all(&self) -> io::Result<()> {
        self.backend.close_all().await
    }
}

fn encode_column(column: &PersistentPoiColumn) -> io::Result<Vec<u8>> {
    wincode::serialize(column)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))
}

fn decode_column(data: &[u8]) -> io::Result<PersistentPoiColumn> {
    let column: PersistentPoiColumn = wincode::deserialize_exact(data)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
    for record in &column.records {
        if record.x >= 16 || record.z >= 16 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "POI record has out-of-range chunk-local coordinates ({}, {})",
                    record.x, record.z
                ),
            ));
        }
    }
    Ok(column)
}

#[cfg(test)]
mod tests {
    use std::{
        env,
        path::PathBuf,
        process,
        sync::atomic::{AtomicU64, Ordering},
    };

    use tokio::fs;

    use steel_utils::{ChunkPos, Identifier, version::DATA_VERSION};

    use super::{PersistentPoiColumn, PersistentPoiRecord, PoiStorage};

    static NEXT_TEST_DIRECTORY: AtomicU64 = AtomicU64::new(0);

    fn test_directory(name: &str) -> PathBuf {
        let sequence = NEXT_TEST_DIRECTORY.fetch_add(1, Ordering::Relaxed);
        env::temp_dir().join(format!(
            "steel-poi-storage-{name}-{}-{sequence}",
            process::id()
        ))
    }

    fn column(x: u8, z: u8) -> PersistentPoiColumn {
        PersistentPoiColumn {
            data_version: DATA_VERSION,
            records: vec![PersistentPoiRecord {
                x,
                y: 64,
                z,
                poi_type: Identifier::vanilla_static("home"),
                free_tickets: 1,
            }],
        }
    }

    #[tokio::test]
    async fn columns_round_trip_across_region_reopen() {
        let directory = test_directory("roundtrip");
        let pos = ChunkPos::new(-3, 7);
        let storage = PoiStorage::disk(&directory);
        storage
            .save_column(pos, &column(2, 9))
            .await
            .expect("POI column should save");
        storage.close_all().await.expect("POI store should close");

        let reopened = PoiStorage::disk(&directory);
        let loaded = reopened
            .load_column(pos)
            .await
            .expect("POI column should load")
            .expect("POI column should exist");
        assert_eq!(loaded.records.len(), 1);
        assert_eq!(loaded.records[0].x, 2);
        assert_eq!(loaded.records[0].z, 9);
        assert_eq!(loaded.records[0].y, 64);
        assert_eq!(loaded.records[0].free_tickets, 1);
        reopened.close_all().await.expect("POI store should close");
        fs::remove_dir_all(directory)
            .await
            .expect("test directory should be removable");
    }
}
