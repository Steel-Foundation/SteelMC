use std::sync::Arc;

use steel_registry::blocks::block_state_ext::BlockStateExt;
use steel_registry::blocks::properties::{
    BlockStateProperties, BoolProperty, EnumProperty, SpeleothemThickness,
};
use steel_registry::{
    level_events, vanilla_block_tags::BlockTag, vanilla_damage_types, vanilla_entities,
    vanilla_fluids,
};
use steel_utils::{BlockPos, BlockStateId, Direction};

use super::BlockRef;
use crate::behavior::BLOCK_BEHAVIORS;
use crate::behavior::block::{EntityFallDamage, Fallable, schedule_water_tick_if_waterlogged};
use crate::behavior::context::BlockPlaceContext;
use crate::entity::SharedEntity;
use crate::entity::damage::DamageSource;
use crate::entity::entities::FallingBlockEntity;
use crate::entity::prelude::*;
use crate::entity::projectile::Projectile;
use crate::fluid::get_fluid_state;
use crate::world::{LevelReader, ScheduledTickAccess, World};

mod growth;
mod icicle;
mod pointed_dripstone;
mod sulfur_spike;

pub use icicle::IcicleBlock;
pub use pointed_dripstone::{
    PointedDripstoneBlock, find_stalactite_tip_above_cauldron, get_cauldron_fill_fluid_type,
};
pub use sulfur_spike::SulfurSpikeBlock;

const SPELEOTHEM_THICKNESS: &EnumProperty<SpeleothemThickness> =
    &BlockStateProperties::SPELEOTHEM_THICKNESS;
const VERTICAL_DIRECTION: &EnumProperty<Direction> = &BlockStateProperties::VERTICAL_DIRECTION;
const WATERLOGGED: &BoolProperty = &BlockStateProperties::WATERLOGGED;

struct SpeleothemBlockBehavior {
    block: BlockRef,
    kind: SpeleothemKind,
}

#[derive(Clone, Copy)]
enum SpeleothemKind {
    Icicle,
    PointedDripstone,
    Sulfur,
}

const STALACTITE_FALL_DELAY_TICKS: i32 = 2;
const MIN_HEIGHT_FOR_STALACTITE_DAMAGE: i32 = 6;
const MAX_STALACTITE_FALL_DAMAGE: i32 = 40;
const STALAGMITE_FALL_DISTANCE_OFFSET: f64 = 2.5;
const STALAGMITE_FALL_DAMAGE_MODIFIER: f32 = 2.0;
const MIN_TRIDENT_VELOCITY_TO_BREAK_SPELEOTHEM: f64 = 0.6;

impl Fallable for SpeleothemBlockBehavior {
    fn on_broken_after_fall(&self, world: &Arc<World>, pos: BlockPos, entity: &FallingBlockEntity) {
        if entity.is_silent() {
            return;
        }

        let sound = match self.kind {
            SpeleothemKind::Icicle => level_events::SOUND_ICICLE_LAND,
            SpeleothemKind::PointedDripstone => level_events::SOUND_POINTED_DRIPSTONE_LAND,
            SpeleothemKind::Sulfur => level_events::SOUND_SULFUR_SPIKE_LAND,
        };

        world.level_event(sound, pos, 0, None);
    }

    fn get_fall_damage_source(&self, entity: &SharedEntity) -> DamageSource {
        DamageSource::direct(
            &vanilla_damage_types::FALLING_STALACTITE,
            Arc::clone(entity),
        )
    }
}

impl SpeleothemBlockBehavior {
    fn projectile_can_break(projectile: &Projectile<'_>, world: &World, pos: BlockPos) -> bool {
        projectile.may_interact(world, pos)
            && projectile.may_break(world, pos)
            && projectile.entity_type() == &vanilla_entities::TRIDENT
            && projectile.velocity().length() > MIN_TRIDENT_VELOCITY_TO_BREAK_SPELEOTHEM
    }

    fn on_projectile_hit(world: &Arc<World>, pos: BlockPos, projectile: &Projectile<'_>) {
        if Self::projectile_can_break(projectile, world, pos) {
            world.destroy_block(pos, true);
        }
    }

