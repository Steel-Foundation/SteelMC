use steel_protocol::packets::game::{CSetHeldSlot, SPickItemFromEntity};
use steel_registry::item_stack::ItemStack;

use super::ENTITY_INTERACTION_RANGE_BUFFER;
use crate::player::Player;
use crate::player::player_inventory::PlayerInventory;

impl Player {
    /// Handles the pick item action on an entity.
    pub fn handle_pick_item_from_entity(&self, packet: SPickItemFromEntity) {
        let world = self.get_world();
        let Some(target) = world.get_accessible_entity_or_part_by_id(packet.entity_id) else {
            return;
        };
        if target.is_removed()
            || !self.is_within_entity_interaction_range(
                target.bounding_box(),
                ENTITY_INTERACTION_RANGE_BUFFER,
            )
        {
            return;
        }

        if let Some(stack) = target.get_pick_result()
            && !stack.is_empty()
        {
            self.try_pick_item(stack);
        }
    }

    /// Selects an existing stack or supplies a new one for players with infinite materials.
    pub(super) fn try_pick_item(&self, stack: ItemStack) {
        let infinite_materials = self.has_infinite_materials();
        let selected = {
            let mut inventory = self.inventory.lock();
            match inventory.find_slot_matching_item(&stack) {
                Some(slot) if PlayerInventory::is_hotbar_slot(slot) => {
                    inventory.set_selected_slot(slot);
                }
                Some(slot) => inventory.pick_slot(slot),
                None if infinite_materials => inventory.add_and_pick_item(stack),
                None => {}
            }
            inventory.get_selected_slot()
        };

        self.send_packet(CSetHeldSlot {
            slot: i32::from(selected),
        });
        self.inventory_menu
            .lock()
            .behavior_mut()
            .broadcast_changes(&self.connection);
    }
}
