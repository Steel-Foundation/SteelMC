//! Data-driven vanilla spawn-egg behavior.

use std::sync::{Arc, LazyLock};

use rustc_hash::FxHashMap;
use text_components::TextComponent;

use steel_macros::item_behavior;
use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::data_components::components::EntityData;
use steel_registry::data_components::vanilla_components::ENTITY_DATA;
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::item_stack::ItemStack;
use steel_registry::items::ItemRef;
use steel_registry::stat::vanilla_stat_types;
use steel_registry::{REGISTRY, vanilla_game_events, vanilla_game_rules};
use steel_utils::types::Difficulty;
use steel_utils::{BlockPos, Identifier, translations};

use crate::behavior::item_utils::get_player_pov_hit_result;
use crate::behavior::{
    BLOCK_BEHAVIORS, BlockCollisionContext, BlockStateBehaviorExt as _, ITEM_BEHAVIORS,
    InteractionResult, InventoryAccess, ItemBehavior, UseItemContext, UseOnContext,
};
use crate::entity::prelude::*;
use crate::entity::{
    Ageable, EntitySpawnPlacement, EntitySpawnReason, EntitySpawnRequest, Mob, SharedEntity,
    add_spawned_entity, apply_implicit_item_stack_components, create_entity_instance, spawn_entity,
};
use crate::player::Player;
use crate::world::ClipFluid;
use crate::world::World;
use crate::world::game_event::GameEventContext;

/// Behavior for every data-driven `SpawnEggItem` registry entry.
#[item_behavior(class = "SpawnEggItem")]
pub struct SpawnEggItem;

impl SpawnEggItem {
    /// Looks up default entity data in item registry order.
    pub(crate) fn by_id(entity_type: EntityTypeRef) -> Option<ItemRef> {
        static ENTITY_ITEMS: LazyLock<FxHashMap<&'static Identifier, ItemRef>> =
            LazyLock::new(|| {
                let mut entity_items = FxHashMap::default();
                for (_, item) in REGISTRY.items.iter() {
                    let Some(data) = item.components.get_ref(ENTITY_DATA) else {
                        continue;
                    };
                    // The first registered item wins.
                    entity_items.entry(&data.entity_type().key).or_insert(item);
                }
                entity_items
            });
        ENTITY_ITEMS.get(&entity_type.key).copied()
    }

    fn entity_type(stack: &ItemStack) -> Option<EntityTypeRef> {
        stack.get(ENTITY_DATA).map(EntityData::entity_type)
    }

    fn spawn_mob(
        world: &Arc<World>,
        player: &Player,
        inventory: &InventoryAccess,
        stack: &ItemStack,
        spawn_pos: BlockPos,
        try_move_down: bool,
        moved_up: bool,
    ) -> InteractionResult {
        let Some(entity_type) = Self::entity_type(stack) else {
            return InteractionResult::Fail;
        };

        let request = EntitySpawnRequest {
            entity_type,
            placement: EntitySpawnPlacement::Block {
                pos: spawn_pos,
                try_move_down,
                moved_up,
            },
            reason: EntitySpawnReason::SpawnItemUse,
            finalize_spawn: true,
            play_ambient_sound: true,
            item_stack: Some(stack),
            user_is_operator: player.is_operator(),
        };
        if spawn_entity(world, request).is_err() {
            return InteractionResult::Fail;
        }

        inventory.with_item(|item| item.consume_one(player.has_infinite_materials()));
        world.game_event(
            &vanilla_game_events::ENTITY_PLACE,
            spawn_pos,
            &GameEventContext::new(Some(player), None),
        );
        InteractionResult::Success
    }

    /// Runs the interaction before normal mob handling.
    pub(crate) fn interact_with_mob(
        stack: &mut ItemStack,
        player: &Player,
        parent: &Mob<'_>,
    ) -> InteractionResult {
        if ITEM_BEHAVIORS
            .get_behavior(stack.item())
            .as_spawn_egg()
            .is_none()
        {
            return InteractionResult::Pass;
        }
        let Some(offspring) = Self::spawn_offspring(stack, parent) else {
            return InteractionResult::Pass;
        };
        parent.on_offspring_spawned_from_egg(player, &offspring);
        stack.consume_one(player.has_infinite_materials());
        InteractionResult::SuccessServer
    }

