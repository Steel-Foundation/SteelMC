//! Hanging entity placement item behavior (`HangingEntityItem`, used by paintings).

use std::sync::Arc;

use steel_macros::item_behavior;
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::item_stack::ItemStack;
use steel_registry::{vanilla_entities, vanilla_game_events};

use crate::behavior::{InteractionResult, ItemBehavior, UseOnContext};
use crate::entity::block_attached::BlockAttached as _;
use crate::entity::entities::PaintingEntity;
use crate::entity::{SharedEntity, apply_item_stack_components};
use crate::world::game_event::GameEventContext;

/// Places a hanging entity (painting) on a horizontal block face.
#[item_behavior(class = "HangingEntityItem")]
pub struct HangingEntityItem {
    #[json_arg(vanilla_entities, json = "type")]
    entity_type: EntityTypeRef,
}

impl HangingEntityItem {
    /// Creates hanging entity placement behavior for `entity_type`.
    #[must_use]
    pub const fn new(entity_type: EntityTypeRef) -> Self {
        Self { entity_type }
    }
}

impl ItemBehavior for HangingEntityItem {
    fn use_on(&self, context: &mut UseOnContext) -> InteractionResult {
        let direction = context.hit_result.direction;
        let pos = context.hit_result.block_pos.relative(direction);
        let stack = context.inv.with_item(|item| item.clone());
        if !direction.is_horizontal() || !context.player.may_use_item_at(pos, direction, &stack) {
            return InteractionResult::Fail;
        }
        if self.entity_type != &vanilla_entities::PAINTING {
            return InteractionResult::Success;
        }

        let Some(painting) = PaintingEntity::create(context.world, pos, direction) else {
            return InteractionResult::Consume;
        };
        let entity: SharedEntity = Arc::<PaintingEntity>::clone(&painting);
        if let Err(error) =
            apply_item_stack_components(&entity, &stack, context.player.is_operator())
        {
            log::warn!("Could not apply painting item data at {pos:?}: {error:?}");
            return InteractionResult::Fail;
        }
        if !painting.survives() {
            return InteractionResult::Consume;
        }

        painting.play_placement_sound();
        context.world.game_event(
            &vanilla_game_events::ENTITY_PLACE,
            pos,
            &GameEventContext::new(Some(context.player.as_ref()), None),
        );
        if let Err(error) = context.world.try_add_entity(entity) {
            log::warn!("Could not add painting at {pos:?}: {error}");
            return InteractionResult::Fail;
        }
        context.inv.with_item(ItemStack::shrink_one);
        InteractionResult::Success
    }
}