    fn state_for_placement(&self, context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        let default_tip_direction = context.get_nearest_looking_vertical_direction().opposite();
        let tip_direction = self.calculate_tip_direction(
            context.world.as_ref(),
            context.place_pos(),
            default_tip_direction,
        )?;

        let merge_opposing_tips = !context.is_secondary_use_active();
        let thickness = self.calculate_thickness(
            context.world.as_ref(),
            context.place_pos(),
            tip_direction,
            merge_opposing_tips,
        );

        let state = self
            .block
            .default_state()
            .set_value(VERTICAL_DIRECTION, tip_direction)
            .set_value(
                WATERLOGGED,
                get_fluid_state(context.world, context.place_pos())
                    .is_source_of_type(&vanilla_fluids::WATER),
            );

        Some(Self::with_thickness(state, thickness))
    }

    fn can_survive(&self, state: BlockStateId, world: &dyn LevelReader, pos: BlockPos) -> bool {
        let tip_direction = state.get_value(VERTICAL_DIRECTION);
        let behind_pos = pos.relative(tip_direction.opposite());
        let behind_state = world.get_block_state(behind_pos);

        world.is_face_sturdy(behind_state, behind_pos, tip_direction)
            || (Self::is_speleothem_with_direction(behind_state, tip_direction)
                && behind_state.get_block() == self.block)
    }

    fn update_shape(
        &self,
        state: BlockStateId,
        world: &dyn ScheduledTickAccess,
        pos: BlockPos,
        direction: Direction,
    ) -> BlockStateId {
        schedule_water_tick_if_waterlogged(state, world, pos);

        if direction != Direction::Up && direction != Direction::Down {
            return state;
        }

        let tip_direction = state.get_value(VERTICAL_DIRECTION);
        if tip_direction == Direction::Down && world.has_scheduled_block_tick(pos, self.block) {
            return state;
        }

        if direction == tip_direction.opposite() && !self.can_survive(state, world, pos) {
            let delay = if tip_direction == Direction::Down {
                STALACTITE_FALL_DELAY_TICKS
            } else {
                1
            };

            let _ = world.schedule_block_tick_default(pos, self.block, delay);

            return state;
        }

        let merge_opposing_tips = Self::thickness(state) == SpeleothemThickness::TipMerge;
        let thickness = self.calculate_thickness(world, pos, tip_direction, merge_opposing_tips);

        Self::with_thickness(state, thickness)
    }

    fn tick(&self, state: BlockStateId, world: &Arc<World>, pos: BlockPos) {
        if Self::is_stalagmite(state) && !self.can_survive(state, world.as_ref(), pos) {
            world.destroy_block(pos, true);
        } else {
            Self::spawn_falling_stalactite(state, world, pos);
        }
    }

    /// Makes a speleothem block at `pos` (if any), and the other connected blocks directly below it, fall as a [`FallingBlockEntity`].
    ///
    /// These entities also deal damage. The further a connected block is below from the block at `pos`, the more damage its
    /// falling block entity deals.
    fn spawn_falling_stalactite(state: BlockStateId, world: &Arc<World>, pos: BlockPos) {
        let mut fall_pos = pos;
        let mut fall_state = state;

        while Self::is_stalactite(fall_state) {
            let entity = FallingBlockEntity::fall(world, fall_pos, fall_state);

            if Self::is_tip(fall_state, true) {
                let size = (1 + pos.y() - fall_pos.y()).max(MIN_HEIGHT_FOR_STALACTITE_DAMAGE);
                entity.set_hurts_entities(size as f32, MAX_STALACTITE_FALL_DAMAGE);

                break;
            }

            fall_pos = fall_pos.relative(Direction::Down);
            fall_state = world.get_block_state(fall_pos);
        }
    }

    fn fall_on_damage(state: BlockStateId, fall_distance: f64) -> Option<EntityFallDamage> {
        if state.get_value(VERTICAL_DIRECTION) != Direction::Up
            || Self::thickness(state) != SpeleothemThickness::Tip
        {
            return None;
        }

        Some(EntityFallDamage::new(
            fall_distance + STALAGMITE_FALL_DISTANCE_OFFSET,
            STALAGMITE_FALL_DAMAGE_MODIFIER,
            DamageSource::environment(&vanilla_damage_types::STALAGMITE),
        ))
    }

    fn calculate_tip_direction(
        &self,
        world: &dyn LevelReader,
        pos: BlockPos,
        default_tip_direction: Direction,
    ) -> Option<Direction> {
        let default_state = self
            .block
            .default_state()
            .set_value(VERTICAL_DIRECTION, default_tip_direction);

        if self.can_survive(default_state, world, pos) {
            return Some(default_tip_direction);
        }

        let opposite_tip_direction = default_tip_direction.opposite();
        let opposite_state = self
            .block
            .default_state()
            .set_value(VERTICAL_DIRECTION, opposite_tip_direction);

        self.can_survive(opposite_state, world, pos)
            .then_some(opposite_tip_direction)
    }

