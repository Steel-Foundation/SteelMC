use std::sync::{Arc, Weak};

use steel_macros::block_behavior;
use steel_registry::block_entity_type::BlockEntityTypeRef;
use steel_registry::blocks::properties::{
    BlockStateProperties, BoolProperty, Direction, EnumProperty,
};
use steel_registry::blocks::{BlockRef, block_state_ext::BlockStateExt as _};
use steel_registry::fluid::FluidState;
use steel_registry::recipe::{SingleItemRecipeInput, vanilla_recipe_types};
use steel_registry::vanilla_damage_types;
use steel_registry::{
    REGISTRY, level_events, sound_events, vanilla_block_entity_types, vanilla_block_tags::BlockTag,
    vanilla_blocks, vanilla_custom_stats, vanilla_fluids, vanilla_game_events,
    vanilla_item_tags::ItemTag,
};
use steel_utils::{
    BlockPos, BlockStateId, Downcast as _,
    types::{InteractionHand, UpdateFlags},
};

use crate::behavior::block::schedule_water_tick_if_waterlogged;
use crate::entity::EntityCast as _;
use crate::entity::Living;
use crate::player::Player;
use crate::{
    behavior::{
        BlockBehavior, BlockPlaceContext, InteractionResult, InventoryAccess,
        block::{BlockEntityCreation, schedule_placed_liquid_tick},
        context::BlockHitResult,
    },
    block_entity::{BLOCK_ENTITIES, BlockEntityTicker, entities::CampfireBlockEntity},
    entity::{Entity, InsideBlockEffectCollector, damage::DamageSource, projectile::Projectile},
    world::{
        ClipHitResult, LevelAccessor, ScheduledTickAccess, World, game_event::GameEventContext,
    },
};

/// Behavior for campfires and soul campfires.
///
/// Client-local smoke particles remain client work; cooking is server-owned here.
#[block_behavior]
pub struct CampfireBlock {
    block: BlockRef,
    #[json_arg(value, json = "spawn_particles")]
    _spawn_particles: bool,
    #[json_arg(value, json = "fire_damage")]
    fire_damage: i32,
}

const HORIZONTAL_FACING: &EnumProperty<Direction> = &BlockStateProperties::HORIZONTAL_FACING;
const LIT: &BoolProperty = &BlockStateProperties::LIT;
const SIGNAL_FIRE: &BoolProperty = &BlockStateProperties::SIGNAL_FIRE;
const WATERLOGGED: &BoolProperty = &BlockStateProperties::WATERLOGGED;

impl CampfireBlock {
    /// Creates a campfire block behavior.
    #[must_use]
    pub const fn new(block: BlockRef, spawn_particles: bool, fire_damage: i32) -> Self {
        Self {
            block,
            _spawn_particles: spawn_particles,
            fire_damage,
        }
    }

    #[must_use]
    fn contact_damage_amount(&self, state: BlockStateId, is_living_entity: bool) -> Option<f32> {
        if state.get_value(LIT) && is_living_entity {
            Some(self.fire_damage as f32)
        } else {
            None
        }
    }

    fn is_smoke_source(state: BlockStateId) -> bool {
        state.get_block() == &vanilla_blocks::HAY_BLOCK
    }

    fn placement_state(
        &self,
        waterlogged: bool,
        below_state: BlockStateId,
        facing: Direction,
    ) -> BlockStateId {
        self.block
            .default_state()
            .set_value(WATERLOGGED, waterlogged)
            .set_value(SIGNAL_FIRE, Self::is_smoke_source(below_state))
            .set_value(LIT, !waterlogged)
            .set_value(HORIZONTAL_FACING, facing)
    }

    fn projectile_lit_state(
        state: BlockStateId,
        projectile_is_on_fire: bool,
        may_interact: bool,
    ) -> Option<BlockStateId> {
        (projectile_is_on_fire
            && may_interact
            && !state.get_value(LIT)
            && !state.get_value(WATERLOGGED))
        .then(|| state.set_value(LIT, true))
    }

