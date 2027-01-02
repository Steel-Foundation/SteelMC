//! Per-menu behavior hooks.

use smallvec::SmallVec;

use steel_registry::blocks::{BlockRef, block_state_ext::BlockStateExt as _};
use steel_registry::item_stack::ItemStack;
use steel_registry::mob_effect::MobEffectRef;
use steel_utils::{BlockPos, ErasedType};

use crate::inventory::click::{Click, ClickOutcome, QuickCraft};
use crate::inventory::container::DEFAULT_DISTANCE_BUFFER;
use crate::inventory::menu::behavior::MenuBehavior;
use crate::inventory::place_recipe::RecipeGrid;
use crate::world::World;
use crate::{
    inventory::lock::{ContainerId, ContainerLockGuard},
    player::Player,
};

/// Per-menu behavior that isn't shared: recompute-on-change, validity, close
/// cleanup, and the optional shift-click override.
///
/// Menu transitions requested while a hook owns mutable access to the current
/// menu are applied after that hook returns.
///
/// Concrete implementations must claim a unique
/// [`steel_utils::DowncastTypeKey`] through [`steel_utils::DowncastType`].
pub trait MenuKind: ErasedType + Send + Sync {
    /// Chest inventories counted as open by this menu's container users.
    /// This identity-only query runs under the player's menu-transition lock.
    fn opened_containers(&self) -> SmallVec<[ContainerId; 2]> {
        SmallVec::new()
    }

    /// The slots recipe-book clicks fill, or `None` for menus without a book.
    fn recipe_grid(&self) -> Option<RecipeGrid> {
        None
    }

    /// Recompute recipe-driven slots after a click touched a real slot.
    fn slots_changed(
        &mut self,
        _behavior: &mut MenuBehavior,
        _guard: &mut ContainerLockGuard,
        _player: &Player,
    ) {
    }

    /// Extra cleanup on close beyond [`Menu::removed`].
    fn removed(&mut self, _behavior: &mut MenuBehavior, _player: &Player) {}

    /// Applies a rename from the client (anvil-style text input) and recomputes
    /// any result. No-op for kinds without a rename input.
    fn on_rename(&mut self, _behavior: &mut MenuBehavior, _name: String, _player: &Player) {}

    /// Handles a client button press (vanilla `clickMenuButton`). Returns true
    /// when the press was handled, whether or not it changed anything; the
    /// caller then re-syncs the menu. No-op for kinds without buttons.
    fn click_menu_button(
        &mut self,
        _behavior: &mut MenuBehavior,
        _button_id: i32,
        _player: &Player,
    ) -> bool {
        false
    }

    /// Starts the backing container's opener lifecycle before the screen packet is sent.
    /// Called without inventory locks after the menu is accepted.
    fn start_open(&mut self, _player: &Player) {}

    /// Runs after initial contents are built but before they're sent, so
    /// anything populated here appears in the first render.
    fn on_open(
        &mut self,
        _behavior: &mut MenuBehavior,
        _guard: &mut ContainerLockGuard,
        _player: &Player,
    ) {
    }

    /// Runs once per tick per viewer while open, before changes are synced.
    fn on_tick(
        &mut self,
        _behavior: &mut MenuBehavior,
        _guard: &mut ContainerLockGuard,
        _player: &Player,
    ) {
    }

    /// Runs for every non-drag click before default handling. Return
    /// [`ClickOutcome::Consume`] to treat the slot as a button, or
    /// [`ClickOutcome::Fallthrough`] for default handling.
    fn on_slot_clicked(
        &mut self,
        _behavior: &mut MenuBehavior,
        _guard: &mut ContainerLockGuard,
        _click: Click,
        _player: &Player,
    ) -> ClickOutcome {
        ClickOutcome::Fallthrough
    }

    /// Runs for each drag phase before default handling. Return
    /// [`ClickOutcome::Consume`] to cancel the drag.
    fn on_drag(
        &mut self,
        _behavior: &mut MenuBehavior,
        _guard: &mut ContainerLockGuard,
        _action: QuickCraft,
        _player: &Player,
    ) -> ClickOutcome {
        ClickOutcome::Fallthrough
    }

    /// Returns true if a drag may distribute items into `slot_index`.
    fn can_drag_to(&self, _slot_index: usize) -> bool {
        true
    }

    /// Returns true if this menu is still valid for the player.
    fn still_valid(&self, _behavior: &MenuBehavior, _player: &Player) -> bool {
        true
    }

    /// Returns true if an item may be taken from `slot_index` during pickup-all.
    fn can_take_item_for_pick_all(&self, _carried: &ItemStack, _slot_index: usize) -> bool {
        true
    }

    /// Handles a beacon effect update from the client's set-beacon packet.
    /// Returns `false` when the selection or payment is invalid.
    fn on_update_effects(
        &mut self,
        _behavior: &mut MenuBehavior,
        _guard: &mut ContainerLockGuard,
        _primary: Option<MobEffectRef>,
        _secondary: Option<MobEffectRef>,
    ) -> bool {
        true
    }

    /// Shift-click override. Return `Some` to fully handle the quick-move, or
    /// `None` to fall back to the route table.
    fn quick_move(
        &mut self,
        _behavior: &mut MenuBehavior,
        _guard: &mut ContainerLockGuard,
        _slot_index: usize,
        _player: &Player,
    ) -> Option<ItemStack> {
        None
    }
}

/// Vanilla's static `AbstractContainerMenu.stillValid(access, player, block)`, renamed
/// so it does not read as [`MenuKind::still_valid`]: the block at `pos` is still
/// `block` and the player is within reach.
#[must_use]
pub fn still_valid_block(world: &World, pos: BlockPos, block: BlockRef, player: &Player) -> bool {
    world.get_block_state(pos).get_block() == block
        && player
            .is_within_block_interaction_range_with_buffer(pos, f64::from(DEFAULT_DISTANCE_BUFFER))
}
