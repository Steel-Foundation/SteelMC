//! Persistence for state shared by display entities.

use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;

use steel_utils::{DowncastType, DowncastTypeKey};

use super::Component;
use crate::entity::Entity;
use crate::entity::entities::objects::technical::display::Display;

/// Marks a vanilla `Display` type and saves the state its types share.
pub struct DisplayBase;

// SAFETY: This key is owned by Steel and uniquely identifies `DisplayBase`.
unsafe impl DowncastType for DisplayBase {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:entity_component/display");
}

impl Component for DisplayBase {
    fn save(&self, owner: &dyn Entity, nbt: &mut NbtCompound) {
        Display::new(owner).save(nbt);
    }

    fn load(&self, owner: &dyn Entity, nbt: BorrowedNbtCompoundView<'_, '_>) {
        Display::new(owner).load(nbt);
    }
}
