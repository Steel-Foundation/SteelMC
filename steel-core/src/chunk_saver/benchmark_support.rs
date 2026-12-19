//! Fixtures for benchmarking region file I/O without a live world.
//!
//! The baseline harness runs in an isolated worktree at the base revision with this
//! module, the bench target and its `Cargo.toml` entry applied there, so the same
//! benchmark harness exercises both revisions. See the module docs in
//! `benches/region_manager.rs` for the exact files and commands.

use super::{ChunkStorage, PreparedChunkSave};
use crate::chunk::{Chunk, status::ChunkStatus};

/// Prepares a forced save of `chunk`.
///
/// # Panics
///
/// Panics if forced snapshot preparation declines the chunk.
pub fn prepare_save(chunk: &Chunk, status: ChunkStatus) -> PreparedChunkSave {
    ChunkStorage::prepare_chunk_save(chunk, status, &[], true)
        .expect("a forced benchmark save should prepare")
}
