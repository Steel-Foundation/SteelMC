use std::sync::Arc;

use steel_macros::block_behavior;
use steel_registry::{
    blocks::{
        BlockRef,
        block_state_ext::BlockStateExt,
        properties::{BlockStateProperties, BoolProperty, EnumProperty},
    },
    vanilla_blocks, vanilla_fluids,
};
use steel_utils::{BlockPos, BlockStateId, Direction};

use crate::{
    behavior::{
        BlockBehavior, BlockPlaceContext, block::schedule_water_tick_if_waterlogged,
        blocks::AmethystBlock,
    },
    entity::projectile::Projectile,
    fluid::get_fluid_state,
    world::{ClipHitResult, LevelReader, ScheduledTickAccess, World},
};

struct CrystalClusterBlock {
    block: BlockRef,
}

const FACING: &EnumProperty<Direction> = &BlockStateProperties::FACING;
const WATERLOGGED: &BoolProperty = &BlockStateProperties::WATERLOGGED;

impl CrystalClusterBlock {
    fn get_state_for_placement(&self, context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        let pos = context.place_pos();
        let waterlogged =
            get_fluid_state(context.world, pos).is_source_of_type(&vanilla_fluids::WATER);

        let state = self
            .block
            .default_state()
            .set_value(WATERLOGGED, waterlogged)
            .set_value(FACING, context.clicked_face());

        Self::can_survive(state, context.world, pos).then_some(state)
    }

    fn update_shape(
        state: BlockStateId,
        world: &dyn ScheduledTickAccess,
        pos: BlockPos,
        direction: Direction,
    ) -> BlockStateId {
        schedule_water_tick_if_waterlogged(state, world, pos);

        if direction == state.get_value(FACING).opposite() && !Self::can_survive(state, world, pos)
        {
            vanilla_blocks::AIR.default_state()
        } else {
            state
        }
    }

    fn can_survive(state: BlockStateId, world: &dyn LevelReader, pos: BlockPos) -> bool {
        let direction = state.get_value(FACING);
        let adjacent = pos.relative(direction.opposite());

        world.is_face_sturdy(world.get_block_state(adjacent), adjacent, direction)
    }
}

/// behavior for amethyst clusters and buds
#[block_behavior]
pub struct AmethystClusterBlock {
    cluster: CrystalClusterBlock,
}

impl AmethystClusterBlock {
    /// creates a new amethyst cluster behavior
    #[must_use]
    pub const fn new(block: BlockRef) -> Self {
        Self {
            cluster: CrystalClusterBlock { block },
        }
    }
}

impl BlockBehavior for AmethystClusterBlock {
    fn get_state_for_placement(&self, context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        self.cluster.get_state_for_placement(context)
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
        CrystalClusterBlock::update_shape(state, world, pos, direction)
    }

    fn can_survive(&self, state: BlockStateId, world: &dyn LevelReader, pos: BlockPos) -> bool {
        CrystalClusterBlock::can_survive(state, world, pos)
    }

    fn on_projectile_hit(
        &self,
        _state: BlockStateId,
        world: &Arc<World>,
        hit: &ClipHitResult,
        _projectile: &Projectile<'_>,
    ) {
        AmethystBlock::play_projectile_hit_sound(world, hit.block_pos);
    }
}

/// behavior for ice crystals
#[block_behavior]
pub struct IceCrystalBlock {
    cluster: CrystalClusterBlock,
}

impl IceCrystalBlock {
    /// creates a new ice crystal behavior
    #[must_use]
    pub const fn new(block: BlockRef) -> Self {
        Self {
            cluster: CrystalClusterBlock { block },
        }
    }
}

impl BlockBehavior for IceCrystalBlock {
    fn get_state_for_placement(&self, context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        self.cluster.get_state_for_placement(context)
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
        CrystalClusterBlock::update_shape(state, world, pos, direction)
    }

    fn can_survive(&self, state: BlockStateId, world: &dyn LevelReader, pos: BlockPos) -> bool {
        CrystalClusterBlock::can_survive(state, world, pos)
    }
}

#[cfg(test)]
mod tests {
    use steel_registry::item_stack::ItemStack;
    use steel_registry::{init_vanilla_registry, vanilla_items};
    use steel_utils::types::UpdateFlags;

    use super::*;
    use crate::behavior::{BlockItem, InteractionResult, init_behaviors};
    use crate::test_support::fresh_loaded_test_world;

    #[test]
    fn ice_crystal_follows_its_support_and_waterlogs_only_in_source_water() {
        init_vanilla_registry();
        init_behaviors();
        let fixture = fresh_loaded_test_world("ice_crystal_support");
        let world = &fixture.world;
        let support = BlockPos::new(8, 64, 8);
        let pos = support.east();
        assert!(world.set_block(
            support,
            vanilla_blocks::STONE.default_state(),
            UpdateFlags::UPDATE_NONE
        ));

        let water = vanilla_blocks::WATER.default_state();
        let flowing = water.set_value(&BlockStateProperties::LEVEL, 1);
        let item = BlockItem::new(&vanilla_blocks::ICE_CRYSTAL);
        for (fluid, waterlogged) in [(flowing, false), (water, true)] {
            assert!(world.set_block(pos, fluid, UpdateFlags::UPDATE_NONE));
            let mut stack = ItemStack::new(&vanilla_items::ICE_CRYSTAL);
            let context = BlockPlaceContext::directional(
                world,
                pos,
                Direction::Down,
                &mut stack,
                Direction::East,
            );
            assert_eq!(item.place(context), InteractionResult::Success);
            let crystal = world.get_block_state(pos);
            assert_eq!(crystal.get_value(FACING), Direction::East);
            assert_eq!(crystal.get_value(WATERLOGGED), waterlogged);
        }

        assert!(world.set_block(
            support,
            vanilla_blocks::AIR.default_state(),
            UpdateFlags::UPDATE_ALL
        ));
        assert_eq!(world.get_block_state(pos), water);
        assert!(world.has_scheduled_fluid_tick(pos, &vanilla_fluids::WATER));
    }
}