    fn spawn_offspring(stack: &ItemStack, parent: &Mob<'_>) -> Option<SharedEntity> {
        let entity_type = Self::entity_type(stack)?;
        if entity_type != parent.entity_type() {
            return None;
        }

        let world = parent.level()?;
        let offspring = if let Some(ageable) = Ageable::of(parent.as_entity()) {
            ageable.breed_offspring(&world, &ageable)?
        } else {
            match create_entity_instance(&world, entity_type, parent.position()) {
                Ok(offspring) => offspring,
                Err(error) => {
                    log::warn!(
                        "Failed to create spawn-egg offspring {} at {:?}: {error:?}",
                        entity_type.key,
                        parent.position()
                    );
                    return None;
                }
            }
        };

        let mob = offspring.cast::<Mob<'_>>()?;
        mob.set_baby(true);
        if !mob.is_baby() {
            return None;
        }

        offspring.base().set_position_local(parent.position());
        offspring.set_rotation((0.0, 0.0));
        offspring.set_old_position_to_current();
        offspring.base().set_old_rotation_to_current();
        apply_implicit_item_stack_components(&offspring, stack);
        add_spawned_entity(&world, Arc::clone(&offspring)).ok()?;
        Some(offspring)
    }
}

impl ItemBehavior for SpawnEggItem {
    fn as_spawn_egg(&self) -> Option<&SpawnEggItem> {
        Some(self)
    }

    fn use_on(&self, context: &mut UseOnContext) -> InteractionResult {
        let stack = context.inv.with_item(|item| item.clone());
        let Some(entity_type) = Self::entity_type(&stack) else {
            return InteractionResult::Fail;
        };
        if context.world.difficulty() == Difficulty::Peaceful && !entity_type.allowed_in_peaceful {
            return InteractionResult::Fail;
        }

        let clicked_pos = context.hit_result.block_pos;
        let clicked_state = context.world.get_block_state(clicked_pos);
        if let Some(block_entity) = context.world.get_block_entity(clicked_pos)
            && let Some(spawner) = block_entity.as_spawner()
        {
            if !context
                .world
                .get_game_rule(&vanilla_game_rules::SPAWNER_BLOCKS_WORK)
            {
                context.player.send_message(&TextComponent::translated(
                    translations::ADV_MODE_NOT_ENABLED_SPAWNER.msg(),
                ));
                return InteractionResult::Fail;
            }

            if context.player.is_operator()
                && let Some(entity_data) = stack.get(ENTITY_DATA)
            {
                spawner.set_entity_data(entity_data);
            } else {
                spawner.set_entity_id(entity_type);
            }
            context.inv.with_item(|item| item.shrink(1));
            context.world.game_event(
                &vanilla_game_events::BLOCK_CHANGE,
                clicked_pos,
                &GameEventContext::new(Some(context.player.as_ref()), None),
            );
            return InteractionResult::Success;
        }

        let clicked_face = context.hit_result.direction;
        let shape = BLOCK_BEHAVIORS
            .get_behavior(clicked_state.get_block())
            .get_collision_shape(
                clicked_state,
                context.world.as_ref(),
                clicked_pos,
                BlockCollisionContext::empty(),
            );
        let spawn_pos = if shape.is_empty() {
            clicked_pos
        } else {
            clicked_face.relative(clicked_pos)
        };

        Self::spawn_mob(
            context.world,
            context.player,
            &context.inv,
            &stack,
            spawn_pos,
            true,
            spawn_pos != clicked_pos && clicked_face == steel_utils::Direction::Up,
        )
    }

    fn use_item(&self, context: &mut UseItemContext) -> InteractionResult {
        let hit_result =
            get_player_pov_hit_result(context.world, context.player, ClipFluid::SourceOnly);
        if hit_result.miss {
            return InteractionResult::Pass;
        }

        let stack = context.inv.with_item(|item| item.clone());
        if Self::entity_type(&stack).is_none() {
            return InteractionResult::Fail;
        }

        let pos = hit_result.block_pos;
        let state = context.world.get_block_state(pos);
        if !state.is_liquid_block() {
            return InteractionResult::Pass;
        }
        if !context.world.may_interact(context.player, pos)
            || !context
                .player
                .may_use_item_at(pos, hit_result.direction, &stack)
        {
            return InteractionResult::Fail;
        }

        let result = Self::spawn_mob(
            context.world,
            context.player,
            &context.inv,
            &stack,
            pos,
            false,
            false,
        );
        if result == InteractionResult::Success {
            context
                .player
                .award_stat(&vanilla_stat_types::ITEM_USED, stack.item());
        }
        result
    }
}
