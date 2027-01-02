//! Equipment slots, equipping and item use.

use steel_registry::data_components::components::KineticWeapon;
use steel_registry::data_components::vanilla_components::{KINETIC_WEAPON, USE_EFFECTS};
use steel_registry::game_events::GameEventRef;
use steel_registry::sound_event::SoundEventHolder;
use steel_registry::sound_events;

use super::Parts;
use super::{
    CEntityEvent, EntityStatus, EquipmentSlot, EquipmentSlotItem, InteractionHand,
    InteractionResult, InventoryTickContext, ItemRef, ItemStack, Living, Player,
    equipment_items_to_packet_items, vanilla_game_events,
};
use crate::behavior::{ITEM_BEHAVIORS, apply_use_remainder, tick_consumable_use};
use crate::entity::prelude::*;
use crate::entity::{LivingEntityRef, Mob};
use crate::inventory::equipment::EntityEquipment as _;

const USING_ITEM_FLAG: i8 = 1;
const OFF_HAND_ACTIVE_ITEM_FLAG: i8 = 1 << 1;

impl Living<'_> {
    /// Returns whether the item in this entity's main hand matches `predicate`.
    pub fn is_holding(&self, predicate: &mut dyn FnMut(&ItemStack) -> bool) -> bool {
        let mut holding = false;
        self.with_equipment_slot(EquipmentSlot::MainHand, &mut |item_stack| {
            holding = predicate(item_stack);
        });
        if holding {
            return true;
        }

        self.with_equipment_slot(EquipmentSlot::OffHand, &mut |item_stack| {
            holding = predicate(item_stack);
        });
        holding
    }

    /// Returns whether this entity currently has an item in `slot`.
    #[must_use]
    pub fn has_item_in_slot(&self, slot: EquipmentSlot) -> bool {
        let mut has_item = false;
        self.with_equipment_slot(slot, &mut |item_stack| {
            has_item = !item_stack.is_empty();
        });
        has_item
    }

    /// Whether a dispenser may auto equip this item onto this entity.
    #[must_use]
    pub fn can_equip_with_dispenser(&self, item_stack: &ItemStack) -> bool {
        if !self.is_alive() || self.is_spectator() {
            return false;
        }

        let Some(equippable) = item_stack.get_equippable() else {
            return false;
        };
        if !equippable.dispensable {
            return false;
        }

        let slot = equippable.slot;
        self.can_use_slot(slot)
            && equippable.can_be_equipped_by(self.entity_type())
            && !self.has_item_in_slot(slot)
            && self.can_dispenser_equip_into_slot(slot)
    }

    /// Returns whether `item_stack` may be worn in `slot`.
    #[must_use]
    pub fn is_equippable_in_slot(&self, item_stack: &ItemStack, slot: EquipmentSlot) -> bool {
        let Some(equippable) = item_stack.get_equippable() else {
            return slot == EquipmentSlot::MainHand && self.can_use_slot(EquipmentSlot::MainHand);
        };

        slot == equippable.slot
            && self.can_use_slot(equippable.slot)
            && equippable.can_be_equipped_by(self.entity_type())
    }

    /// Resolves the sound holder for equipping the stack in its designated slot.
    #[must_use]
    pub fn equip_sound<'item>(
        &self,
        slot: EquipmentSlot,
        stack: &'item ItemStack,
    ) -> Option<&'item SoundEventHolder> {
        let equippable = stack.get_equippable()?;
        if slot != equippable.slot {
            return None;
        }

        let sound = equippable.equip_sound.as_ref()?;
        if slot == EquipmentSlot::Saddle
            && sound.registry_ref() == Some(&sound_events::ENTITY_HORSE_SADDLE)
            && let Some(saddle_sound) = self.saddle_equip_sound()
        {
            return Some(saddle_sound);
        }

        Some(sound)
    }

    /// Plays the equip sound and equip game event.
    pub fn on_equip_item(&self, slot: EquipmentSlot, previous: &ItemStack, stack: &ItemStack) {
        if self.is_spectator()
            || self.is_first_tick()
            || ItemStack::is_same_item_same_components(previous, stack)
        {
            return;
        }

        if !self.is_silent()
            && let Some(sound) = self.equip_sound(slot, stack)
            && let Some(world) = self.level()
        {
            world.play_sound_holder_at(sound, self.sound_source(), self.position(), 1.0, 1.0, None);
        }

        if self.does_emit_equip_event(slot) {
            let event = if stack.get_equippable().is_some() {
                &vanilla_game_events::EQUIP
            } else {
                &vanilla_game_events::UNEQUIP
            };
            self.game_event(event);
        }
    }

    fn hand_item(&self, hand: InteractionHand) -> ItemStack {
        let mut item = ItemStack::empty();
        self.with_equipment_slot(hand.into(), &mut |stack| {
            item = stack.copy_with_count(stack.count());
        });
        item
    }

    fn adopt_use_item(&self, hand: InteractionHand, previous: &ItemStack) -> Option<ItemStack> {
        let mut equipment = self.living_base().equipment().lock();
        let item = equipment.get_ref(hand.into());
        if !ItemStack::is_same_item(item, previous) {
            return None;
        }
        let item = item.copy_with_count(item.count());
        equipment.adopt_use_item(hand);
        Some(item)
    }

    /// Applies the used stack's `use_cooldown`, which only players track.
    fn apply_item_use_cooldown(&self, stack: &ItemStack) {
        if let Some(player) = self.cast::<Player>() {
            player.apply_item_use_cooldown(stack);
        }
    }

    /// Emits event when use effects allow interaction vibrations.
    pub fn cause_use_vibration(&self, stack: &ItemStack, event: GameEventRef) {
        if Self::item_interact_vibrations(stack) {
            self.game_event(event);
        }
    }

    fn item_interact_vibrations(stack: &ItemStack) -> bool {
        stack
            .get(USE_EFFECTS)
            .is_some_and(|effects| effects.interact_vibrations)
    }

    /// Returns the active hand, if an item is in use.
    #[must_use]
    pub fn active_item_use_hand(&self) -> Option<InteractionHand> {
        self.is_using_item().then(|| self.get_used_item_hand())
    }

    /// Returns the synced using item flag.
    #[must_use]
    pub fn is_using_item(&self) -> bool {
        self.with_synced(|data| (*data.living_entity_flags.get() & USING_ITEM_FLAG) != 0)
            .unwrap_or(false)
    }

    /// Returns the hand indicated by the synced off-hand flag.
    #[must_use]
    pub fn get_used_item_hand(&self) -> InteractionHand {
        if self
            .with_synced(|data| (*data.living_entity_flags.get() & OFF_HAND_ACTIVE_ITEM_FLAG) != 0)
            .unwrap_or(false)
        {
            InteractionHand::OffHand
        } else {
            InteractionHand::MainHand
        }
    }

    /// Sets one living entity metadata flag bit.
    pub fn set_living_entity_flag(&self, flag: i8, value: bool) {
        self.with_synced(|data| {
            let flags = *data.living_entity_flags.get();
            data.living_entity_flags
                .set(if value { flags | flag } else { flags & !flag });
        });
    }

    /// Starts using the held item.
    pub fn start_using_item(&self, hand: InteractionHand) {
        let item = self.hand_item(hand);
        if item.is_empty() || self.is_using_item() {
            return;
        }

        let duration = ITEM_BEHAVIORS
            .get_behavior(item.item())
            .get_use_duration(&item, self);
        self.living_base().start_using_item(&item, duration);
        self.living_base().equipment().lock().adopt_use_item(hand);
        self.living_base()
            .queue_equipment_changes([(hand.into(), item.copy_with_count(item.count()))]);
        self.set_living_entity_flag(USING_ITEM_FLAG, true);
        self.set_living_entity_flag(OFF_HAND_ACTIVE_ITEM_FLAG, hand == InteractionHand::OffHand);
        self.cause_use_vibration(&item, &vanilla_game_events::ITEM_INTERACT_START);
    }

    /// Returns how many ticks the active item has been used.
    #[must_use]
    pub fn get_ticks_using_item(&self) -> i32 {
        if !self.is_using_item() {
            return 0;
        }
        let use_item = self.living_base().use_item();
        let duration = ITEM_BEHAVIORS
            .get_behavior(use_item.item())
            .get_use_duration(&use_item, self);
        duration - self.living_base().use_item_remaining()
    }

    /// Adopts the current hand stack if its item type matches and advances the use timer.
    pub fn updating_using_item(&self) {
        if !self.is_using_item() {
            return;
        }

        let hand = self.get_used_item_hand();
        let Some(hand_item) = self.adopt_use_item(hand, &self.living_base().use_item()) else {
            self.stop_using_item();
            return;
        };
        self.living_base().set_use_item(hand_item);
        self.update_using_item(hand);
    }

    fn update_using_item(&self, hand: InteractionHand) {
        let use_item = self.living_base().use_item();
        let remaining = self.living_base().use_item_remaining();
        let Some(world) = self.level() else {
            return;
        };
        let Some(shared) = self.shared() else {
            return;
        };
        let Some(user) = LivingEntityRef::new(&shared) else {
            return;
        };

        let behavior = ITEM_BEHAVIORS.get_behavior(use_item.item());
        tick_consumable_use(&use_item, self, remaining);
        if let Some(kinetic_weapon) = use_item.get(KINETIC_WEAPON) {
            let ticks_used = behavior.get_use_duration(&use_item, self) - remaining;
            self.tick_kinetic_weapon(kinetic_weapon, &use_item, hand, ticks_used);
            if !self.is_using_item() {
                return;
            }
            let Some(hand_item) = self.adopt_use_item(hand, &use_item) else {
                self.stop_using_item();
                return;
            };
            self.living_base().set_use_item(hand_item);
        } else {
            let mut stack = use_item;
            behavior.on_use_tick(&world, user, &mut stack, remaining);
            if !self.is_using_item() {
                return;
            }
            self.living_base()
                .set_use_item(stack.copy_with_count(stack.count()));
            self.living_base()
                .equipment()
                .lock()
                .write_use_item(hand, stack);
        }

        let use_on_release = behavior.use_on_release(&self.living_base().use_item());
        if self.living_base().decrement_use_item_remaining() == 0 && !use_on_release {
            self.complete_using_item();
        }
    }

    /// Releases the active item and invokes its release hook.
    pub fn release_using_item(&self) {
        let hand = self.get_used_item_hand();
        let use_item = self.living_base().use_item();
        if !use_item.is_empty()
            && let Some(hand_item) = self.adopt_use_item(hand, &use_item)
        {
            self.living_base()
                .set_use_item(hand_item.copy_with_count(hand_item.count()));
            let stack_before_using = hand_item.copy_with_count(hand_item.count());
            let mut item = hand_item;
            let Some(world) = self.level() else {
                self.stop_using_item();
                return;
            };
            let Some(shared) = self.shared() else {
                self.stop_using_item();
                return;
            };
            let Some(user) = LivingEntityRef::new(&shared) else {
                self.stop_using_item();
                return;
            };
            let behavior = ITEM_BEHAVIORS.get_behavior(item.item());
            let apply_side_effects = behavior.release_using(
                &mut item,
                &world,
                user,
                self.living_base().use_item_remaining(),
            );
            self.living_base()
                .set_use_item(item.copy_with_count(item.count()));
            if apply_side_effects {
                self.apply_item_use_cooldown(&stack_before_using);
                let result = apply_use_remainder(
                    &stack_before_using,
                    item.copy_with_count(item.count()),
                    &user.living(),
                );
                self.living_base().equipment().lock().write_use_result(
                    hand,
                    item.copy_with_count(item.count()),
                    result,
                );
            } else {
                let unchanged = item.copy_with_count(item.count());
                self.living_base()
                    .equipment()
                    .lock()
                    .write_use_item(hand, unchanged);
            }
            if behavior.use_on_release(&item) {
                self.updating_using_item();
            }
        }
        self.stop_using_item();
    }

    /// Stops use without calling the release hook.
    pub fn stop_using_item(&self) {
        let was_using_item = self.is_using_item();
        self.set_living_entity_flag(USING_ITEM_FLAG, false);
        if was_using_item && self.use_item_interact_vibrations() {
            self.game_event(&vanilla_game_events::ITEM_INTERACT_FINISH);
        }
        self.living_base().clear_use_item();
    }

    fn use_item_interact_vibrations(&self) -> bool {
        let hand = self.get_used_item_hand();
        if let Some(player) = self.cast::<Player>() {
            let inventory = player.inventory.lock();
            if inventory.holds_use_item(hand) {
                return Self::item_interact_vibrations(inventory.get_item_in_hand(hand));
            }
        }
        Self::item_interact_vibrations(&self.living_base().use_item())
    }

    /// Refreshes transient item and enchantment attribute modifiers for one equipment slot.
    pub fn refresh_equipment_attribute_modifiers(&self, slot: EquipmentSlot) {
        self.with_equipment_slot(slot, &mut |item_stack| {
            self.living_base()
                .refresh_equipment_attribute_modifiers(slot, item_stack);
        });
    }

    /// Detects living equipment changes once per tick.
    pub fn detect_equipment_updates(&self) {
        let mut changes = self.living_base().collect_equipment_changes();
        if changes.is_empty() {
            return;
        }

        for (slot, _, current) in &changes {
            self.living_base()
                .refresh_equipment_attribute_modifiers(*slot, current);
        }

        let main_hand = changes
            .iter()
            .find(|(slot, _, _)| *slot == EquipmentSlot::MainHand);
        let offhand = changes
            .iter()
            .find(|(slot, _, _)| *slot == EquipmentSlot::OffHand);
        let hands_swapped = main_hand.zip(offhand).is_some_and(
            |((_, previous_main, current_main), (_, previous_off, current_off))| {
                ItemStack::matches(current_main, previous_off)
                    && ItemStack::matches(current_off, previous_main)
            },
        );

        if hands_swapped {
            if let Some(world) = self.level() {
                world.broadcast_to_entity_trackers(
                    self.id(),
                    CEntityEvent {
                        entity_id: self.id(),
                        event: EntityStatus::SwapHands,
                    },
                    None,
                );
            }
            changes.retain(|(slot, _, _)| {
                !matches!(slot, EquipmentSlot::MainHand | EquipmentSlot::OffHand)
            });
        }

        self.living_base().queue_equipment_changes(
            changes
                .into_iter()
                .map(|(slot, _, current)| (slot, current)),
        );
    }

    /// Packs living equipment slots for initial spawn pairing.
    #[must_use]
    pub fn pack_living_equipment(&self) -> Vec<EquipmentSlotItem> {
        equipment_items_to_packet_items(self.living_base().equipment().lock().non_empty_items())
    }

    /// Drains dirty living equipment slots for tracker sync.
    #[must_use]
    pub fn drain_dirty_living_equipment(&self) -> Vec<EquipmentSlotItem> {
        equipment_items_to_packet_items(self.living_base().drain_equipment_changes())
    }
}

