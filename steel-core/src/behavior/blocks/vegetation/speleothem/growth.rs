use std::sync::Arc;

use rand::RngExt;

use steel_registry::blocks::block_state_ext::BlockStateExt;
use steel_registry::blocks::properties::SpeleothemThickness;
use steel_registry::{vanilla_blocks, vanilla_fluids};
use steel_utils::{BlockPos, BlockStateId, Direction, types::UpdateFlags};

use super::pointed_dripstone::{
    LAVA_TRANSFER_PROBABILITY_PER_RANDOM_TICK, WATER_TRANSFER_PROBABILITY_PER_RANDOM_TICK,
};
use super::{
    BlockRef, IcicleBlock, SPELEOTHEM_THICKNESS, SpeleothemBlockBehavior, SpeleothemKind,
    VERTICAL_DIRECTION, WATERLOGGED, icicle,
};
use crate::fluid::{FluidStateExt as _, get_fluid_state};
use crate::world::{LevelReader, World};

const GROWTH_PROBABILITY_PER_RANDOM_TICK: f32 = 0.011_377_778;
const POINTED_DRIPSTONE_MAX_GROWTH_LENGTH: i32 = 7;
const SULFUR_SPIKE_MAX_GROWTH_LENGTH: i32 = 2;
const MAX_STALAGMITE_SEARCH_RANGE_WHEN_GROWING: i32 = 10;

impl SpeleothemBlockBehavior {
    pub(super) fn random_tick(&self, state: BlockStateId, world: &Arc<World>, pos: BlockPos) {
        let mut rng = rand::rng();
        if matches!(self.kind, SpeleothemKind::PointedDripstone) {
            let random_value = rng.random::<f32>();
            if (random_value <= WATER_TRANSFER_PROBABILITY_PER_RANDOM_TICK
                || random_value <= LAVA_TRANSFER_PROBABILITY_PER_RANDOM_TICK)
                && Self::is_stalactite_start_pos(state, world.as_ref(), pos)
            {
                self.maybe_transfer_fluid(state, world, pos, random_value);
            }
        }

        if rng.random::<f32>() < GROWTH_PROBABILITY_PER_RANDOM_TICK
            && Self::is_stalactite_start_pos(state, world.as_ref(), pos)
        {
            self.grow_stalactite_or_stalagmite_if_possible(state, world, pos, &mut rng);
        }
    }

    pub(super) fn grow_stalactite_or_stalagmite_if_possible<R: RngExt + ?Sized>(
        &self,
        stalactite_start_state: BlockStateId,
        world: &Arc<World>,
        stalactite_start_pos: BlockPos,
        rng: &mut R,
    ) {
        if !self.can_grow(world.as_ref(), stalactite_start_pos) {
            return;
        }

        let max_growth_length = match self.kind {
            SpeleothemKind::Icicle => icicle::MAX_GROWTH_LENGTH,
            SpeleothemKind::PointedDripstone => POINTED_DRIPSTONE_MAX_GROWTH_LENGTH,
            SpeleothemKind::Sulfur => SULFUR_SPIKE_MAX_GROWTH_LENGTH,
        };

        let Some(stalactite_tip_pos) = self.find_tip(
            stalactite_start_state,
            world.as_ref(),
            stalactite_start_pos,
            max_growth_length,
            false,
        ) else {
            return;
        };

        let stalactite_tip_state = world.get_block_state(stalactite_tip_pos);
        if !Self::is_free_hanging_stalactite(stalactite_tip_state)
            || !self.can_tip_grow(stalactite_tip_state, world, stalactite_tip_pos)
        {
            return;
        }

        if matches!(self.kind, SpeleothemKind::Icicle) || rng.random::<bool>() {
            self.grow(world, stalactite_tip_pos, Direction::Down);
        } else {
            self.grow_stalagmite_below(world, stalactite_tip_pos);
        }
    }

    fn can_grow(&self, world: &World, pos: BlockPos) -> bool {
        if world.get_block_state(pos.above()).get_block() != self.block_to_grow_on() {
            return false;
        }

        match self.kind {
            SpeleothemKind::Icicle => {
                !IcicleBlock::would_melt(world, pos)
                    && Self::is_stalactite(world.get_block_state(pos))
            }
            SpeleothemKind::PointedDripstone => world
                .get_block_state(pos.above_n(2))
                .get_fluid_state()
                .is_source_of_type(&vanilla_fluids::WATER),
            SpeleothemKind::Sulfur => true,
        }
    }

    fn block_to_grow_on(&self) -> BlockRef {
        match self.kind {
            SpeleothemKind::Icicle => &vanilla_blocks::PACKED_ICE,
            SpeleothemKind::PointedDripstone => &vanilla_blocks::DRIPSTONE_BLOCK,
            SpeleothemKind::Sulfur => &vanilla_blocks::SULFUR,
        }
    }

