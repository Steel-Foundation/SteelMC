//! Entity equipment access and owned storage.

use std::mem;

pub use steel_registry::equipment::{EquipmentSlot, EquipmentSlotType};
use steel_registry::item_stack::ItemStack;
use steel_utils::types::InteractionHand;

/// Equipment access shared by player inventories and owned entity storage.
pub trait EntityEquipment: Send {
    /// Gets a reference to the item in a slot.
    fn get_ref(&self, slot: EquipmentSlot) -> &ItemStack;

    /// Gets a mutable reference to the item in a slot.
    fn get_mut(&mut self, slot: EquipmentSlot) -> &mut ItemStack;

    /// Sets the item in a slot, returning the old item.
    fn set(&mut self, slot: EquipmentSlot, stack: ItemStack) -> ItemStack;

    /// Takes the item from a slot, leaving an empty stack in its place.
    fn take(&mut self, slot: EquipmentSlot) -> ItemStack;

    /// Clears all equipment slots.
    fn clear(&mut self);

    /// Whether `slot` is saved as equipment. A player's main hand is its
    /// selected hotbar slot, which is saved with the inventory instead.
    fn saves_slot(&self, slot: EquipmentSlot) -> bool;

    /// Adopts the current stack in `hand` as the active use item.
    fn adopt_use_item(&mut self, _hand: InteractionHand) {}

    /// Returns whether `hand` still holds the adopted use item.
    fn holds_use_item(&self, _hand: InteractionHand) -> bool {
        true
    }

    /// Writes back in place changes to the used item.
    fn write_use_item(&mut self, hand: InteractionHand, item: ItemStack) {
        *self.get_mut(hand.into()) = item;
    }

    /// Writes the result of an item hook, updating the used item in place when
    /// the hook returned the same stack.
    fn write_use_result(&mut self, hand: InteractionHand, used: ItemStack, result: ItemStack) {
        if result == used {
            self.write_use_item(hand, used);
        } else {
            self.set(hand.into(), result);
        }
    }

    /// Clones the item in every equipment slot, indexed by [`EquipmentSlot::index`].
    fn snapshot(&self) -> [ItemStack; EquipmentSlot::ALL.len()] {
        EquipmentSlot::ALL.map(|slot| self.get_ref(slot).clone())
    }

    /// Returns non-empty equipment slots for initial spawn synchronization.
    fn non_empty_items(&self) -> Vec<(EquipmentSlot, ItemStack)> {
        EquipmentSlot::ALL
            .into_iter()
            .filter_map(|slot| {
                let item = self.get_ref(slot);
                (!item.is_empty()).then(|| (slot, item.clone()))
            })
            .collect()
    }
}

/// Owned equipment storage used by non-player living entities.
pub struct OwnedEntityEquipment {
    slots: [ItemStack; 8],
}

impl Default for OwnedEntityEquipment {
    fn default() -> Self {
        Self::new()
    }
}

impl OwnedEntityEquipment {
    /// Creates a new empty equipment storage.
    #[must_use]
    pub fn new() -> Self {
        Self {
            slots: [
                ItemStack::empty(),
                ItemStack::empty(),
                ItemStack::empty(),
                ItemStack::empty(),
                ItemStack::empty(),
                ItemStack::empty(),
                ItemStack::empty(),
                ItemStack::empty(),
            ],
        }
    }
}

impl EntityEquipment for OwnedEntityEquipment {
    fn get_ref(&self, slot: EquipmentSlot) -> &ItemStack {
        &self.slots[slot.index()]
    }

    fn get_mut(&mut self, slot: EquipmentSlot) -> &mut ItemStack {
        &mut self.slots[slot.index()]
    }

    fn set(&mut self, slot: EquipmentSlot, stack: ItemStack) -> ItemStack {
        mem::replace(&mut self.slots[slot.index()], stack)
    }

    fn take(&mut self, slot: EquipmentSlot) -> ItemStack {
        mem::take(&mut self.slots[slot.index()])
    }

    fn clear(&mut self) {
        for slot in EquipmentSlot::ALL {
            self.slots[slot.index()] = ItemStack::empty();
        }
    }

    fn saves_slot(&self, _slot: EquipmentSlot) -> bool {
        true
    }
}
