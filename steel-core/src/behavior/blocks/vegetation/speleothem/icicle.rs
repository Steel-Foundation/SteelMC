use std::sync::Arc;

use steel_macros::block_behavior;
use steel_registry::blocks::BlockRef;
use steel_registry::blocks::block_state_ext::BlockStateExt;
use steel_registry::blocks::properties::{BlockStateProperties, BoolProperty};
use steel_registry::vanilla_block_tags::BlockTag;
use steel_utils::{BlockPos, BlockStateId, Direction};

use super::{SpeleothemBlockBehavior, SpeleothemKind};
use crate::behavior::block::{BlockBehavior, EntityFallDamage, EntityFallOnContext, Fallable};
use crate::behavior::context::BlockPlaceContext;
use crate::chunk::light::LightLayer;
use crate::entity::ai::path::PathComputationType;
use crate::entity::projectile::Projectile;
use crate::world::{ClipHitResult, LevelReader, ScheduledTickAccess, World};

const ATTACHED: &BoolProperty = &BlockStateProperties::ATTACHED;
const MAX_LIGHT_LEVEL_BEFORE_MELTING: u8 = 4;
const MELTING_BLOCK_RANGE_BELOW: i32 = 2;
pub(super) const MAX_GROWTH_LENGTH: i32 = 4;

/// a speleothem that grows from packed ice and melts near heat or block light
#[block_behavior]
pub struct IcicleBlock {
    speleothem: SpeleothemBlockBehavior,
}

impl IcicleBlock {
    /// creates an icicle block behavior
    #[must_use]
    pub const fn new(block: BlockRef) -> Self {
        Self {
            speleothem: SpeleothemBlockBehavior {
                block,
                kind: SpeleothemKind::Icicle,
            },
        }
    }

    fn is_start_pos(state: BlockStateId, world: &World, pos: BlockPos) -> bool {
        SpeleothemBlockBehavior::is_stalactite_start_pos(state, world, pos)
            || (SpeleothemBlockBehavior::is_stalagmite(state)
                && world.get_block_state(pos.below()).get_block() != state.get_block())
    }

    pub(super) fn would_melt(world: &World, pos: BlockPos) -> bool {
        world.dimension_type.water_evaporates
            || world.light_value_at(LightLayer::Block, pos) > MAX_LIGHT_LEVEL_BEFORE_MELTING
            || (1..=MELTING_BLOCK_RANGE_BELOW).any(|distance| {
                world
                    .get_block_state(pos.below_n(distance))
                    .get_block()
                    .has_tag(BlockTag::MELTS_ICICLE_ABOVE)
            })
    }
}

impl BlockBehavior for IcicleBlock {
    fn can_survive(&self, state: BlockStateId, world: &dyn LevelReader, pos: BlockPos) -> bool {
        self.speleothem.can_survive(state, world, pos)
    }

    fn get_state_for_placement(&self, context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        let state = self.speleothem.state_for_placement(context)?;
        let attached = Self::is_start_pos(state, context.world, context.place_pos());

        Some(state.set_value(ATTACHED, attached))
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
        if Self::is_start_pos(state, world, pos) || !Self::would_melt(world, pos) {
            self.speleothem.random_tick(state, world, pos);

            return;
        }

        if SpeleothemBlockBehavior::is_stalagmite(state)
            || (SpeleothemBlockBehavior::is_tip(state, true)
                && !world.get_block_state(pos.below()).is_air())
        {
            world.destroy_block(pos, true);
        } else {
            SpeleothemBlockBehavior::spawn_falling_stalactite(state, world, pos);
        }
    }

    fn fall_on(
        &self,
        state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        context: EntityFallOnContext<'_>,
    ) -> Option<EntityFallDamage> {
        SpeleothemBlockBehavior::fall_on_damage(state, context.fall_distance)
            .or_else(|| self.default_fall_on(state, world, pos, context))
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

#[cfg(test)]
mod tests;
