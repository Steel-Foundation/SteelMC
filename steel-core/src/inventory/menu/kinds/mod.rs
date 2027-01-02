//! Vanilla menu kind implementations.

mod anvil_menu;
mod basic_menu;
mod beacon_menu;
mod block_chest_menu;
mod brewing_stand_menu;
mod crafting_menu;
mod enchantment_menu;
mod ender_chest_menu;
mod furnace_menu;
mod generic_9x_menu;
mod grindstone_menu;
mod hopper_menu;
mod inventory_menu;
mod shulker_box_menu;

pub use anvil_menu::{AnvilKind, anvil};
pub use basic_menu::BasicKind;
pub use beacon_menu::{BeaconKind, beacon};
pub(crate) use block_chest_menu::{block_chest, jukebox_chest};
pub use brewing_stand_menu::{BrewingStandMenuKind, brewing_stand_menu};
pub use crafting_menu::{CraftingKind, crafting};
pub use enchantment_menu::{EnchantmentKind, enchantment};
pub use ender_chest_menu::{EnderChestKind, ender_chest};
pub use furnace_menu::{FurnaceMenuKind, furnace_menu};
pub use generic_9x_menu::{Generic9xKind, generic_9x_menu};
pub use grindstone_menu::{GrindstoneKind, grindstone};
pub use hopper_menu::{HopperKind, hopper};
pub use inventory_menu::{INVENTORY_MENU_CONTAINER_ID, InventoryKind, inventory_menu};
pub use shulker_box_menu::{ShulkerBoxKind, shulker_box};
