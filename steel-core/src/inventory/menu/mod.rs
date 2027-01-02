//! Contains the Menu API

mod behavior;
mod builder;
mod grid;
mod kind;
pub mod kinds;
mod layout;

use std::fmt;
use std::mem;
use std::sync::Arc;

use steel_registry::{
    equipment::EquipmentSlot, item_stack::ItemStack, menu_type::MenuTypeRef,
    mob_effect::MobEffectRef, recipe::UntypedRecipeRef,
};
#[cfg(test)]
use steel_utils::locks::Shared;
use steel_utils::{Downcast as _, types::GameType};

use crate::entity::prelude::*;
use crate::inventory::click::{Click, ClickOutcome, SwapTarget, can_item_quick_replace};
use crate::inventory::container::Container as _;
use crate::inventory::container::CraftingContainer;
use crate::inventory::menu::kinds::InventoryKind;
use crate::inventory::place_recipe::{self, PlaceOutcome};
use crate::loot::OperationResult;
use crate::maps::{ExplorationFailureNotice, MapItemSavedData};
use crate::player::player_inventory::Prediction;
use crate::{
    inventory::lock::{ContainerId, ContainerLockGuard, ContainerRef},
    inventory::slots::{ArmorSlot, Slot},
    player::{Player, PlayerConnection},
};
pub use behavior::MenuBehavior;
pub use builder::{
    ContainerSlots, DataSlot, FakeResultRemainderPolicy, FillDirection, IntoSections, MenuBuilder,
    PlayerInventorySections, Section, SectionKind, SectionSource, SlotFactory,
};
pub(crate) use grid::GRID_WIDTH;
pub use grid::{ColSpan, GridPlacer, PlacementBuilder, Rect, Region, RowSpan, SpanBounds};
pub use kind::{MenuKind, still_valid_block};
pub(crate) use layout::MenuLayout;

/// A menu opened by a player: the shared click machinery plus one
/// [`MenuKind`].
///
/// The single concrete menu type. It owns the [`MenuBehavior`], the
/// `MenuLayout`, and a boxed [`MenuKind`]. Click handlers are inherent methods.
pub struct Menu {
    behavior: MenuBehavior,
    layout: MenuLayout,
    kind: Box<dyn MenuKind>,
    overrides_player_slots: bool,
}

impl fmt::Debug for Menu {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Menu")
            .field("behavior", &self.behavior)
            .field("kind", &self.kind.downcast_type_key())
            .finish_non_exhaustive()
    }
}

impl Menu {
    /// Assembles a menu from its parts.
    pub(super) fn from_parts(
        behavior: MenuBehavior,
        layout: MenuLayout,
        kind: Box<dyn MenuKind>,
        overrides_player_slots: bool,
    ) -> Self {
        Self {
            behavior,
            layout,
            kind,
            overrides_player_slots,
        }
    }

    /// Returns a reference to the shared menu behavior.
    #[must_use]
    pub const fn behavior(&self) -> &MenuBehavior {
        &self.behavior
    }

    /// Returns a mutable reference to the shared menu behavior.
    pub const fn behavior_mut(&mut self) -> &mut MenuBehavior {
        &mut self.behavior
    }

    /// Returns a reference to this menu's kind.
    #[must_use]
    pub fn kind(&self) -> &dyn MenuKind {
        self.kind.as_ref()
    }

    /// Returns a mutable reference to this menu's kind.
    pub fn kind_mut(&mut self) -> &mut dyn MenuKind {
        self.kind.as_mut()
    }

    /// The container ID for this menu (0 for the player inventory).
    #[must_use]
    pub const fn container_id(&self) -> u8 {
        self.behavior.container_id()
    }

    /// The menu type for the open-screen packet, or `None` for the player's own
    /// inventory.
    #[must_use]
    pub const fn menu_type(&self) -> Option<MenuTypeRef> {
        self.behavior.menu_type()
    }

    /// Returns whether this menu paints over the client's standard player slots.
    #[must_use]
    pub const fn overrides_player_slots(&self) -> bool {
        self.overrides_player_slots
    }

