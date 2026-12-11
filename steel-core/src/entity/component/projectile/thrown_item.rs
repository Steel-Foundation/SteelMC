//! Default item and persistence shared by throwable item projectiles.

use simdnbt::ToNbtTag as _;
use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;

use steel_registry::item_stack::ItemStack;
use steel_registry::items::ItemRef;
use steel_registry::vanilla_entity_data::VanillaEntityData;
use steel_utils::{DowncastType, DowncastTypeKey};

use crate::entity::Entity;
use crate::entity::component::Component;
use crate::entity::projectile::throwable_item::ThrowableItem;

/// The default item of a vanilla `ThrowableItemProjectile` type.
pub struct ThrownItem {
    default_item: ItemRef,
}

impl ThrownItem {
    /// A throwable shown as `default_item` unless given another item; starts
    /// `entity_data` showing it (vanilla `defineSynchedData`).
    #[must_use]
    pub fn new(default_item: ItemRef, entity_data: &mut dyn VanillaEntityData) -> Self {
        let thrown_item = Self { default_item };
        if let Some(layer) = entity_data.throwable_item_projectile_layer_mut() {
            layer.item_stack.set(thrown_item.default_stack());
        }
        thrown_item
    }

    /// The item a new throwable of this type starts with.
    #[must_use]
    pub fn default_stack(&self) -> ItemStack {
        ItemStack::new(self.default_item)
    }
}

// SAFETY: This key is owned by Steel and uniquely identifies `ThrownItem`.
unsafe impl DowncastType for ThrownItem {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:entity_component/thrown_item");
}

impl Component for ThrownItem {
    fn save(&self, owner: &dyn Entity, nbt: &mut NbtCompound) {
        let item = ThrowableItem::new(owner, self).item();
        if !item.is_empty() {
            nbt.insert("Item", item.to_nbt_tag());
        }
    }

    fn load(&self, owner: &dyn Entity, nbt: BorrowedNbtCompoundView<'_, '_>) {
        let item = nbt
            .compound("Item")
            .and_then(|tag| ItemStack::from_borrowed_compound(&tag))
            .unwrap_or_else(|| self.default_stack());
        ThrowableItem::new(owner, self).set_item(&item);
    }
}