/// Mob kinetic weapon contact damage awaits a shared stab attack.
pub const fn tick_kinetic_weapon<E: Parts>(
    _entity: &E,
    _kinetic_weapon: &KineticWeapon,
    _stack: &ItemStack,
    _hand: InteractionHand,
    _ticks_used: i32,
) {
}

/// Finishes using the active item, or releases it when the hand stack changed.
pub fn complete_using_item<E: Parts>(entity: &E) {
    let living = &entity.living();
    let hand = living.get_used_item_hand();
    let use_item = living.living_base().use_item();
    let (holds_use_item, hand_item) = {
        let equipment = living.living_base().equipment().lock();
        let hand_item = equipment.get_ref(hand.into());
        (
            equipment.holds_use_item(hand),
            hand_item.copy_with_count(hand_item.count()),
        )
    };
    if !holds_use_item || !ItemStack::matches(&use_item, &hand_item) {
        living.release_using_item();
        return;
    }
    if use_item.is_empty() || !living.is_using_item() {
        return;
    }

    let Some(world) = living.level() else {
        return;
    };
    let Some(shared) = living.shared() else {
        return;
    };
    let Some(user) = LivingEntityRef::new(&shared) else {
        return;
    };

    let behavior = ITEM_BEHAVIORS.get_behavior(use_item.item());
    let mut item = hand_item;
    let stack_before_finish = item.copy_with_count(item.count());
    let result = behavior.finish_using(&mut item, &world, user);
    living.living_base().set_use_item(item);
    living.apply_item_use_cooldown(&stack_before_finish);
    living
        .living_base()
        .equipment()
        .lock()
        .write_use_result(hand, stack_before_finish, result);
    living.stop_using_item();
}

