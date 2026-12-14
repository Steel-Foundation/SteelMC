use steel_macros::item_behavior;
use steel_registry::data_components::vanilla_components::CUSTOM_NAME;
use steel_registry::item_stack::ItemStack;
use steel_utils::types::InteractionHand;

use crate::behavior::{InteractionResult, ItemBehavior};
use crate::entity::EntityCast as _;
use crate::entity::Living;
use crate::entity::Mob;
use crate::player::Player;

/// Vanilla name tag behavior.
#[item_behavior]
pub struct NameTagItem;

impl ItemBehavior for NameTagItem {
    fn interact_living_entity(
        &self,
        stack: &mut ItemStack,
        _player: &Player,
        target: &Living<'_>,
        _hand: InteractionHand,
    ) -> InteractionResult {
        if target.entity_type().can_serialize
            && let Some(component) = stack.get(CUSTOM_NAME)
        {
            if target.is_alive() {
                target.set_custom_name(Some(component.clone()));
                if let Some(mob) = target.cast::<Mob<'_>>() {
                    mob.set_persistence_required();
                }
                stack.shrink_one();
            }
            InteractionResult::Success
        } else {
            InteractionResult::Pass
        }
    }
}
