//! Hopper block entity.
//!
//! Mirrors vanilla `HopperBlockEntity`: a five-slot randomizable container that
//! pushes one item per transfer into the container it faces and pulls one item
//! per transfer from the container (or item entities) above it.
use std::sync::{
    Arc, Weak,
    atomic::{AtomicI32, AtomicI64, Ordering},
};

use glam::DVec3;
use simdnbt::borrow::{BaseNbtCompound, NbtCompound as NbtCompoundView};
use simdnbt::owned::NbtCompound;
use smallvec::{SmallVec, smallvec};
use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::blocks::properties::{BlockStateProperties, Direction};
use steel_registry::blocks::shapes::is_shape_full_block;
use steel_registry::data_components::vanilla_components::SeededContainerLoot;
use steel_registry::item_stack::ItemStack;
use steel_registry::vanilla_block_entity_types;
use steel_registry::vanilla_block_tags::BlockTag;
use steel_utils::{
    BlockPos, BlockStateId, Downcast as _, DowncastType, DowncastTypeKey, WorldAabb, translations,
};
use text_components::TextComponent;

use crate::behavior::blocks::ChestBlock;
use crate::behavior::{BLOCK_BEHAVIORS, BlockCollisionContext};
use crate::block_entity::{
    BlockEntity, BlockEntityBase, ImplicitComponentGetter, RandomizableContainer,
    SharedBlockEntity, container_properties::ContainerProperties,
    randomizable_container::RandomizableContainerStorage,
};
use crate::entity::{Entity, RemovalReason, entities::ItemEntity};
use crate::inventory::container::Container;
use crate::inventory::lock::{ContainerLockGuard, ContainerRef};
use crate::loot::LootResult;
use crate::nameable::Nameable;
use crate::player::Player;
use crate::world::{LevelReader, World};

/// Number of slots in a hopper.
pub const HOPPER_SLOTS: usize = 5;
/// Ticks a hopper waits after a successful transfer (vanilla `MOVE_ITEM_SPEED`).
const MOVE_ITEM_SPEED: i32 = 8;
/// Vanilla `NO_COOLDOWN_TIME`.
const NO_COOLDOWN_TIME: i32 = -1;

/// Vanilla `Hopper.SUCK_AABB` (`Block.column(16, 11, 32)`), in block-local coordinates.
const SUCK_MIN: DVec3 = DVec3::new(0.0, 11.0 / 16.0, 0.0);
const SUCK_MAX: DVec3 = DVec3::new(1.0, 2.0, 1.0);

/// A hopper's inventory, lazy loot, and transfer cooldown.
pub struct HopperBlockEntity {
    storage: RandomizableContainerStorage,
    properties: ContainerProperties,
    /// Vanilla `cooldownTime`. Atomic so a neighboring hopper can delay this
    /// one without taking any inventory lock.
    cooldown_time: AtomicI32,
    /// Vanilla `tickedGameTime`.
    ticked_game_time: AtomicI64,
}

// SAFETY: This Steel-owned key uniquely identifies `HopperBlockEntity`.
unsafe impl DowncastType for HopperBlockEntity {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:block_entity/hopper");
}

/// A container found by vanilla `HopperBlockEntity.getContainerAt`.
///
/// Double chests are split into their independently locked halves, in
/// vanilla `CompoundContainer` order.
struct AttachedContainer {
    owners: SmallVec<[SharedBlockEntity; 2]>,
    containers: SmallVec<[ContainerRef; 2]>,
}

impl AttachedContainer {
    fn set_changed(&self) {
        for owner in &self.owners {
            owner.set_changed();
        }
    }

    fn as_hopper(&self) -> Option<&HopperBlockEntity> {
        match self.owners.as_slice() {
            [owner] => owner.downcast_ref::<HopperBlockEntity>(),
            _ => None,
        }
    }
}

impl HopperBlockEntity {
    /// Creates a hopper with independent inventory storage.
    #[must_use]
    pub fn new(level: Weak<World>, pos: BlockPos, state: BlockStateId) -> Self {
        Self {
            storage: RandomizableContainerStorage::new(
                &vanilla_block_entity_types::HOPPER,
                HOPPER_SLOTS,
                level,
                pos,
                state,
            ),
            properties: ContainerProperties::default(),
            cooldown_time: AtomicI32::new(NO_COOLDOWN_TIME),
            ticked_game_time: AtomicI64::new(0),
        }
    }

