//! Shared item-frame entity behavior.

use steel_registry::item_stack::ItemStack;

use super::HangingEntity;

/// Vanilla `ItemFrame` behavior used by comparators.
pub trait ItemFrame: HangingEntity {
    /// Snapshot of the single displayed item.
    fn item(&self) -> ItemStack;
    /// Updates the displayed map in place, without the effects of framing an item.
    fn replace_map(&self, map: ItemStack);
    /// Returns the comparator signal strength for this frame: 0 when empty,
    /// otherwise derived from the framed item's rotation.
    fn analog_output(&self) -> i32;
}