    /// Returns true if this menu is still valid for the player.
    #[must_use]
    pub fn still_valid(&self, player: &Player) -> bool {
        self.kind.still_valid(&self.behavior, player)
    }

    /// Returns true if the item can be taken from the slot during pickup all.
    #[must_use]
    pub fn can_take_item_for_pick_all(&self, carried: &ItemStack, slot_index: usize) -> bool {
        self.kind.can_take_item_for_pick_all(carried, slot_index)
    }

    /// Forwards a beacon effect selection from the set-beacon packet.
    pub fn update_effects(
        &mut self,
        primary: Option<MobEffectRef>,
        secondary: Option<MobEffectRef>,
        connection: &Arc<PlayerConnection>,
    ) -> bool {
        let accepted = {
            let Ok(mut guard) = self.behavior.lock_all_containers() else {
                return false;
            };
            self.kind
                .on_update_effects(&mut self.behavior, &mut guard, primary, secondary)
        };
        self.behavior.broadcast_changes(connection);
        accepted
    }

    /// Clones the cursor item and any transient input-section items without modifying the menu.
    pub fn snapshot_transient_items(&self, out: &mut Vec<ItemStack>) {
        if !self.behavior.carried().is_empty() {
            out.push(self.behavior.carried().clone());
        }
        self.layout.snapshot_drained_items(&self.behavior, out);
    }

    /// Called when the menu is closed. Hands the carried item and input sections
    /// back to the player, then runs the kind's cleanup. Items drop into the
    /// world if the player can't take them (see
    /// [`Player::returns_menu_items_to_inventory`]).
    pub fn removed(&mut self, player: &Player) {
        let return_to_inventory = player.returns_menu_items_to_inventory();

        let carried = mem::take(self.behavior.carried_mut());
        if !carried.is_empty() {
            if return_to_inventory {
                player.add_item_or_drop(carried, Prediction::ServerOnly);
            } else {
                let _ = player.drop_item(carried, false, Prediction::ServerOnly);
            }
        }
        self.layout
            .return_drained_items(&self.behavior, player, return_to_inventory);

        let Self { behavior, kind, .. } = self;
        kind.removed(behavior, player);
    }

    /// Applies a client rename to the menu's kind. A no-op for kinds without a
    /// rename input.
    pub fn set_item_name(&mut self, name: impl Into<String>, player: &Player) {
        let Self { behavior, kind, .. } = self;
        kind.on_rename(behavior, name.into(), player);
    }

    /// Forwards a client button press to the menu's kind and reports whether
    /// the kind handled it. Always false for kinds without buttons.
    pub fn click_menu_button(&mut self, button_id: i32, player: &Player) -> bool {
        let Self { behavior, kind, .. } = self;
        kind.click_menu_button(behavior, button_id, player)
    }

    /// Fills the input slots from the player's inventory for a recipe-book click.
    /// Does nothing for menus without a recipe book.
    pub(crate) fn place_recipe(
        &mut self,
        recipe: UntypedRecipeRef,
        use_max_items: bool,
        player: &Player,
    ) -> PlaceOutcome {
        let Some(grid) = self.kind.recipe_grid() else {
            return PlaceOutcome::Done;
        };
        let Ok(mut guard) = self.behavior.lock_all_containers() else {
            return PlaceOutcome::Done;
        };
        let outcome = place_recipe::place_recipe(
            &self.behavior,
            &grid,
            &mut guard,
            recipe,
            use_max_items,
            player,
            player.game_mode() == GameType::Creative,
        );
        self.slots_changed(&mut guard, player);
        outcome
    }

