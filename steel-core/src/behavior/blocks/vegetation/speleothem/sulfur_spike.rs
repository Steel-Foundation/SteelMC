use std::sync::Arc;

use steel_macros::block_behavior;
use steel_utils::{BlockPos, BlockStateId, Direction};

use super::{BlockRef, SpeleothemBlockBehavior, SpeleothemKind};
use crate::behavior::block::{BlockBehavior, Fallable};
use crate::behavior::context::BlockPlaceContext;
use crate::entity::ai::path::PathComputationType;
use crate::entity::projectile::Projectile;
use crate::world::{ClipHitResult, LevelReader, ScheduledTickAccess, World};

/// sulfur spike block behavior
#[block_behavior]
pub struct SulfurSpikeBlock {
    speleothem: SpeleothemBlockBehavior,
}

impl SulfurSpikeBlock {
    /// creates a new sulfur spike block
    #[must_use]
    pub const fn new(block: BlockRef) -> Self {
        Self {
            speleothem: SpeleothemBlockBehavior {
                block,
                kind: SpeleothemKind::Sulfur,
            },
        }
    }
}

impl BlockBehavior for SulfurSpikeBlock {
    fn can_survive(&self, state: BlockStateId, world: &dyn LevelReader, pos: BlockPos) -> bool {
        self.speleothem.can_survive(state, world, pos)
    }

    fn get_state_for_placement(&self, context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        self.speleothem.state_for_placement(context)
    }

    fn update_shape(
        &self,
        state: BlockStateId,
        world: &dyn ScheduledTickAccess,
        pos: BlockPos,
        direction: Direction,
        _neighbor_pos: BlockPos,
        _neighbor_state: BlockStateId,
    ) -> BlockStateId {
        self.speleothem.update_shape(state, world, pos, direction)
    }

    fn tick(&self, state: BlockStateId, world: &Arc<World>, pos: BlockPos) {
        self.speleothem.tick(state, world, pos);
    }

    fn random_tick(&self, state: BlockStateId, world: &Arc<World>, pos: BlockPos) {
        self.speleothem.random_tick(state, world, pos);
    }

    fn on_projectile_hit(
        &self,
        _state: BlockStateId,
        world: &Arc<World>,
        hit: &ClipHitResult,
        projectile: &Projectile<'_>,
    ) {
        SpeleothemBlockBehavior::on_projectile_hit(world, hit.block_pos, projectile);
    }

    fn is_pathfindable(&self, _state: BlockStateId, _type: PathComputationType) -> bool {
        false
    }

    fn is_speleothem(&self) -> bool {
        true
    }

    fn as_fallable(&self) -> Option<&dyn Fallable> {
        Some(&self.speleothem)
    }
}