    fn can_tip_grow(&self, tip_state: BlockStateId, world: &Arc<World>, tip_pos: BlockPos) -> bool {
        let grow_direction = tip_state.get_value(VERTICAL_DIRECTION);
        let grow_pos = tip_pos.relative(grow_direction);
        let state_at_grow_pos = world.get_block_state(grow_pos);
        if state_at_grow_pos.has_fluid() {
            return false;
        }

        state_at_grow_pos.is_air()
            || self.is_unmerged_tip_with_direction(state_at_grow_pos, grow_direction.opposite())
    }

    fn is_unmerged_tip_with_direction(
        &self,
        state: BlockStateId,
        tip_direction: Direction,
    ) -> bool {
        Self::is_tip(state, false)
            && state.get_block() == self.block
            && state.get_value(VERTICAL_DIRECTION) == tip_direction
    }

    fn grow(&self, world: &Arc<World>, grow_from_pos: BlockPos, grow_to_direction: Direction) {
        let target_pos = grow_from_pos.relative(grow_to_direction);
        let existing_state_at_target_pos = world.get_block_state(target_pos);

        if !matches!(self.kind, SpeleothemKind::Icicle)
            && self.is_unmerged_tip_with_direction(
                existing_state_at_target_pos,
                grow_to_direction.opposite(),
            )
        {
            self.create_merged_tips(existing_state_at_target_pos, world, target_pos);
            return;
        }

        if existing_state_at_target_pos.is_air()
            || existing_state_at_target_pos.get_block() == &vanilla_blocks::WATER
        {
            self.create_speleothem(
                world,
                target_pos,
                grow_to_direction,
                SpeleothemThickness::Tip,
            );
        }
    }

    fn create_speleothem(
        &self,
        world: &Arc<World>,
        pos: BlockPos,
        direction: Direction,
        thickness: SpeleothemThickness,
    ) {
        let waterlogged = get_fluid_state(world, pos).is_source_of_type(&vanilla_fluids::WATER);
        let state = self
            .block
            .default_state()
            .set_value(VERTICAL_DIRECTION, direction)
            .set_value(SPELEOTHEM_THICKNESS, thickness)
            .set_value(WATERLOGGED, waterlogged);

        world.set_block(pos, state, UpdateFlags::UPDATE_ALL);
    }

    fn create_merged_tips(&self, tip_state: BlockStateId, world: &Arc<World>, tip_pos: BlockPos) {
        let (stalactite_pos, stalagmite_pos) =
            if tip_state.get_value(VERTICAL_DIRECTION) == Direction::Up {
                (tip_pos.above(), tip_pos)
            } else {
                (tip_pos, tip_pos.below())
            };

        self.create_speleothem(
            world,
            stalactite_pos,
            Direction::Down,
            SpeleothemThickness::TipMerge,
        );

        self.create_speleothem(
            world,
            stalagmite_pos,
            Direction::Up,
            SpeleothemThickness::TipMerge,
        );
    }

    fn grow_stalagmite_below(&self, world: &Arc<World>, pos_above_stalagmite: BlockPos) {
        let mut pos = pos_above_stalagmite;
        for _ in 0..MAX_STALAGMITE_SEARCH_RANGE_WHEN_GROWING {
            pos = pos.below();
            let state = world.get_block_state(pos);

            if state.has_fluid() {
                return;
            }

            if self.is_unmerged_tip_with_direction(state, Direction::Up)
                && self.can_tip_grow(state, world, pos)
            {
                self.grow(world, pos, Direction::Up);
                return;
            }

            let placement_state = self
                .block
                .default_state()
                .set_value(VERTICAL_DIRECTION, Direction::Up);

            if self.can_survive(placement_state, world.as_ref(), pos)
                && !Self::is_water_at(world, pos.below())
            {
                self.grow(world, pos.below(), Direction::Up);
                return;
            }

            if self.blocks_stalagmite_scan(world.as_ref(), pos, state) {
                return;
            }
        }
    }

    fn is_water_at(world: &Arc<World>, pos: BlockPos) -> bool {
        world.get_block_state(pos).get_fluid_state().is_water()
    }

    fn blocks_stalagmite_scan(
        &self,
        world: &dyn LevelReader,
        pos: BlockPos,
        state: BlockStateId,
    ) -> bool {
        match self.kind {
            SpeleothemKind::PointedDripstone => !Self::can_drip_through(world, pos, state),
            SpeleothemKind::Icicle | SpeleothemKind::Sulfur => false,
        }
    }
}