    /// Clears or counts crafting-grid items in the base inventory menu,
    /// returning the number cleared or counted. Returns 0 for any other menu.
    pub(crate) fn clear_or_count_crafting_items(
        &mut self,
        predicate: &dyn Fn(&ItemStack) -> bool,
        amount_to_remove: i32,
        counting_only: bool,
    ) -> i32 {
        let Some(kind) = self.kind.downcast_ref::<InventoryKind>() else {
            return 0;
        };
        let crafting_id = kind.crafting_id();
        let Ok(mut guard) = self.behavior.lock_all_containers() else {
            return 0;
        };
        let Some(crafting) = guard.get_typed_mut::<CraftingContainer>(crafting_id) else {
            return 0;
        };

        crafting.clear_or_count_matching_items(predicate, amount_to_remove, counting_only)
    }

    /// A shared handle to the base inventory menu's 2x2 crafting grid, or `None`
    /// for any other menu.
    #[cfg(test)]
    pub(crate) fn crafting_container(&self) -> Option<Shared<CraftingContainer>> {
        let kind = self.kind.downcast_ref::<InventoryKind>()?;
        Some(kind.crafting_container())
    }

    /// Recomputes the base inventory menu's crafting result. A no-op for any
    /// other menu.
    pub(crate) fn update_crafting_result(&mut self) {
        let Some(kind) = self.kind.downcast_mut::<InventoryKind>() else {
            return;
        };
        let Ok(mut guard) = self.behavior.lock_all_containers() else {
            return;
        };
        kind.update_result(&mut guard);
    }

    /// Recomputes recipe-driven slots after a change (delegates to the kind).
    fn slots_changed(&mut self, guard: &mut ContainerLockGuard, player: &Player) {
        let Self { behavior, kind, .. } = self;
        kind.slots_changed(behavior, guard, player);
    }

    /// Runs the kind's `on_open` hook, after contents are built but before they
    /// are sent to the client.
    pub fn on_open(&mut self, player: &Player) {
        let Ok(mut guard) = self.behavior().lock_all_containers() else {
            return;
        };
        let Self { behavior, kind, .. } = self;
        let notices = Self::refresh_exploration_maps(behavior, &mut guard, player);
        kind.on_open(behavior, &mut guard, player);
        drop(guard);
        for notice in notices {
            notice.send(player);
        }
    }

    /// Runs the kind's `on_tick` hook. Called once per server tick while open.
    pub fn on_tick(&mut self, player: &Player) {
        let Ok(mut guard) = self.behavior().lock_all_containers() else {
            return;
        };
        let Self { behavior, kind, .. } = self;
        let notices = Self::refresh_exploration_maps(behavior, &mut guard, player);
        kind.on_tick(behavior, &mut guard, player);
        drop(guard);
        for notice in notices {
            notice.send(player);
        }
    }

    fn refresh_exploration_maps(
        behavior: &mut MenuBehavior,
        guard: &mut ContainerLockGuard,
        player: &Player,
    ) -> Vec<ExplorationFailureNotice> {
        let world = player.get_world();
        let mut notices = Vec::new();
        for slot in behavior.slots() {
            if slot.is_fake() {
                continue;
            }
            let (changed, notice) = MapItemSavedData::refresh_exploration_stack(
                &world,
                slot.get_item_mut(guard),
                Some(player),
            );
            if changed {
                slot.set_changed(guard);
            }
            notices.extend(notice);
        }
        let (_, notice) = MapItemSavedData::refresh_exploration_stack(
            &world,
            behavior.carried_mut(),
            Some(player),
        );
        notices.extend(notice);
        notices
    }

    /// Shift-click (quick move) for a slot: the kind's override if any, else the
    /// declarative route table. Returns the item originally in the slot, or
    /// empty if nothing moved.
    fn quick_move_stack(
        &mut self,
        guard: &mut ContainerLockGuard,
        slot_index: usize,
        player: &Player,
    ) -> ItemStack {
        let Self {
            behavior,
            layout,
            kind,
            ..
        } = self;
        if let Some(result) = kind.quick_move(behavior, guard, slot_index, player) {
            result
        } else {
            layout.quick_move(behavior, guard, slot_index, player)
        }
    }

