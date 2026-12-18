//! Decorated pot block behavior (vanilla `DecoratedPotBlock`).

use std::sync::{Arc, Weak};

use glam::DVec3;

use steel_macros::block_behavior;
use steel_protocol::packets::game::SoundSource;
use steel_registry::blocks::BlockRef;
use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::blocks::properties::{BlockStateProperties, BoolProperty, EnumProperty};
use steel_registry::data_components::vanilla_components::ItemStackTemplate;
use steel_registry::item_stack::ItemStack;
use steel_registry::particle_type::ParticleData;
use steel_registry::stat::vanilla_stat_types;
use steel_registry::vanilla_enchantment_tags::EnchantmentTag;
use steel_registry::vanilla_item_tags::ItemTag;
use steel_registry::{
    REGISTRY, sound_events, vanilla_block_entity_types, vanilla_game_events, vanilla_particle_types,
};
use steel_utils::types::{InteractionHand, UpdateFlags};
use steel_utils::{BlockPos, BlockStateId, Direction, Downcast as _, Identifier};

use crate::behavior::InventoryAccess;
use crate::behavior::block::{
    BlockBehavior, BlockEntityCreation, BlockLootContext, schedule_water_tick_if_waterlogged,
};
use crate::behavior::context::{BlockHitResult, BlockPlaceContext, InteractionResult};
use crate::block_entity::entities::{DecoratedPotBlockEntity, WobbleStyle};
use crate::block_entity::{BLOCK_ENTITIES, BlockEntity as _, SharedBlockEntity};
use crate::enchantment_helper;
use crate::entity::ai::path::PathComputationType;
use crate::entity::projectile::Projectile;
use crate::inventory::container::calculate_redstone_signal_from_containers;
use crate::inventory::lock::{ContainerLockGuard, ContainerRef};
use crate::loot::{DynamicDrop, OperationResult};
use crate::player::Player;
use crate::world::game_event::GameEventContext;
use crate::world::{ClipHitResult, ScheduledTickAccess, World};

const HORIZONTAL_FACING: &EnumProperty<Direction> = &BlockStateProperties::HORIZONTAL_FACING;
const WATERLOGGED: &BoolProperty = &BlockStateProperties::WATERLOGGED;
const CRACKED: &BoolProperty = &BlockStateProperties::CRACKED;

/// Name of the dynamic drop the loot table selects when a cracked pot breaks.
const SHERDS_DYNAMIC_DROP_ID: Identifier = Identifier::vanilla_static("sherds");

/// Behavior for decorated pots.
#[block_behavior]
pub struct DecoratedPotBlock {
    block: BlockRef,
}

impl DecoratedPotBlock {
    /// Creates a new decorated pot block behavior.
    #[must_use]
    pub const fn new(block: BlockRef) -> Self {
        Self { block }
    }

    fn pot(block_entity: &SharedBlockEntity) -> Option<&DecoratedPotBlockEntity> {
        block_entity.downcast_ref::<DecoratedPotBlockEntity>()
    }

    /// The pot's stack, unpacking pending loot as vanilla `getTheItem` does.
    fn pot_item(pot: &DecoratedPotBlockEntity) -> Option<ItemStack> {
        let container = pot.container_ref()?;
        match ContainerLockGuard::lock_all(&[&container]) {
            Ok(guard) => Some(guard.get(container.container_id())?.get_item(0).clone()),
            Err(error) => {
                log::error!(
                    "Could not unpack decorated pot loot at {:?}: {error}",
                    pot.get_block_pos()
                );
                None
            }
        }
    }

    /// Stores `inserted` in an empty pot or grows its stack by one, returning
    /// the resulting fill fraction for the insert sound's pitch.
    fn insert_into_pot(pot: &DecoratedPotBlockEntity, inserted: ItemStack) -> Option<f32> {
        let container = pot.container_ref()?;
        let mut guard = ContainerLockGuard::lock_all(&[&container]).ok()?;
        let slot = &mut guard.get_mut(container.container_id())?.items_mut()[0];
        if slot.is_empty() {
            *slot = inserted;
        } else {
            slot.grow(1);
        }
        Some(slot.count() as f32 / slot.max_stack_size() as f32)
    }
}