    /// Whether `state` is a lit campfire or soul campfire.
    #[must_use]
    pub fn is_lit_campfire(state: BlockStateId) -> bool {
        state.get_block().has_tag(BlockTag::CAMPFIRES) && state.try_get_value(LIT) == Some(true)
    }

    /// The shared part of putting out a campfire (shovels, water potions,
    /// water flowing in).
    pub fn douse(source: Option<&dyn Entity>, level: &dyn LevelAccessor, pos: BlockPos) {
        level.game_event(
            &vanilla_game_events::BLOCK_CHANGE,
            pos,
            &GameEventContext::new(source, None),
        );
    }
}

impl BlockBehavior for CampfireBlock {
    fn get_state_for_placement(&self, context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        let waterlogged = context.is_water_source();
        let below_state = context.world.get_block_state(context.place_pos().below());
        Some(self.placement_state(waterlogged, below_state, context.horizontal_direction()))
    }

    fn use_item_on(
        &self,
        state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        player: &Player,
        _hand: InteractionHand,
        _hit_result: &BlockHitResult,
        inv: &mut InventoryAccess,
    ) -> InteractionResult {
        if let Some(block_entity) = world.get_block_entity(pos)
            && let Some(campfire) = block_entity.downcast_ref::<CampfireBlockEntity>()
        {
            let accepted = inv.with_item(|stack| {
                REGISTRY
                    .recipes
                    .find_match(
                        &vanilla_recipe_types::CAMPFIRE_COOKING,
                        &SingleItemRecipeInput::new(stack.clone()),
                    )
                    .is_some()
            });
            if accepted {
                let item = inv.with_item(|stack| stack.copy_with_count(1));
                if !campfire.place_food(player, item) {
                    return InteractionResult::Consume;
                }
                if !player.has_infinite_materials() {
                    inv.with_item(|stack| stack.shrink(1));
                }
                player.award_custom_stat(&vanilla_custom_stats::INTERACT_WITH_CAMPFIRE);
                return InteractionResult::SuccessServer;
            }
        }

        let douses = inv.with_item(|stack| stack.item().has_tag(ItemTag::DOUSES_CAMPFIRES));
        if douses && state.get_value(LIT) {
            world.level_event(level_events::SOUND_EXTINGUISH_FIRE, pos, 0, None);
            Self::douse(Some(player), world, pos);
            world.set_block(pos, state.set_value(LIT, false), UpdateFlags::UPDATE_ALL);
            let infinite_materials = player.has_infinite_materials();
            inv.with_item(|stack| {
                stack.hurt_and_break(1, infinite_materials);
            });
            return InteractionResult::Success;
        }

        InteractionResult::TryEmptyHandInteraction
    }

    fn update_shape(
        &self,
        state: BlockStateId,
        world: &dyn ScheduledTickAccess,
        pos: BlockPos,
        direction: Direction,
        _neighbor_pos: BlockPos,
        neighbor_state: BlockStateId,
    ) -> BlockStateId {
        schedule_water_tick_if_waterlogged(state, world, pos);

        if direction == Direction::Down {
            state.set_value(SIGNAL_FIRE, Self::is_smoke_source(neighbor_state))
        } else {
            state
        }
    }

    fn on_projectile_hit(
        &self,
        state: BlockStateId,
        world: &Arc<World>,
        hit: &ClipHitResult,
        projectile: &Projectile<'_>,
    ) {
        let Some(lit_state) = Self::projectile_lit_state(
            state,
            projectile.is_on_fire(),
            projectile.may_interact(world, hit.block_pos),
        ) else {
            return;
        };
        world.set_block(hit.block_pos, lit_state, UpdateFlags::UPDATE_ALL_IMMEDIATE);
    }

    fn entity_inside(
        &self,
        state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        entity: &dyn Entity,
        effect_collector: &mut InsideBlockEffectCollector,
        is_precise: bool,
    ) {
        if let Some(damage) = self.contact_damage_amount(state, entity.is_type::<Living<'_>>()) {
            entity.hurt(
                world,
                &DamageSource::environment(&vanilla_damage_types::CAMPFIRE),
                damage,
            );
        }

        self.default_entity_inside(state, world, pos, entity, effect_collector, is_precise);
    }