    /// Handles a click action in this menu. Packet clicks are validated via
    /// [`Click::parse`]; invalid programmatically constructed clicks are ignored.
    ///
    /// TODO: Add `tryItemClickBehaviorOverride` for bundle item support.
    pub fn clicked(&mut self, click: Click, player: &Player) {
        if !click.is_valid_for(self.behavior().slot_count()) {
            log::debug!(
                "Ignoring programmatic container click that violates parsed-click invariants: \
                 {click:?}"
            );
            return;
        }

        let Ok(armor_before) = self.armor_items() else {
            return;
        };
        let has_infinite_materials = player.game_mode() == GameType::Creative;
        if let Click::QuickCraft(action) = click {
            let outcome = {
                let Ok(mut guard) = self.behavior().lock_all_containers() else {
                    return;
                };
                let Self { behavior, kind, .. } = self;
                kind.on_drag(behavior, &mut guard, action, player)
            };
            if outcome == ClickOutcome::Consume {
                self.behavior_mut().reset_quick_craft();
            } else {
                let Self { behavior, kind, .. } = self;
                behavior.do_quick_craft(action, has_infinite_materials, player, &|slot| {
                    kind.can_drag_to(slot)
                });
            }
        } else {
            // Any non-quickcraft click resets an in-progress quickcraft.
            if self.behavior().quickcraft().is_some() {
                self.behavior_mut().reset_quick_craft();
            }

            // Menu-defined click hook. A consumed click skips default handling.
            // The guard is dropped before the default arms re-lock the same containers.
            let outcome = {
                let Ok(mut guard) = self.behavior().lock_all_containers() else {
                    return;
                };
                let Self { behavior, kind, .. } = self;
                kind.on_slot_clicked(behavior, &mut guard, click, player)
            };

            if outcome == ClickOutcome::Fallthrough {
                match click {
                    Click::Pickup { slot, button } => {
                        self.behavior_mut().do_pickup(slot, button, player);
                    }
                    Click::DropCarried { button } => {
                        self.behavior_mut().drop_carried(button, player);
                    }
                    Click::QuickMove { slot } => {
                        self.do_quick_move(slot, player);
                    }
                    Click::Swap { slot, with } => {
                        self.do_swap(slot, with, player);
                    }
                    Click::Clone { slot } => {
                        self.behavior_mut().do_clone(slot, has_infinite_materials);
                    }
                    Click::Throw { slot, whole_stack } => {
                        self.behavior_mut().do_throw(slot, whole_stack, player);
                    }
                    Click::PickupAll { slot, direction } => {
                        self.do_pickup_all(slot, direction, player);
                    }
                    Click::QuickCraft(_) => unreachable!(),
                }
            }
        }
        // Recompute recipe-driven slots after the click. A QuickCraft drag has
        // no slot on its end phase, so recompute on any non-empty menu.
        let should_recompute = match click {
            Click::DropCarried { .. } => false,
            Click::QuickCraft(_) => !self.behavior().slots().is_empty(),
            _ => true,
        };
        if should_recompute {
            let Ok(mut guard) = self.behavior().lock_all_containers() else {
                return;
            };
            self.slots_changed(&mut guard, player);
        }
        self.notify_armor_equipment_changes(player, armor_before);
    }

    /// Sets a slot on behalf of a direct player action, such as a creative mode
    /// slot packet. Reports the resulting equipment changes like [`Self::clicked`].
    pub(crate) fn set_slot_by_player(
        &mut self,
        slot_index: usize,
        stack: ItemStack,
        player: &Player,
    ) {
        let Ok(armor_before) = self.armor_items() else {
            return;
        };
        {
            let Ok(mut guard) = self.behavior().lock_all_containers() else {
                return;
            };
            let Some(slot) = self.behavior().slots().get(slot_index) else {
                return;
            };
            let previous = slot.get_item(&guard).clone();
            slot.set_by_player(&mut guard, stack, &previous);
        }
        self.notify_armor_equipment_changes(player, armor_before);
    }

