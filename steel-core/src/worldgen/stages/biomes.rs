use std::array;
use std::sync::Arc;

use glam::IVec3;

use steel_utils::BlockPos;

use crate::chunk::{
    chunk_generation_task::ChunkHolderCache, chunk_holder::ChunkHolder, chunk_pyramid::ChunkStep,
    status::ChunkStatus,
};
use crate::worldgen::biome_zoom::fill_block_biomes;
use crate::worldgen::generator::ChunkGenerator;
use crate::worldgen::generator::context::WorldGenContext;

/// Chunks per axis whose quart biomes influence the center chunk's block biomes.
const NEIGHBORHOOD_WIDTH: usize = 3;

pub(crate) fn generate_noise_biomes(
    context: Arc<WorldGenContext>,
    _step: &ChunkStep,
    _cache: &Arc<ChunkHolderCache>,
    holder: Arc<ChunkHolder>,
) {
    let Some(chunk) = holder.try_chunk(ChunkStatus::StructureReferences) else {
        panic!("Chunk not found at status StructureReferences");
    };
    chunk.set_noise_biomes(Some(context.generator.create_noise_biomes(chunk)));
}

pub(crate) fn upscale(
    context: Arc<WorldGenContext>,
    _step: &ChunkStep,
    cache: &Arc<ChunkHolderCache>,
    holder: Arc<ChunkHolder>,
) {
    let center = holder.get_pos();
    let min_x = center.0.x - 1;
    let min_z = center.0.y - 1;
    let neighbors: [[_; NEIGHBORHOOD_WIDTH]; NEIGHBORHOOD_WIDTH] = array::from_fn(|x| {
        array::from_fn(|z| {
            let neighbor = cache.get(min_x + x as i32, min_z + z as i32);
            let Some(chunk) = neighbor.try_chunk(ChunkStatus::NoiseBiomes) else {
                panic!("neighbor of {center:?} is not at NoiseBiomes status");
            };
            (chunk, chunk.noise_biomes())
        })
    });
    let noise_biome = |quart: IVec3| {
        let x = ((quart.x >> 2) - min_x) as usize;
        let z = ((quart.z >> 2) - min_z) as usize;
        let (chunk, noise_biomes) = &neighbors[x][z];
        match noise_biomes {
            Some(noise_biomes) => noise_biomes.get(quart),
            // Chunks past Features dropped their quart biomes, so vanilla also zooms their
            // already zoomed block biomes here.
            None => chunk.biome_id(BlockPos(quart * 4)),
        }
    };

    let (chunk, _) = &neighbors[1][1];
    fill_block_biomes(chunk, context.world().obfuscated_seed(), noise_biome);
}

pub(crate) fn drop_noise_biomes(
    _context: Arc<WorldGenContext>,
    _step: &ChunkStep,
    _cache: &Arc<ChunkHolderCache>,
    holder: Arc<ChunkHolder>,
) {
    let Some(chunk) = holder.try_chunk(ChunkStatus::Terrain) else {
        panic!("Chunk not found at status Terrain");
    };
    chunk.set_noise_biomes(None);
}