/// Checks if the entity is blocking with a shield or similar item.
#[must_use]
pub fn is_blocking<E: Parts>(entity: &E) -> bool {
    entity.living().item_blocking_with().is_some()
}

/// Visits the item in a living entity equipment slot.
pub fn with_equipment_slot<E: Parts>(
    entity: &E,
    slot: EquipmentSlot,
    visitor: &mut dyn FnMut(&ItemStack),
) {
    let living = &entity.living();
    let equipment = living.living_base().equipment().lock();
    visitor(equipment.get_ref(slot));
}

/// Ticks every equipped item.
pub fn tick_equipment<E: Parts>(entity: &E) {
    let living = &entity.living();
    let (Some(world), Some(owner)) = (living.level(), living.cast::<Living<'_>>()) else {
        return;
    };
    InventoryTickContext::tick_equipment(&world, &owner, EquipmentSlot::ALL);
}

/// Mutates the item in a living entity equipment slot.
pub fn with_equipment_slot_mut<E: Parts>(
    entity: &E,
    slot: EquipmentSlot,
    visitor: &mut dyn FnMut(&mut ItemStack),
) {
    let living = &entity.living();
    let mut equipment = living.living_base().equipment().lock();
    visitor(equipment.get_mut(slot));
}

/// Default for entities without a saddle sound override.
#[must_use]
pub const fn saddle_equip_sound<E: Parts>(_entity: &E) -> Option<&'static SoundEventHolder> {
    None
}