    fn armor_items(&self) -> OperationResult<Vec<(EquipmentSlot, ItemStack)>> {
        let guard = self.behavior().lock_all_containers()?;
        Ok(self
            .behavior()
            .slots()
            .iter()
            .filter_map(|slot| {
                let armor_slot = slot.downcast_ref::<ArmorSlot>()?;
                Some((
                    armor_slot.equipment_slot(),
                    armor_slot.get_item(&guard).clone(),
                ))
            })
            .collect())
    }

    fn notify_armor_equipment_changes(
        &self,
        player: &Player,
        armor_before: Vec<(EquipmentSlot, ItemStack)>,
    ) {
        let Ok(armor_after) = self.armor_items() else {
            return;
        };
        for ((slot, previous), (_, current)) in armor_before.into_iter().zip(armor_after) {
            player.living().on_equip_item(slot, &previous, &current);
        }
    }

    /// Handles quick move (shift-click).
    fn do_quick_move(&mut self, slot_index: usize, player: &Player) {
        let Ok(mut guard) = self.behavior().lock_all_containers() else {
            return;
        };

        if !self.behavior().slots()[slot_index].may_pickup(&guard, player) {
            return;
        }

        let initial_item = self.behavior().slots()[slot_index].get_item(&guard).clone();
        if initial_item.is_empty() {
            return;
        }

        // Loop while the slot still holds the same item type.
        let mut result = self.quick_move_stack(&mut guard, slot_index, player);

        while !result.is_empty() {
            let current_item = self.behavior().slots()[slot_index].get_item(&guard).clone();
            if !ItemStack::is_same_item(&current_item, &result) {
                break;
            }
            result = self.quick_move_stack(&mut guard, slot_index, player);
        }
    }

    /// Handles swap (number keys for a hotbar slot, or swap-hands for the
    /// offhand).
    fn do_swap(&mut self, slot_index: usize, with: SwapTarget, player: &Player) {
        let player_inventory = ContainerRef::from(Arc::clone(&player.inventory));
        let player_inv_id = ContainerId::from_arc(&player.inventory);
        let Ok(mut guard) = self.behavior().lock_all_containers_with(player_inventory) else {
            return;
        };

        let behavior = self.behavior();
        let target_slot = &behavior.slots()[slot_index];
        let inventory_slot = with.inventory_slot();

        let target_item = target_slot.get_item(&guard).clone();
        let Some(inventory) = guard.get(player_inv_id) else {
            unreachable!("the explicitly locked player inventory must be present");
        };
        let source_item = inventory.get_item(inventory_slot).clone();

        if source_item.is_empty() && target_item.is_empty() {
            return;
        }

        if source_item.is_empty() {
            // Move target -> inventory.
            if target_slot.may_pickup(&guard, player) {
                let Some(inventory) = guard.get_mut(player_inv_id) else {
                    unreachable!("the explicitly locked player inventory must be present");
                };
                inventory.set_item(inventory_slot, target_item.clone());
                target_slot.on_swap_craft(target_item.count);
                target_slot.set_by_player(&mut guard, ItemStack::empty(), &target_item);
                if let Some(remainder) = target_slot.on_take(&mut guard, &target_item, player) {
                    player.add_item_or_drop_with_guard(
                        &mut guard,
                        remainder,
                        Prediction::Predicted,
                    );
                }
            }
        } else if target_item.is_empty() {
            // Move inventory -> target.
            if target_slot.may_place(&source_item) {
                let max_size = target_slot.get_max_stack_size_for_item(&guard, &source_item);
                if source_item.count > max_size {
                    let Some(inv) = guard.get_mut(player_inv_id) else {
                        unreachable!("the explicitly locked player inventory must be present");
                    };
                    let to_place = inv.get_item_mut(inventory_slot).split(max_size);
                    target_slot.set_by_player(&mut guard, to_place, &ItemStack::empty());
                } else {
                    let Some(inventory) = guard.get_mut(player_inv_id) else {
                        unreachable!("the explicitly locked player inventory must be present");
                    };
                    inventory.set_item(inventory_slot, ItemStack::empty());
                    target_slot.set_by_player(&mut guard, source_item, &ItemStack::empty());
                }
            }
        } else {
            // Swap target <-> inventory.
            if target_slot.may_pickup(&guard, player) && target_slot.may_place(&source_item) {
                let max_size = target_slot.get_max_stack_size_for_item(&guard, &source_item);
                if source_item.count > max_size {
                    // Source too big: place a partial stack, return target to inventory.
                    let Some(inv) = guard.get_mut(player_inv_id) else {
                        unreachable!("the explicitly locked player inventory must be present");
                    };
                    let to_place = inv.get_item_mut(inventory_slot).split(max_size);
                    target_slot.set_by_player(&mut guard, to_place, &target_item);
                    if let Some(remainder) = target_slot.on_take(&mut guard, &target_item, player) {
                        player.add_item_or_drop_with_guard(
                            &mut guard,
                            remainder,
                            Prediction::Predicted,
                        );
                    }
                    let mut displaced = target_item;
                    let Some(inventory) = guard.get_mut(player_inv_id) else {
                        unreachable!("the explicitly locked player inventory must be present");
                    };
                    let added = inventory.add(&mut displaced);
                    // Vanilla's Inventory::add consumes uninserted stacks in creative mode.
                    if !added && !player.has_infinite_materials() {
                        let _ = guard.run_unlocked(|| {
                            player.drop_item(displaced, true, Prediction::Predicted)
                        });
                    }
                } else {
                    let Some(inventory) = guard.get_mut(player_inv_id) else {
                        unreachable!("the explicitly locked player inventory must be present");
                    };
                    inventory.set_item(inventory_slot, target_item.clone());
                    target_slot.set_by_player(&mut guard, source_item, &target_item);
                    if let Some(remainder) = target_slot.on_take(&mut guard, &target_item, player) {
                        player.add_item_or_drop_with_guard(
                            &mut guard,
                            remainder,
                            Prediction::Predicted,
                        );
                    }
                }
            }
        }
    }

