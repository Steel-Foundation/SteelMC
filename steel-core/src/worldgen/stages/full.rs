use std::sync::Arc;

use crate::chunk::{
    chunk_generation_task::ChunkHolderCache, chunk_holder::ChunkHolder, chunk_pyramid::ChunkStep,
};
use crate::worldgen::generator::context::WorldGenContext;

pub(crate) fn generate(
    _context: Arc<WorldGenContext>,
    _step: &ChunkStep,
    _cache: &Arc<ChunkHolderCache>,
    holder: Arc<ChunkHolder>,
) {
    holder.upgrade_to_full();
}
