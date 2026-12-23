//! Chunk persistence module.
//!
//! This module handles saving and loading chunks to/from disk using a sector-based
//! region file format. Each region file contains a 32×32 grid of chunks.
//!
//! ## Format Overview
//!
//! Region files use a page-aligned 20KB header (4KB file header + 16KB unified location
//! table) followed by `sector_size`-aligned payload sectors (4KB for chunks, 512B for
//! POI/entity sidecars). Only the table is kept in memory; payloads are read on-demand via
//! file seeking.
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────┐
//! │ Sector 0 (4KB): Magic ("STLR"/"STLE"/"STLP") + Version +    │
//! │                 Sector Size + Reserved                      │
//! ├─────────────────────────────────────────────────────────────┤
//! │ Sectors 1..=4 (16KB, page-aligned at offset 4096):          │
//! │   1024 entries × 16 bytes:                                  │
//! │   offset (u32) + size (u32) + timestamp (u32) + flags (u32) │
//! ├─────────────────────────────────────────────────────────────┤
//! │ Payload data in `sector_size` sectors (zstd + xxhash32)     │
//! └─────────────────────────────────────────────────────────────┘
//! ```
//!
//! ### Key Features
//! - **No memory duplication**: chunks are loaded directly to runtime format
//! - **Lazy loading**: only reads chunks when needed, not entire regions
//! - **Fast existence checks**: just read 8 bytes from header
//! - **Per-chunk block state and biome palettes** for self-contained chunks
//! - **Power-of-2 bit packing** for efficient storage (1, 2, 4, 8, 16 bits)
//! - **Homogeneous section optimization** (single block type = no bit array)
//! - **zstd compression** per-chunk for good compression ratios

mod bit_pack;
pub mod column_region;
mod format;
mod ram_only;
pub(crate) mod region_file;
mod region_manager;
pub mod registry;
mod storage;
mod structure_info;

pub use column_region::{ColumnRegionStore, ColumnStorage};
pub use format::*;
pub use ram_only::*;
pub use region_manager::*;
pub use storage::*;
pub use structure_info::ChunkStructureInfo;