    /// Handles pickup all (double-click): collects matching items from all slots
    /// into the carried stack.
    fn do_pickup_all(&mut self, slot_index: usize, direction: FillDirection, player: &Player) {
        let Ok(mut guard) = self.behavior().lock_all_containers() else {
            return;
        };

        let behavior = self.behavior();
        let slot = &behavior.slots()[slot_index];
        let slot_has_item = !slot.get_item(&guard).is_empty();
        let slot_may_pickup = slot.may_pickup(&guard, player);

        if behavior.carried().is_empty() || (slot_has_item && slot_may_pickup) {
            return;
        }

        let max_stack = behavior.carried().max_stack_size();
        let carried_item = behavior.carried().clone();
        let slot_count = behavior.slots().len();

        let (start, step): (i32, i32) = match direction {
            FillDirection::Forward => (0, 1),
            FillDirection::Backward => (slot_count as i32 - 1, -1),
        };

        // First pass collects non-full stacks, second pass the full ones.
        for pass in 0..2 {
            let mut i = start;
            while i >= 0 && i < slot_count as i32 && self.behavior().carried().count < max_stack {
                let target_slot = &self.behavior().slots()[i as usize];
                let target_item = target_slot.get_item(&guard).clone();

                if !target_item.is_empty()
                    && can_item_quick_replace(&target_item, &carried_item, true)
                    && target_slot.may_pickup(&guard, player)
                    && self.can_take_item_for_pick_all(&carried_item, i as usize)
                {
                    // First pass skips full stacks, second pass includes them.
                    if pass != 0 || target_item.count != target_item.max_stack_size() {
                        let can_take = max_stack - self.behavior().carried().count;
                        let to_take = target_item.count.min(can_take);
                        let removed = target_slot.safe_take(&mut guard, to_take, can_take, player);
                        self.behavior_mut()
                            .carried_mut()
                            .grow(removed.count.min(can_take));
                    }
                }

                i += step;
            }
        }
    }
}

#[cfg(test)]
mod tests;