    /// Checks the lock and the spectator restriction on unopened loot.
    pub(crate) fn can_open(&self, player: &Player) -> bool {
        (!player.is_spectator() || self.loot_table().is_none()) && self.properties.can_open(player)
    }

    fn cooldown(&self) -> i32 {
        self.cooldown_time.load(Ordering::Relaxed)
    }

    fn set_cooldown(&self, time: i32) {
        self.cooldown_time.store(time, Ordering::Relaxed);
    }

    fn is_on_cooldown(&self) -> bool {
        self.cooldown() > 0
    }

    fn is_on_custom_cooldown(&self) -> bool {
        self.cooldown() > MOVE_ITEM_SPEED
    }

    fn facing(&self) -> Direction {
        self.get_block_state()
            .get_value(&BlockStateProperties::FACING_HOPPER)
    }

    /// Vanilla `HopperBlockEntity.pushItemsTick`.
    fn push_items_tick(&self, world: &Arc<World>) {
        self.cooldown_time.fetch_sub(1, Ordering::Relaxed);
        self.ticked_game_time
            .store(world.game_time(), Ordering::Relaxed);
        if !self.is_on_cooldown() {
            self.set_cooldown(0);
            self.try_move_items(world, || self.suck_in_items(world));
        }
    }

    /// Vanilla `HopperBlockEntity.tryMoveItems`.
    fn try_move_items(&self, world: &Arc<World>, action: impl FnOnce() -> bool) -> bool {
        let state = self.get_block_state();
        if self.is_on_cooldown() || !state.get_value(&BlockStateProperties::ENABLED) {
            return false;
        }

        let Some((is_empty, is_full)) =
            self.with_own_items(|hopper| (hopper.is_empty(), inventory_full(hopper)))
        else {
            return false;
        };

        let mut changed = false;
        if !is_empty {
            changed = self.eject_items(world);
        }
        if !is_full {
            changed |= action();
        }

        if changed {
            self.set_cooldown(MOVE_ITEM_SPEED);
            self.set_changed();
        }
        changed
    }

    const fn items_ref(&self) -> &ContainerRef {
        &self.storage.container_ref
    }

    /// Locks only this hopper's inventory.
    fn with_own_items<R>(&self, f: impl FnOnce(&mut dyn Container) -> R) -> Option<R> {
        let id = self.items_ref().container_id();
        let mut guard = ContainerLockGuard::lock_all(&[self.items_ref()]).ok()?;
        guard.get_mut(id).map(f)
    }

    /// Vanilla `HopperBlockEntity.ejectItems`.
    fn eject_items(&self, world: &Arc<World>) -> bool {
        let facing = self.facing();
        let Some(target) = get_container_at(world, self.get_block_pos().relative(facing)) else {
            return false;
        };
        let direction = facing.opposite();

        let Some(outcome) =
            with_locked_pair(self.items_ref(), &target.containers, |hopper, target| {
                if is_full_container(target, direction) {
                    return None;
                }
                for slot in 0..hopper.get_container_size() {
                    let stack = hopper.get_item(slot);
                    if stack.is_empty() {
                        continue;
                    }
                    let moved = add_item(target, stack.copy_with_count(1), Some(direction));
                    if moved.remainder.is_empty() {
                        hopper.get_item_mut(slot).shrink(1);
                        return Some(moved.filled_empty_container);
                    }
                }
                None
            })
            .flatten()
        else {
            return false;
        };

        if outcome && let Some(target_hopper) = target.as_hopper() {
            self.delay_filled_hopper(target_hopper);
        }
        target.set_changed();
        true
    }

    /// Vanilla's cooldown reset for a hopper that was empty before receiving
    /// an item from `self` (part of `tryMoveInItem`).
    fn delay_filled_hopper(&self, target: &HopperBlockEntity) {
        if target.is_on_custom_cooldown() {
            return;
        }
        let skip_tick = target.ticked_game_time.load(Ordering::Relaxed)
            >= self.ticked_game_time.load(Ordering::Relaxed);
        target.set_cooldown(MOVE_ITEM_SPEED - i32::from(skip_tick));
    }