    fn place_liquid(
        &self,
        level: &dyn LevelAccessor,
        pos: BlockPos,
        state: BlockStateId,
        fluid_state: FluidState,
    ) -> bool {
        if state.try_get_value(WATERLOGGED) != Some(false)
            || fluid_state.fluid_id != &vanilla_fluids::WATER
        {
            return false;
        }

        if state.get_value(LIT) {
            level.play_block_sound(
                &sound_events::ENTITY_GENERIC_EXTINGUISH_FIRE,
                pos,
                1.0,
                1.0,
                None,
            );
            Self::douse(None, level, pos);
        }

        level.set_block_state(
            pos,
            state.set_value(WATERLOGGED, true).set_value(LIT, false),
            UpdateFlags::UPDATE_ALL,
        );
        schedule_placed_liquid_tick(level, pos, fluid_state);
        true
    }

    fn new_block_entity(
        &self,
        level: Weak<World>,
        pos: BlockPos,
        state: BlockStateId,
    ) -> BlockEntityCreation {
        BlockEntityCreation::from_registered_factory(BLOCK_ENTITIES.create(
            &vanilla_block_entity_types::CAMPFIRE,
            level,
            pos,
            state,
        ))
    }

    fn get_block_entity_ticker(
        &self,
        _world: &Arc<World>,
        _state: BlockStateId,
        block_entity_type: BlockEntityTypeRef,
    ) -> Option<BlockEntityTicker> {
        BlockEntityTicker::for_matching_entity_tick(
            block_entity_type,
            &vanilla_block_entity_types::CAMPFIRE,
        )
    }
}

#[cfg(test)]
mod tests {
    use steel_registry::{
        blocks::block_state_ext::BlockStateExt, init_vanilla_registry, vanilla_blocks,
    };

    use super::*;
    use crate::test_support::TestLevel;

    #[test]
    fn lit_campfire_damages_living_entities() {
        init_vanilla_registry();
        let campfire = CampfireBlock::new(&vanilla_blocks::CAMPFIRE, true, 1);
        let state = vanilla_blocks::CAMPFIRE
            .default_state()
            .set_value(LIT, true);

        assert_eq!(campfire.contact_damage_amount(state, true), Some(1.0));
    }

    #[test]
    fn unlit_campfire_does_not_damage_entities() {
        init_vanilla_registry();
        let campfire = CampfireBlock::new(&vanilla_blocks::CAMPFIRE, true, 1);
        let state = vanilla_blocks::CAMPFIRE
            .default_state()
            .set_value(LIT, false);

        assert_eq!(campfire.contact_damage_amount(state, true), None);
    }

    #[test]
    fn campfire_does_not_damage_non_living_entities() {
        init_vanilla_registry();
        let campfire = CampfireBlock::new(&vanilla_blocks::SOUL_CAMPFIRE, false, 2);
        let state = vanilla_blocks::SOUL_CAMPFIRE
            .default_state()
            .set_value(LIT, true);

        assert_eq!(campfire.contact_damage_amount(state, false), None);
    }

    #[test]
    fn burning_projectile_lights_only_dry_unlit_campfires() {
        init_vanilla_registry();

        let unlit = vanilla_blocks::CAMPFIRE
            .default_state()
            .set_value(LIT, false)
            .set_value(WATERLOGGED, false);
        let lit = unlit.set_value(LIT, true);
        let waterlogged = unlit.set_value(WATERLOGGED, true);

        assert_eq!(
            CampfireBlock::projectile_lit_state(unlit, true, true),
            Some(lit)
        );
        assert_eq!(
            CampfireBlock::projectile_lit_state(unlit, false, true),
            None
        );
        assert_eq!(
            CampfireBlock::projectile_lit_state(unlit, true, false),
            None
        );
        assert_eq!(CampfireBlock::projectile_lit_state(lit, true, true), None);
        assert_eq!(
            CampfireBlock::projectile_lit_state(waterlogged, true, true),
            None
        );
    }

