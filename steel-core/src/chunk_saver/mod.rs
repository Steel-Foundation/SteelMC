//! Chunk persistence module.
//!
//! This module handles saving and loading chunks to/from disk using a sector-based
//! region file format. Each region file contains a 32×32 grid of chunks.
//!
//! ## Format Overview
//!
//! See the `format` module for the file layout. Only the location table is kept in memory; payloads are
//! read on demand.
//!
//! ### Key Features
//! - **No memory duplication**: chunks are loaded directly to runtime format
//! - **Lazy loading**: only reads chunks when needed, not entire regions
//! - **Fast existence checks**: just read the table entry
//! - **Per-chunk block state and biome palettes** for self-contained chunks
//! - **Power-of-2 bit packing** for efficient storage (1, 2, 4, 8, 16 bits)
//! - **Homogeneous section optimization** (single block type = no bit array)
//! - **zstd compression** per-chunk for good compression ratios

pub(crate) mod bit_pack;
pub mod column_region;
mod format;
mod ram_only;
pub(crate) mod region_file;
mod region_manager;
pub mod registry;
mod storage;
mod structure_info;
pub(crate) mod write_queue;

pub use column_region::{ColumnRegionStore, ColumnStorage};
pub use format::*;
pub use ram_only::*;
pub use region_manager::*;
pub use storage::*;
pub use structure_info::ChunkStructureInfo;
