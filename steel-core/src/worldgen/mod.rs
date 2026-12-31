//! World generation module.
//!
//! This module provides the integration between extracted vanilla worldgen data
//! and the world generation pipeline.

use std::ops::Range;

/// World-carving: runtime context + carver implementations.
pub mod carver;
#[cfg(test)]
mod chunk_stage_hashes;
pub(crate) mod feature;
pub mod generator;
pub mod region;
pub(crate) mod spawn;
pub(crate) mod stages;
pub(crate) mod structure;
pub mod surface;
pub(crate) mod template;

pub use steel_worldgen::density_functions::overworld::OverworldColumnCache;
pub use steel_worldgen::noise::EndIslands;

pub use generator::context::{
    ChunkGeneratorType, EndGenerator, NetherGenerator, OverworldGenerator, WorldGenContext,
};
pub use generator::registry::{GeneratorOutput, WorldGeneratorRegistry};
pub use generator::{ChunkGenerator, EmptyChunkGenerator, FlatChunkGenerator, VanillaGenerator};
pub use region::WorldGenRegion;
#[cfg(feature = "benchmark-support")]
pub use spawn::fixture as spawn_benchmark_support;

/// Material ore decisions are contiguous within each vertical column.
const fn material_ore_vein_column_range(
    local_x: usize,
    local_z: usize,
    column_value_count: usize,
) -> Range<usize> {
    let start = (local_x * 16 + local_z) * column_value_count;
    start..start + column_value_count
}

/// Compatibility path for the per-chunk carving bitset.
/// Compatibility path for generator context types.
pub mod context {
    pub use super::generator::context::*;
}

/// Compatibility path for concrete generator implementations.
pub mod generators {
    pub use super::generator::{EmptyChunkGenerator, FlatChunkGenerator, VanillaGenerator};

    pub(crate) mod vanilla {
        pub(crate) use crate::worldgen::generator::vanilla::*;
    }
}

/// Compatibility path for generator factory types.
pub mod registry {
    pub use super::generator::registry::*;
}