    #[test]
    fn placement_state_sets_facing_and_signal_fire() {
        init_vanilla_registry();
        let campfire = CampfireBlock::new(&vanilla_blocks::CAMPFIRE, true, 1);

        let state = campfire.placement_state(
            false,
            vanilla_blocks::HAY_BLOCK.default_state(),
            Direction::East,
        );

        assert_eq!(state.get_value(HORIZONTAL_FACING), Direction::East);
        assert!(state.get_value(SIGNAL_FIRE));
        assert!(state.get_value(LIT));
        assert!(!state.get_value(WATERLOGGED));
    }

    #[test]
    fn update_shape_recomputes_signal_fire_from_below() {
        init_vanilla_registry();
        let campfire = CampfireBlock::new(&vanilla_blocks::CAMPFIRE, true, 1);
        let level = TestLevel::default();
        let state = vanilla_blocks::CAMPFIRE
            .default_state()
            .set_value(SIGNAL_FIRE, false)
            .set_value(WATERLOGGED, false);

        let updated = campfire.update_shape(
            state,
            &level,
            BlockPos::ZERO,
            Direction::Down,
            BlockPos::ZERO.below(),
            vanilla_blocks::HAY_BLOCK.default_state(),
        );

        assert!(updated.get_value(SIGNAL_FIRE));
    }

    #[test]
    fn water_placement_extinguishes_lit_campfire() {
        init_vanilla_registry();
        let level = TestLevel::default();
        let campfire = CampfireBlock::new(&vanilla_blocks::CAMPFIRE, true, 1);
        let state = vanilla_blocks::CAMPFIRE
            .default_state()
            .set_value(LIT, true)
            .set_value(WATERLOGGED, false);
        let pos = BlockPos::new(1, 2, 3);

        assert!(campfire.place_liquid(
            &level,
            pos,
            state,
            FluidState::source(&vanilla_fluids::WATER),
        ));

        let placed = level
            .last_placed_state()
            .expect("campfire should be updated");
        assert!(!placed.get_value(LIT));
        assert!(placed.get_value(WATERLOGGED));
        assert_eq!(
            level
                .block_sounds
                .borrow()
                .iter()
                .map(|sound| sound.sound)
                .collect::<Vec<_>>(),
            vec![&sound_events::ENTITY_GENERIC_EXTINGUISH_FIRE]
        );
        assert_eq!(
            level
                .scheduled_fluid_ticks
                .borrow()
                .iter()
                .map(|tick| (tick.pos, tick.fluid, tick.delay))
                .collect::<Vec<_>>(),
            vec![(pos, &vanilla_fluids::WATER, 5)]
        );
        assert_eq!(
            level
                .game_events
                .borrow()
                .iter()
                .map(|event| event.event)
                .collect::<Vec<_>>(),
            vec![&vanilla_game_events::BLOCK_CHANGE]
        );
        assert_eq!(level.game_events.borrow()[0].affected_state, None);
    }

    #[test]
    fn is_lit_campfire_accepts_only_lit_campfires() {
        init_vanilla_registry();

        let campfire = vanilla_blocks::CAMPFIRE.default_state();
        let soul_campfire = vanilla_blocks::SOUL_CAMPFIRE.default_state();

        assert!(CampfireBlock::is_lit_campfire(
            campfire.set_value(LIT, true)
        ));
        assert!(!CampfireBlock::is_lit_campfire(
            campfire.set_value(LIT, false)
        ));
        assert!(CampfireBlock::is_lit_campfire(
            soul_campfire.set_value(LIT, true)
        ));
        assert!(!CampfireBlock::is_lit_campfire(
            vanilla_blocks::CANDLE.default_state().set_value(LIT, true)
        ));
    }

    #[test]
    fn douse_emits_block_change_without_touching_the_block() {
        init_vanilla_registry();
        let level = TestLevel::default();
        let pos = BlockPos::new(1, 2, 3);

        CampfireBlock::douse(None, &level, pos);

        assert!(level.last_placed_state().is_none());
        let events = level.game_events.borrow();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event, &vanilla_game_events::BLOCK_CHANGE);
        assert_eq!(events[0].pos, pos);
        assert_eq!(events[0].source_entity_id, None);
        assert_eq!(events[0].affected_state, None);
    }
}
