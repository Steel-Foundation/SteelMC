use std::array;
use std::sync::Arc;

use glam::IVec3;
use smallvec::{SmallVec, smallvec};

use steel_utils::BlockPos;

use crate::chunk::paletted_container::NoiseBiomePalette;
use crate::chunk::{
    chunk_holder::ChunkHolder, chunk_holder_cache::ChunkHolderCache, chunk_pyramid::ChunkStep,
    status::ChunkStatus,
};
use crate::worldgen::biome_zoom::fill_block_biomes_with_uniform;
use crate::worldgen::generator::ChunkGenerator;
use crate::worldgen::generator::context::WorldGenContext;

/// Chunks per axis whose quart biomes influence the center chunk's block biomes.
const NEIGHBORHOOD_WIDTH: usize = 3;

pub(crate) fn generate_noise_biomes(
    context: &WorldGenContext,
    _step: &ChunkStep,
    _cache: &Arc<ChunkHolderCache>,
    holder: &Arc<ChunkHolder>,
) {
    let Some(chunk) = holder.try_chunk(ChunkStatus::StructureReferences) else {
        panic!("Chunk not found at status StructureReferences");
    };
    chunk.set_noise_biomes(Some(context.generator.create_noise_biomes(chunk)));
}

pub(crate) fn upscale(
    context: &WorldGenContext,
    _step: &ChunkStep,
    cache: &Arc<ChunkHolderCache>,
    holder: &Arc<ChunkHolder>,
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

    let (chunk, _) = &neighbors[1][1];
    let section_count = chunk.sections().sections.len();
    let all_have_noise_biomes = neighbors.iter().flatten().all(|(_, nb)| {
        nb.as_ref()
            .is_some_and(|nb| nb.sections().len() == section_count)
    });
    let uniform_sections: SmallVec<[Option<u16>; 32]> = if all_have_noise_biomes {
        let section_uniform: SmallVec<[Option<u16>; 32]> = (0..section_count)
            .map(|section_index| {
                let mut expected: Option<u16> = None;
                for row in &neighbors {
                    for (_, nb) in row {
                        let nb = nb.as_ref()?;
                        let NoiseBiomePalette::Homogeneous(biome) = nb.sections()[section_index]
                        else {
                            return None;
                        };
                        if let Some(prev) = expected {
                            if prev != biome {
                                return None;
                            }
                        } else {
                            expected = Some(biome);
                        }
                    }
                }
                expected
            })
            .collect();
        (0..section_count)
            .map(|section_index| {
                let curr = section_uniform[section_index]?;
                let prev = section_uniform[section_index.saturating_sub(1)]?;
                let next = section_uniform[(section_index + 1).min(section_count - 1)]?;
                (prev == curr && next == curr).then_some(curr)
            })
            .collect()
    } else {
        smallvec![None; section_count]
    };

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

    fill_block_biomes_with_uniform(
        chunk,
        context.world().obfuscated_seed(),
        &uniform_sections,
        noise_biome,
    );
}
