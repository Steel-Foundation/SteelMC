//! Hopper menu.
//!
//! Layout (vanilla `HopperMenu`):
//! - Slots 0-4: Hopper
//! - Slots 5-31: Main inventory (27)
//! - Slots 32-40: Hotbar (9)

use smallvec::{SmallVec, smallvec};
use steel_registry::vanilla_menu_types;
use steel_utils::{DowncastType, DowncastTypeKey};

use crate::block_entity::entities::HOPPER_SLOTS;
use crate::inventory::prelude::*;
use crate::player::player_inventory::PlayerInventory;

/// Builds a hopper menu with 5 slots plus the player inventory.
#[must_use]
pub fn hopper(
    inventory: Shared<PlayerInventory>,
    container_id: u8,
    container: impl Into<ContainerRef>,
) -> Menu {
    let container = container.into();

    let mut builder = MenuBuilder::new(&vanilla_menu_types::HOPPER, container_id);
    let hopper = builder.section(&container, HOPPER_SLOTS);
    let player = builder.player_inventory(&inventory);

    builder.route(hopper, player.all(), FillDirection::Backward);
    builder.route(player.all(), hopper, FillDirection::Forward);

    builder.build(HopperKind { container })
}

/// Per-menu hopper state: the backing container for the validity check.
pub struct HopperKind {
    container: ContainerRef,
}

// SAFETY: This Steel-owned key uniquely identifies the concrete menu kind
// within the process.
unsafe impl DowncastType for HopperKind {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:menu/hopper");
}

impl MenuKind for HopperKind {
    fn opened_containers(&self) -> SmallVec<[ContainerId; 2]> {
        smallvec![self.container.container_id()]
    }

    fn still_valid(&self, _behavior: &MenuBehavior, player: &Player) -> bool {
        self.container.still_valid(player)
    }
}