    /// Vanilla `HopperBlockEntity.suckInItems`.
    fn suck_in_items(&self, world: &Arc<World>) -> bool {
        let above = self.get_block_pos().above();
        if let Some(source) = get_container_at(world, above) {
            let moved = with_locked_pair(self.items_ref(), &source.containers, |hopper, source| {
                for slot in slots_for(source, Direction::Down) {
                    let stack = source.get_item(slot);
                    if stack.is_empty() || !source.can_take(&*hopper, slot, stack, Direction::Down)
                    {
                        continue;
                    }
                    let one = stack.copy_with_count(1);
                    let moved = add_item(&mut Compound::single(hopper), one, None);
                    if moved.remainder.is_empty() {
                        source.get_item_mut(slot).shrink(1);
                        return true;
                    }
                }
                false
            })
            .unwrap_or(false);
            if moved {
                source.set_changed();
            }
            return moved;
        }

        let state = world.get_block_state(above);
        let is_blocked = is_collision_shape_full_block(world, above, state)
            && !state.get_block().has_tag(&BlockTag::DOES_NOT_BLOCK_HOPPERS);
        if is_blocked {
            return false;
        }

        let origin = block_origin(self.get_block_pos());
        let min = origin + SUCK_MIN;
        let max = origin + SUCK_MAX;
        let suck_area = WorldAabb::from_min_max(min, max);
        let items = world.get_entities_of_class_matching(&suck_area, |entity| {
            entity.is_alive() && entity.downcast_ref::<ItemEntity>().is_some()
        });
        items.iter().any(|entity| {
            entity
                .downcast_ref::<ItemEntity>()
                .is_some_and(|item| self.add_item_entity(item))
        })
    }

    /// Vanilla `HopperBlockEntity.addItem(Container, ItemEntity)`.
    fn add_item_entity(&self, entity: &ItemEntity) -> bool {
        let Some(remainder) = self.with_own_items(|hopper| {
            add_item(&mut Compound::single(hopper), entity.get_item(), None).remainder
        }) else {
            return false;
        };
        let consumed = remainder.is_empty();
        entity.set_item(remainder);
        if consumed {
            entity.set_removed(RemovalReason::Discarded);
        }
        consumed
    }

    /// Vanilla `HopperBlockEntity.entityInside`.
    pub(crate) fn entity_inside(&self, world: &Arc<World>, pos: BlockPos, entity: &dyn Entity) {
        let Some(item) = entity.downcast_ref::<ItemEntity>() else {
            return;
        };
        if item.get_item().is_empty() {
            return;
        }
        let offset = -block_origin(pos);
        let local_box = entity.bounding_box().translate(offset);
        let suck_box = WorldAabb::from_min_max(SUCK_MIN, SUCK_MAX);
        if local_box.intersects(suck_box) {
            self.try_move_items(world, || self.add_item_entity(item));
        }
    }
}

/// Vanilla `HopperBlockEntity.getContainerAt(Level, BlockPos)`.
///
/// Entity containers (minecarts with chests or hoppers) are not consulted
/// yet because Steel has no container entities.
fn get_container_at(world: &World, pos: BlockPos) -> Option<AttachedContainer> {
    let state = world.get_block_state(pos);
    let block_entity = world.get_block_entity(pos)?;
    // TODO: Consult `WorldlyContainerHolder` blocks (the composter) once it exposes
    // its automation container, and container entities once they exist.
    if block_entity.get_type() == &vanilla_block_entity_types::CHEST {
        let chest = ChestBlock::get_container(state, world, pos, true)?;
        return Some(AttachedContainer {
            owners: chest.owners,
            containers: chest.containers,
        });
    }
    let container = block_entity.container_ref()?;
    Some(AttachedContainer {
        owners: smallvec![block_entity],
        containers: smallvec![container],
    })
}

fn block_origin(pos: BlockPos) -> DVec3 {
    DVec3::new(f64::from(pos.x()), f64::from(pos.y()), f64::from(pos.z()))
}

fn is_collision_shape_full_block(world: &World, pos: BlockPos, state: BlockStateId) -> bool {
    let shape = BLOCK_BEHAVIORS
        .get_behavior(state.get_block())
        .get_collision_shape(state, world, pos, BlockCollisionContext::empty());
    is_shape_full_block(shape)
}

