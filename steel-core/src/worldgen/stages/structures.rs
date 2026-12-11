use std::sync::Arc;

use steel_worldgen::structure::StructureReferenceMap;

use crate::chunk::{
    chunk_holder::ChunkHolder, chunk_holder_cache::ChunkHolderCache, chunk_pyramid::ChunkStep,
    status::ChunkStatus,
};
use crate::worldgen::generator::ChunkGenerator;
use crate::worldgen::generator::context::WorldGenContext;

/// Generates structure starts.
///
/// # Panics
/// Panics if the chunk is not at `ChunkStatus::Empty` or higher.
pub(crate) fn generate_starts(
    context: Arc<WorldGenContext>,
    _step: &ChunkStep,
    _cache: &Arc<ChunkHolderCache>,
    holder: Arc<ChunkHolder>,
) {
    let chunk = holder
        .try_chunk(ChunkStatus::Empty)
        .expect("Chunk not found at status Empty");

    context.generator.create_structures(chunk);
}

/// Collects structure references from surrounding chunks' starts.
///
/// # Panics
/// Panics if the chunk is not at `ChunkStatus::StructureStarts` or higher.
pub(crate) fn generate_references(
    _context: Arc<WorldGenContext>,
    _step: &ChunkStep,
    cache: &Arc<ChunkHolderCache>,
    holder: Arc<ChunkHolder>,
) {
    let Some(chunk) = holder.try_chunk(ChunkStatus::StructureStarts) else {
        panic!("Chunk not found at status StructureStarts");
    };
    let target_pos = chunk.pos();
    let target_x = target_pos.0.x;
    let target_z = target_pos.0.y;
    let target_block_x = target_x * 16;
    let target_block_z = target_z * 16;
    let mut references = StructureReferenceMap::default();

    // Radius-8 scan for starts whose BB intersects this chunk.
    for source_x in (target_x - 8)..=(target_x + 8) {
        for source_z in (target_z - 8)..=(target_z + 8) {
            let source_holder = cache.get(source_x, source_z);
            let Some(source_chunk) = source_holder.try_chunk(ChunkStatus::StructureStarts) else {
                continue;
            };
            if !source_chunk.has_structure_starts() {
                continue;
            }

            for (structure_id, start) in source_chunk.structure_starts().iter() {
                // Empty-pieces starts have no BB and are not valid. `start.bounding_box`
                // is already inflated by `bb_inflate`.
                let Some(bb) = start.bounding_box else {
                    continue;
                };
                if bb.intersects_xz(
                    target_block_x,
                    target_block_z,
                    target_block_x + 15,
                    target_block_z + 15,
                ) {
                    references
                        .entry(structure_id.clone())
                        .or_default()
                        .insert(steel_utils::ChunkPos::new(source_x, source_z));
                }
            }
        }
    }

    if !references.is_empty() {
        let target_chunk = holder
            .try_chunk(ChunkStatus::StructureStarts)
            .expect("Chunk not found");
        let mut max_radius = 0_u8;
        let mut target_references = target_chunk.structure_references_mut();
        for (structure_id, source_chunks) in references {
            for source_pos in &source_chunks {
                let dist = source_pos
                    .0
                    .x
                    .abs_diff(target_x)
                    .max(source_pos.0.y.abs_diff(target_z));
                max_radius = max_radius.max(u8::try_from(dist).unwrap_or(u8::MAX));
            }
            target_references
                .entry(structure_id)
                .or_default()
                .extend(source_chunks);
        }
        drop(target_references);
        target_chunk.record_structure_reference_radius(max_radius);
        target_chunk.mark_dirty();
    }
}

pub(crate) fn load_starts(
    _context: Arc<WorldGenContext>,
    _step: &ChunkStep,
    _cache: &Arc<ChunkHolderCache>,
    _holder: Arc<ChunkHolder>,
) {
}