impl BlockBehavior for DecoratedPotBlock {
    fn update_shape(
        &self,
        state: BlockStateId,
        world: &dyn ScheduledTickAccess,
        pos: BlockPos,
        _direction: Direction,
        _neighbor_pos: BlockPos,
        _neighbor_state: BlockStateId,
    ) -> BlockStateId {
        schedule_water_tick_if_waterlogged(state, world, pos);
        state
    }

    fn get_state_for_placement(&self, context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        Some(
            self.block
                .default_state()
                .set_value(HORIZONTAL_FACING, context.horizontal_direction())
                .set_value(WATERLOGGED, context.is_water_source())
                .set_value(CRACKED, false),
        )
    }

    fn use_item_on(
        &self,
        _state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        player: &Player,
        _hand: InteractionHand,
        _hit_result: &BlockHitResult,
        inv: &mut InventoryAccess,
    ) -> InteractionResult {
        let Some(block_entity) = world.get_block_entity(pos) else {
            return InteractionResult::Pass;
        };
        let Some(pot) = Self::pot(&block_entity) else {
            return InteractionResult::Pass;
        };
        let Some(pot_item) = Self::pot_item(pot) else {
            return InteractionResult::Pass;
        };

        let can_insert = inv.with_item(|held| {
            !held.is_empty()
                && (pot_item.is_empty()
                    || ItemStack::is_same_item_same_components(&pot_item, held)
                        && pot_item.count() < pot_item.max_stack_size())
        });
        if !can_insert {
            return InteractionResult::TryEmptyHandInteraction;
        }

        pot.wobble(world, WobbleStyle::Positive);
        let has_infinite_materials = player.has_infinite_materials();
        let inserted = inv.with_item(|held| held.consume_and_return(1, has_infinite_materials));
        player.award_stat(&vanilla_stat_types::ITEM_USED, inserted.item);
        let Some(pitch_bend) = Self::insert_into_pot(pot, inserted) else {
            return InteractionResult::Success;
        };

        world.play_sound_at(
            &sound_events::BLOCK_DECORATED_POT_INSERT,
            SoundSource::Blocks,
            pos.get_center(),
            1.0,
            0.7 + 0.5 * pitch_bend,
            None,
        );
        world.send_particles(
            ParticleData::simple(&vanilla_particle_types::DUST_PLUME),
            DVec3::new(
                f64::from(pos.x()) + 0.5,
                f64::from(pos.y()) + 1.2,
                f64::from(pos.z()) + 0.5,
            ),
            7,
            DVec3::ZERO,
            0.0,
        );
        pot.set_changed();
        world.game_event(
            &vanilla_game_events::BLOCK_CHANGE,
            pos,
            &GameEventContext::new(Some(player), None),
        );
        InteractionResult::Success
    }

    fn use_without_item(
        &self,
        _state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        player: &Player,
        _hit_result: &BlockHitResult,
        _inv: &mut InventoryAccess,
    ) -> InteractionResult {
        let Some(block_entity) = world.get_block_entity(pos) else {
            return InteractionResult::Pass;
        };
        let Some(pot) = Self::pot(&block_entity) else {
            return InteractionResult::Pass;
        };

        world.play_sound_at(
            &sound_events::BLOCK_DECORATED_POT_INSERT_FAIL,
            SoundSource::Blocks,
            pos.get_center(),
            1.0,
            1.0,
            None,
        );
        pot.wobble(world, WobbleStyle::Negative);
        world.game_event(
            &vanilla_game_events::BLOCK_CHANGE,
            pos,
            &GameEventContext::new(Some(player), None),
        );
        InteractionResult::Success
    }

    fn trigger_event(
        &self,
        _state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        param_a: i32,
        param_b: i32,
    ) -> bool {
        world
            .get_block_entity(pos)
            .is_some_and(|block_entity| block_entity.trigger_event(param_a, param_b))
    }

