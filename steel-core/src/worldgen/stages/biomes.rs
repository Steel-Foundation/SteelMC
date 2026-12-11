use std::sync::Arc;

use crate::chunk::{
    chunk_holder::ChunkHolder, chunk_holder_cache::ChunkHolderCache, chunk_pyramid::ChunkStep,
    status::ChunkStatus,
};
use crate::worldgen::generator::ChunkGenerator;
use crate::worldgen::generator::context::WorldGenContext;

pub(crate) fn generate(
    context: Arc<WorldGenContext>,
    _step: &ChunkStep,
    _cache: &Arc<ChunkHolderCache>,
    holder: Arc<ChunkHolder>,
) {
    let chunk = holder
        .try_chunk(ChunkStatus::StructureReferences)
        .expect("Chunk not found at status StructureReferences");

    context.generator.create_biomes(chunk);
}