/// Locks the hopper together with the halves of another container and runs `f`
/// on the hopper and a compound view of the other container.
fn with_locked_pair<R>(
    hopper: &ContainerRef,
    other: &[ContainerRef],
    f: impl FnOnce(&mut dyn Container, &mut Compound<'_>) -> R,
) -> Option<R> {
    let hopper_id = hopper.container_id();
    if other.iter().any(|c| c.container_id() == hopper_id) {
        return None;
    }
    let mut refs: SmallVec<[&ContainerRef; 3]> = smallvec![hopper];
    refs.extend(other.iter());
    let mut guard = ContainerLockGuard::lock_all(&refs).ok()?;
    match other {
        [single] => {
            let [hopper, part] = guard.get_disjoint_mut([hopper_id, single.container_id()])?;
            Some(f(hopper, &mut Compound::single(part)))
        }
        [first, second] => {
            let [hopper, a, b] =
                guard.get_disjoint_mut([hopper_id, first.container_id(), second.container_id()])?;
            Some(f(
                hopper,
                &mut Compound {
                    parts: smallvec![a, b],
                },
            ))
        }
        _ => None,
    }
}

/// A view over one container, or the halves of a vanilla `CompoundContainer`.
struct Compound<'c> {
    parts: SmallVec<[&'c mut dyn Container; 2]>,
}

/// Slot indices visited by a transfer; large enough for a double chest.
type SlotList = SmallVec<[usize; 54]>;

impl<'c> Compound<'c> {
    fn single(container: &'c mut dyn Container) -> Self {
        Self {
            parts: smallvec![container],
        }
    }

    fn size(&self) -> usize {
        self.parts
            .iter()
            .map(|part| part.get_container_size())
            .sum()
    }

    fn locate(&self, mut slot: usize) -> (usize, usize) {
        for (index, part) in self.parts.iter().enumerate() {
            let size = part.get_container_size();
            if slot < size {
                return (index, slot);
            }
            slot -= size;
        }
        unreachable!("compound container slot out of range");
    }

    fn get_item(&self, slot: usize) -> &ItemStack {
        let (part, slot) = self.locate(slot);
        self.parts[part].get_item(slot)
    }

    fn get_item_mut(&mut self, slot: usize) -> &mut ItemStack {
        let (part, slot) = self.locate(slot);
        self.parts[part].get_item_mut(slot)
    }

    fn set_item(&mut self, slot: usize, stack: ItemStack) {
        let (part, slot) = self.locate(slot);
        self.parts[part].set_item(slot, stack);
    }

    fn is_empty(&self) -> bool {
        self.parts.iter().all(|part| part.is_empty())
    }

    /// Vanilla `WorldlyContainer.getSlotsForFace`; compounds are never worldly.
    fn slots_for_face(&self, direction: Direction) -> Option<&'static [usize]> {
        match self.parts.as_slice() {
            [single] => single.slots_for_face(direction),
            _ => None,
        }
    }

    /// Vanilla `HopperBlockEntity.canPlaceItemInContainer`.
    fn can_place(&self, slot: usize, stack: &ItemStack, direction: Option<Direction>) -> bool {
        let single = self.parts.len() == 1;
        let (part, slot) = self.locate(slot);
        let part = &*self.parts[part];
        part.can_place_item(slot, stack)
            && (!single
                || direction.is_none_or(|face| part.can_place_item_through_face(slot, stack, face)))
    }

    /// Vanilla `HopperBlockEntity.canTakeItemFromContainer`.
    ///
    /// `CompoundContainer` keeps `Container.canTakeItem`'s default of `true`.
    fn can_take(
        &self,
        destination: &dyn Container,
        slot: usize,
        stack: &ItemStack,
        direction: Direction,
    ) -> bool {
        match self.parts.as_slice() {
            [single] => {
                single.can_take_item(destination, slot, stack)
                    && single.can_take_item_through_face(slot, stack, direction)
            }
            _ => true,
        }
    }
}

/// Vanilla `HopperBlockEntity.getSlots`.
fn slots_for(container: &Compound<'_>, direction: Direction) -> SlotList {
    container.slots_for_face(direction).map_or_else(
        || (0..container.size()).collect(),
        |slots| slots.iter().copied().collect(),
    )
}

/// Vanilla `HopperBlockEntity.isFullContainer`.
fn is_full_container(container: &Compound<'_>, direction: Direction) -> bool {
    slots_for(container, direction).into_iter().all(|slot| {
        let stack = container.get_item(slot);
        !stack.is_empty() && stack.count() >= stack.max_stack_size()
    })
}

/// Vanilla `HopperBlockEntity.inventoryFull`.
fn inventory_full(hopper: &dyn Container) -> bool {
    hopper
        .items()
        .iter()
        .all(|stack| !stack.is_empty() && stack.count() == stack.max_stack_size())
}

