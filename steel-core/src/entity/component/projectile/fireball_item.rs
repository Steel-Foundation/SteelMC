//! Persistence for the item shown by a fireball.

use simdnbt::ToNbtTag as _;
use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;

use steel_registry::item_stack::ItemStack;
use steel_utils::{DowncastType, DowncastTypeKey};

use crate::entity::Entity;
use crate::entity::component::Component;
use crate::entity::projectile::fireball::{Fireball, default_stack};

const ITEM_TAG: &str = "Item";

/// Marks a vanilla `Fireball` type and saves the item it is shown as.
pub struct FireballItem;

// SAFETY: This key is owned by Steel and uniquely identifies `FireballItem`.
unsafe impl DowncastType for FireballItem {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:entity_component/fireball_item");
}

impl Component for FireballItem {
    fn save(&self, owner: &dyn Entity, nbt: &mut NbtCompound) {
        nbt.insert(ITEM_TAG, Fireball::new(owner).item().to_nbt_tag());
    }

    fn load(&self, owner: &dyn Entity, nbt: BorrowedNbtCompoundView<'_, '_>) {
        let item = nbt
            .compound(ITEM_TAG)
            .and_then(|tag| ItemStack::from_borrowed_compound(&tag))
            .unwrap_or_else(default_stack);
        Fireball::new(owner).set_item(&item);
    }
}