    fn calculate_thickness(
        &self,
        world: &dyn LevelReader,
        pos: BlockPos,
        tip_direction: Direction,
        merge_opposing_tips: bool,
    ) -> SpeleothemThickness {
        let base_direction = tip_direction.opposite();
        let in_front_state = world.get_block_state(pos.relative(tip_direction));
        if Self::is_speleothem_with_direction(in_front_state, base_direction)
            && in_front_state.get_block() == self.block
        {
            if merge_opposing_tips
                || Self::thickness(in_front_state) == SpeleothemThickness::TipMerge
            {
                return SpeleothemThickness::TipMerge;
            }

            return SpeleothemThickness::Tip;
        }

        if !Self::is_speleothem_with_direction(in_front_state, tip_direction) {
            return SpeleothemThickness::Tip;
        }

        let in_front_thickness = Self::thickness(in_front_state);
        if matches!(
            in_front_thickness,
            SpeleothemThickness::Tip | SpeleothemThickness::TipMerge
        ) {
            return SpeleothemThickness::Frustum;
        }

        let behind_state = world.get_block_state(pos.relative(base_direction));
        if !Self::is_speleothem_with_direction(behind_state, tip_direction) {
            return SpeleothemThickness::Base;
        }

        SpeleothemThickness::Middle
    }

    fn is_speleothem(state: BlockStateId) -> bool {
        let block = state.get_block();
        block.has_tag(BlockTag::SPELEOTHEMS) && BLOCK_BEHAVIORS.get_behavior(block).is_speleothem()
    }

    fn is_speleothem_with_direction(state: BlockStateId, tip_direction: Direction) -> bool {
        Self::is_speleothem(state) && state.get_value(VERTICAL_DIRECTION) == tip_direction
    }

    fn is_stalagmite(state: BlockStateId) -> bool {
        Self::is_speleothem_with_direction(state, Direction::Up)
    }

    fn is_stalactite(state: BlockStateId) -> bool {
        Self::is_speleothem_with_direction(state, Direction::Down)
    }

    fn is_stalactite_start_pos(
        state: BlockStateId,
        world: &dyn LevelReader,
        pos: BlockPos,
    ) -> bool {
        Self::is_stalactite(state)
            && world.get_block_state(pos.above()).get_block() != state.get_block()
    }

    fn find_tip(
        &self,
        speleothem_state: BlockStateId,
        world: &dyn LevelReader,
        speleothem_pos: BlockPos,
        max_search_length: i32,
        include_merged_tip: bool,
    ) -> Option<BlockPos> {
        if Self::is_tip(speleothem_state, include_merged_tip) {
            return Some(speleothem_pos);
        }

        let search_direction = speleothem_state.get_value(VERTICAL_DIRECTION);
        let mut current_pos = speleothem_pos;

        for _ in 1..max_search_length {
            current_pos = current_pos.relative(search_direction);
            let state = world.get_block_state(current_pos);

            if Self::is_tip(state, include_merged_tip) {
                return Some(current_pos);
            }

            if world.is_outside_build_height(current_pos.y())
                || state.get_block() != self.block
                || state.get_value(VERTICAL_DIRECTION) != search_direction
            {
                return None;
            }
        }

        None
    }

    fn is_tip(state: BlockStateId, include_merged_tip: bool) -> bool {
        if !Self::is_speleothem(state) {
            return false;
        }

        let thickness = Self::thickness(state);
        thickness == SpeleothemThickness::Tip
            || (include_merged_tip && thickness == SpeleothemThickness::TipMerge)
    }

    fn is_free_hanging_stalactite(state: BlockStateId) -> bool {
        Self::is_stalactite(state)
            && Self::thickness(state) == SpeleothemThickness::Tip
            && !state.get_value(WATERLOGGED)
    }

    fn thickness(state: BlockStateId) -> SpeleothemThickness {
        state.get_value(SPELEOTHEM_THICKNESS)
    }

    fn with_thickness(state: BlockStateId, thickness: SpeleothemThickness) -> BlockStateId {
        state.set_value(SPELEOTHEM_THICKNESS, thickness)
    }
}

#[cfg(test)]
mod tests;