/// Whether changing `slot` emits the equip game event. Every slot does by default.
#[must_use]
pub const fn does_emit_equip_event<E: Parts>(_entity: &E, _slot: EquipmentSlot) -> bool {
    true
}

/// Equips one of the player's held items into an empty slot on this entity.
pub fn interact_living_entity_with_equippable<E: Parts>(
    entity: &E,
    player: &Player,
    hand: InteractionHand,
) -> InteractionResult {
    let living = &entity.living();
    let item_stack = {
        let inventory = player.inventory.lock();
        let item_stack = inventory.get_item_in_hand(hand);
        item_stack.copy_with_count(item_stack.count())
    };
    let Some(equippable) = item_stack.get_equippable() else {
        return InteractionResult::Pass;
    };
    if !equippable.equip_on_interact {
        return InteractionResult::Pass;
    }

    let slot = equippable.slot;
    if !living.is_equippable_in_slot(&item_stack, slot) || !living.is_alive() {
        return InteractionResult::Pass;
    }

    let equipped = {
        let mut equipment = living.living_base().equipment().lock();
        if !equipment.get_ref(slot).is_empty() {
            return InteractionResult::Pass;
        }

        let mut inventory = player.inventory.lock();
        if !living.is_equippable_in_slot(inventory.get_item_in_hand(hand), slot) {
            return InteractionResult::Pass;
        }

        let equipped = inventory.split_item_in_hand(hand, 1);
        if equipped.is_empty() {
            return InteractionResult::Pass;
        }

        equipment.set(slot, equipped);
        equipment.get_ref(slot).copy_with_count(1)
    };

    living.on_equip_item(slot, &ItemStack::empty(), &equipped);
    if let Some(mob) = living.cast::<Mob<'_>>() {
        mob.set_guaranteed_drop(slot);
    }
    InteractionResult::Success
}

/// Returns whether equipment durability should be skipped for this entity.
#[must_use]
pub const fn has_infinite_materials<E: Parts>(_entity: &E) -> bool {
    false
}

/// No op for mobs. Players handle extra items.
pub fn handle_extra_items_created_on_use<E: Parts>(_entity: &E, _extra: ItemStack) {}

/// Called after an equipped item breaks.
pub fn on_equipped_item_broken<E: Parts>(entity: &E, _item: ItemRef, slot: EquipmentSlot) {
    let living = &entity.living();
    living.broadcast_entity_event(slot.into());
    living
        .living_base()
        .remove_equipment_attribute_modifiers(slot);
}
