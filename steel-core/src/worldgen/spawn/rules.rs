use steel_registry::{blocks::BlockRef, vanilla_blocks};
use steel_utils::{BlockPos, Identifier};

use crate::{entity::EntitySpawnReason, world::LevelReader};

pub(crate) struct WorldgenSpawnRule {
    predicate: fn(&dyn LevelReader, EntitySpawnReason, BlockPos) -> bool,
    pub(crate) immune_to: Option<Identifier>,
    pub(crate) preferred_ground: Option<BlockRef>,
    pub(crate) allows_liquid: bool,
}

impl WorldgenSpawnRule {
    pub(crate) const fn new(
        predicate: fn(&dyn LevelReader, EntitySpawnReason, BlockPos) -> bool,
    ) -> Self {
        Self {
            predicate,
            immune_to: None,
            preferred_ground: Some(&vanilla_blocks::GRASS_BLOCK),
            allows_liquid: false,
        }
    }

    pub(super) fn check(&self, level: &dyn LevelReader, pos: BlockPos) -> bool {
        (self.predicate)(level, EntitySpawnReason::ChunkGeneration, pos)
    }
}