    fn is_pathfindable(
        &self,
        _state: BlockStateId,
        _computation_type: PathComputationType,
    ) -> bool {
        false
    }

    fn new_block_entity(
        &self,
        level: Weak<World>,
        pos: BlockPos,
        state: BlockStateId,
    ) -> BlockEntityCreation {
        BlockEntityCreation::from_registered_factory(BLOCK_ENTITIES.create(
            &vanilla_block_entity_types::DECORATED_POT,
            level,
            pos,
            state,
        ))
    }

    fn affect_neighbors_after_removal(
        &self,
        _state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        _moved_by_piston: bool,
    ) {
        world.update_neighbor_for_output_signal(pos, self.block);
    }

    fn get_drops(
        &self,
        state: BlockStateId,
        context: &BlockLootContext<'_>,
    ) -> Option<Vec<ItemStack>> {
        // Non-player breaks leave the block entity off the context; the loot table
        // reads it from the world as well.
        let live_block_entity = context.world().get_block_entity(context.pos());
        let decorations = context
            .block_entity()
            .or(live_block_entity.as_deref())?
            .downcast_ref::<DecoratedPotBlockEntity>()?
            .decorations();
        let sherds = [
            decorations.left(),
            decorations.back(),
            decorations.front(),
            decorations.right(),
        ]
        .into_iter()
        .flatten()
        .map(ItemStackTemplate::create)
        .collect();
        let dynamic_drops = [DynamicDrop {
            name: SHERDS_DYNAMIC_DROP_ID,
            items: sherds,
        }];
        Some(
            context
                .with_dynamic_drops(&dynamic_drops)
                .get_table_drops(state),
        )
    }

    fn player_will_destroy(
        &self,
        state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        player: &Player,
    ) -> BlockStateId {
        let shatters = {
            let inventory = player.inventory.lock();
            let destroyed_with = inventory.get_selected_item();
            destroyed_with
                .item()
                .has_tag(ItemTag::BREAKS_DECORATED_POTS)
                && !enchantment_helper::has_tag(
                    destroyed_with,
                    EnchantmentTag::PREVENTS_DECORATED_POT_SHATTERING,
                )
        };
        if !shatters {
            return state;
        }
        let cracked = state.set_value(CRACKED, true);
        world.set_block(pos, cracked, UpdateFlags::UPDATE_NONE);
        cracked
    }

    fn on_projectile_hit(
        &self,
        state: BlockStateId,
        world: &Arc<World>,
        hit: &ClipHitResult,
        projectile: &Projectile<'_>,
    ) {
        let pos = hit.block_pos;
        if projectile.may_interact(world, pos) && projectile.may_break(world, pos) {
            world.set_block(
                pos,
                state.set_value(CRACKED, true),
                UpdateFlags::UPDATE_NONE,
            );
            world.destroy_block_by_entity(pos, true, projectile.as_entity());
        }
    }

    fn get_clone_item_stack(
        &self,
        block: BlockRef,
        _state: BlockStateId,
        block_entity: Option<SharedBlockEntity>,
        _include_data: bool,
    ) -> Option<ItemStack> {
        Some(block_entity.as_ref().and_then(Self::pot).map_or_else(
            || ItemStack::new(REGISTRY.items.by_block(block)),
            |pot| DecoratedPotBlockEntity::create_decorated_pot_instance(pot.decorations()),
        ))
    }

    fn has_analog_output_signal(&self, _state: BlockStateId) -> bool {
        true
    }

    fn get_analog_output_signal(
        &self,
        _state: BlockStateId,
        world: &World,
        pos: BlockPos,
        _direction: Direction,
    ) -> OperationResult<i32> {
        let Some(container_ref) = world
            .get_block_entity(pos)
            .and_then(ContainerRef::from_block_entity)
        else {
            return Ok(0);
        };
        let guard = ContainerLockGuard::lock_all(&[&container_ref])?;
        Ok(calculate_redstone_signal_from_containers(
            guard.get(container_ref.container_id()),
        ))
    }
}