/// Result of vanilla `HopperBlockEntity.addItem`.
struct AddItemResult {
    remainder: ItemStack,
    /// Whether some insertion succeeded while the destination was empty, which
    /// is when vanilla delays a receiving hopper.
    filled_empty_container: bool,
}

/// Vanilla `HopperBlockEntity.addItem(Container, Container, ItemStack, Direction)`.
fn add_item(
    container: &mut Compound<'_>,
    mut stack: ItemStack,
    direction: Option<Direction>,
) -> AddItemResult {
    let slots = match direction.and_then(|face| container.slots_for_face(face)) {
        Some(slots) => slots.iter().copied().collect(),
        None => (0..container.size()).collect::<SlotList>(),
    };
    let mut filled_empty_container = false;
    for slot in slots {
        if stack.is_empty() {
            break;
        }
        stack = try_move_in_item(
            container,
            stack,
            slot,
            direction,
            &mut filled_empty_container,
        );
    }
    AddItemResult {
        remainder: stack,
        filled_empty_container,
    }
}

/// Vanilla `HopperBlockEntity.tryMoveInItem`.
fn try_move_in_item(
    container: &mut Compound<'_>,
    mut stack: ItemStack,
    slot: usize,
    direction: Option<Direction>,
    filled_empty_container: &mut bool,
) -> ItemStack {
    if !container.can_place(slot, &stack, direction) {
        return stack;
    }
    let was_empty = container.is_empty();
    let success = if container.get_item(slot).is_empty() {
        container.set_item(slot, stack);
        stack = ItemStack::empty();
        true
    } else if can_merge_items(container.get_item(slot), &stack) {
        let current = container.get_item_mut(slot);
        let space = stack.max_stack_size() - current.count();
        let count = stack.count().min(space);
        stack.shrink(count);
        current.grow(count);
        count > 0
    } else {
        false
    };
    if success && was_empty {
        *filled_empty_container = true;
    }
    stack
}

/// Vanilla `HopperBlockEntity.canMergeItems`.
fn can_merge_items(a: &ItemStack, b: &ItemStack) -> bool {
    a.count() <= a.max_stack_size() && ItemStack::is_same_item_same_components(a, b)
}

impl BlockEntity for HopperBlockEntity {
    fn base(&self) -> &BlockEntityBase {
        &self.storage.base
    }

    fn load_additional(&self, nbt: &BaseNbtCompound<'_>) {
        self.properties.load(nbt);
        self.storage.load_additional(nbt);
        let view: NbtCompoundView<'_, '_> = nbt.into();
        self.set_cooldown(view.int("TransferCooldown").unwrap_or(NO_COOLDOWN_TIME));
    }

    fn save_additional(&self, nbt: &mut NbtCompound) {
        self.properties.save(nbt);
        self.storage.save_additional(nbt);
        nbt.insert("TransferCooldown", self.cooldown());
    }

    fn pre_remove_side_effects(&self, pos: BlockPos, _state: BlockStateId) {
        self.storage.pre_remove_side_effects(pos);
    }

    fn apply_implicit_components(&self, components: &mut ImplicitComponentGetter<'_>) {
        self.properties.apply_components(components);
        self.storage.apply_implicit_components(components);
    }

    fn container_ref(&self) -> Option<ContainerRef> {
        Some(self.storage.container_ref.clone())
    }

    fn as_nameable(&self) -> Option<&dyn Nameable> {
        Some(self)
    }

    fn as_randomizable_container(&self) -> Option<&dyn RandomizableContainer> {
        Some(self)
    }

    fn tick(&self, world: &Arc<World>) {
        self.push_items_tick(world);
    }
}

impl RandomizableContainer for HopperBlockEntity {
    fn loot_table(&self) -> Option<SeededContainerLoot> {
        self.storage.loot_table()
    }

    fn set_loot_table(&self, loot: Option<SeededContainerLoot>) {
        self.storage.set_loot_table(loot);
    }

    fn unpack_loot_table(&self, player: Option<&Player>) -> LootResult<()> {
        self.storage.unpack_loot_table(player)
    }
}

impl Nameable for HopperBlockEntity {
    fn custom_name(&self) -> Option<TextComponent> {
        self.properties.custom_name()
    }

    fn name(&self) -> TextComponent {
        self.properties
            .custom_name()
            .unwrap_or_else(|| translations::CONTAINER_HOPPER.msg().component())
    }
}

#[cfg(test)]
#[path = "hopper/tests.rs"]
mod tests;
