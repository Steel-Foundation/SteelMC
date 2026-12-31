//! Bundle item behavior.

use steel_macros::item_behavior;
use steel_registry::data_components::{BundleContents, vanilla_components::BUNDLE_CONTENTS};

use crate::behavior::ItemBehavior;
use crate::entity::entities::ItemEntity;

/// Behavior for bundles.
// TODO: Implement storing and taking items by using the bundle or clicking it in an inventory.
#[item_behavior]
pub struct BundleItem;

impl ItemBehavior for BundleItem {
    fn on_destroyed(&self, item_entity: &ItemEntity) {
        let mut stack = item_entity.item();
        let Some(contents) = stack.get(BUNDLE_CONTENTS).cloned() else {
            return;
        };
        stack.set(BUNDLE_CONTENTS, BundleContents::empty());
        item_entity.set_item(stack);
        item_entity.on_container_destroyed(contents.items());
    }
}
