//! Brewing stand block entity and inventory.

use std::array;
use std::mem;
use std::sync::{Arc, Weak};

use simdnbt::ToNbtTag as _;
use simdnbt::borrow::{BaseNbtCompound as BorrowedNbtCompound, NbtCompound as NbtCompoundView};
use simdnbt::owned::{NbtCompound, NbtList, NbtTag};
use smallvec::SmallVec;
use text_components::TextComponent;

use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::blocks::properties::{BlockStateProperties, BoolProperty, Direction};
use steel_registry::data_components::vanilla_components::{BREWING_FUEL, BrewingFuel, CONTAINER};
use steel_registry::data_components::{DataComponentMap, ItemContainerContents};
use steel_registry::item_stack::ItemStack;
use steel_registry::items::ItemRef;
use steel_registry::level_events::SOUND_BREWING_STAND_BREW;
use steel_registry::recipe::{
    BrewingInput, BrewingRecipe, CachedRecipeCheck, PotionIngredient, RecipeProperty,
    vanilla_recipe_types,
};
use steel_registry::{REGISTRY, vanilla_block_entity_types, vanilla_items};
use steel_utils::locks::IntoShared;
use steel_utils::nbt::NbtValueInput as _;
use steel_utils::random::legacy_random::LegacyRandom;
use steel_utils::translations;
use steel_utils::types::UpdateFlags;
use steel_utils::{
    BlockPos, BlockStateId, DowncastType, DowncastTypeKey, TICKS_PER_SECOND, locks::SyncMutex,
};

use crate::block_entity::container_properties::ContainerProperties;
use crate::block_entity::{BlockEntity, BlockEntityBase, ImplicitComponentGetter};
use crate::inventory::container::{Container, load_all_items};
use crate::inventory::lock::{ContainerRef, SharedContainer};
use crate::inventory::menu::{DataSlot, MenuBehavior};
use crate::loot::{ContextNumberProvider, LootContext};
use crate::nameable::Nameable;
use crate::player::Player;
use crate::world::World;

/// Number of slots in a brewing stand.
pub const BREWING_STAND_SLOTS: usize = 5;
const SLOT_POTION_0: usize = 0;
const SLOT_POTION_1: usize = 1;
const SLOT_POTION_2: usize = 2;
pub const SLOT_INGREDIENT: usize = 3;
pub const SLOT_FUEL: usize = 4;

pub const POTION_SLOTS: [usize; 3] = [SLOT_POTION_0, SLOT_POTION_1, SLOT_POTION_2];

const SLOTS_FOR_UP: &[usize] = &[SLOT_INGREDIENT];
const SLOTS_FOR_DOWN: &[usize] = &[SLOT_POTION_0, SLOT_POTION_1, SLOT_POTION_2, SLOT_INGREDIENT];
const SLOTS_FOR_SIDES: &[usize] = &[SLOT_POTION_0, SLOT_POTION_1, SLOT_POTION_2, SLOT_FUEL];

const DATA_BREW_TIME: usize = 0;
const DATA_FUEL_USES: usize = 1;
const DATA_TOTAL_BREW_TIME: usize = 2;
const DATA_TOTAL_FUEL_USES: usize = 3;
pub const BREWING_DATA_SLOTS: usize = 4;

const BREWING_TIME_SECONDS: i32 = 20;
const BREW_TICKS: i32 = BREWING_TIME_SECONDS * TICKS_PER_SECOND;
const DEFAULT_BREW_TIME: i32 = 0;
const DEFAULT_TOTAL_BREW_TIME: i32 = BREW_TICKS;
const DEFAULT_FUEL: i32 = 0;
const DEFAULT_FUEL_USES: i32 = 20;
const DEFAULT_SPEED_MULTIPLIER: f32 = 1.0;
const INLINE_BREWING_REMAINDERS: usize = 1;

const HAS_BOTTLE: [&BoolProperty; POTION_SLOTS.len()] = [
    &BlockStateProperties::HAS_BOTTLE_0,
    &BlockStateProperties::HAS_BOTTLE_1,
    &BlockStateProperties::HAS_BOTTLE_2,
];

/// Result of one brewing-stand server tick.
struct BrewingStandTick {
    changed: bool,
    brewed: bool,
    dropped: SmallVec<ItemStack, INLINE_BREWING_REMAINDERS>,
    potion_bits: [bool; POTION_SLOTS.len()],
    potion_bits_changed: bool,
}

/// Independently lockable brewing-stand inventory and progress data.
pub struct BrewingStandContainer {
    items: [ItemStack; BREWING_STAND_SLOTS],
    brew_time: i32,
    total_brew_time: i32,
    fuel: i32,
    total_fuel: i32,
    speed_multiplier: f32,
    last_potion_count: Option<[bool; POTION_SLOTS.len()]>,
    ingredient: ItemRef,
    quick_check: CachedRecipeCheck<BrewingRecipe, BrewingInput>,
}

// SAFETY: This Steel-owned key uniquely identifies brewing-stand inventory/progress storage.
unsafe impl DowncastType for BrewingStandContainer {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:container/brewing_stand");
}

impl BrewingStandContainer {
    fn new() -> Self {
        Self {
            items: array::from_fn(|_| ItemStack::empty()),
            brew_time: 0,
            total_brew_time: 0,
            fuel: 0,
            total_fuel: 0,
            speed_multiplier: DEFAULT_SPEED_MULTIPLIER,
            last_potion_count: None,
            ingredient: &vanilla_items::AIR,
            quick_check: CachedRecipeCheck::new(&vanilla_recipe_types::BREWING),
        }
    }

    /// Writes brewing progress and fuel values to the menu's data slots.
    pub(crate) fn write_data(
        &self,
        behavior: &mut MenuBehavior,
        data: &[DataSlot; BREWING_DATA_SLOTS],
    ) {
        data[DATA_BREW_TIME].set(behavior, self.brew_time as i16);
        data[DATA_FUEL_USES].set(behavior, self.fuel as i16);
        data[DATA_TOTAL_BREW_TIME].set(behavior, self.total_brew_time as i16);
        data[DATA_TOTAL_FUEL_USES].set(behavior, self.total_fuel as i16);
    }

    fn is_brewable(&mut self) -> bool {
        let ingredient = self.items[SLOT_INGREDIENT].clone();
        if ingredient.is_empty()
            || !REGISTRY
                .recipe_property_sets
                .contains(RecipeProperty::BrewingReagent, ingredient.item())
        {
            return false;
        }

        for slot in POTION_SLOTS {
            let potion = self.items[slot].clone();
            if potion.is_empty() {
                continue;
            }
            let input = BrewingInput::new(potion, ingredient.clone());
            if self
                .quick_check
                .find_match(&REGISTRY.recipes, &input)
                .is_some()
            {
                return true;
            }
        }
        false
    }

    fn do_brew(&mut self, dropped: &mut SmallVec<ItemStack, INLINE_BREWING_REMAINDERS>) {
        let ingredient = self.items[SLOT_INGREDIENT].clone();

        for slot in POTION_SLOTS {
            let container = self.items[slot].clone();
            let input = BrewingInput::new(container.clone(), ingredient.clone());
            self.items[slot] = self
                .quick_check
                .find_match(&REGISTRY.recipes, &input)
                .map_or(container, |recipe| recipe.data().output.create());
        }

        let remainder = ingredient.item().get_crafting_remainder();
        self.items[SLOT_INGREDIENT].shrink(1);
        if !remainder.is_empty() {
            if self.items[SLOT_INGREDIENT].is_empty() {
                self.items[SLOT_INGREDIENT] = remainder;
            } else {
                dropped.push(remainder);
            }
        }
    }

    fn fuel_values(fuel: &BrewingFuel, context: &mut LootContext<'_>) -> (i32, f32) {
        (
            ContextNumberProvider::for_int(&fuel.uses, 0).evaluate(context),
            ContextNumberProvider::for_float(&fuel.speed_multiplier, DEFAULT_SPEED_MULTIPLIER)
                .evaluate(context),
        )
    }

    fn consume_fuel(
        &mut self,
        resolve_fuel: impl FnOnce(&BrewingFuel) -> (i32, f32),
        dropped: &mut SmallVec<ItemStack, INLINE_BREWING_REMAINDERS>,
    ) {
        let Some(brewing_fuel) = self.items[SLOT_FUEL].get(BREWING_FUEL) else {
            return;
        };
        let (uses, speed_multiplier) = resolve_fuel(brewing_fuel);
        self.fuel = uses;
        self.total_fuel = uses;
        self.speed_multiplier = speed_multiplier;

        let remainder = self.items[SLOT_FUEL].item().get_crafting_remainder();
        self.items[SLOT_FUEL].shrink(1);
        if !remainder.is_empty() {
            if self.items[SLOT_FUEL].is_empty() {
                self.items[SLOT_FUEL] = remainder;
            } else {
                dropped.push(remainder);
            }
        }
    }

    fn potion_bits(&self) -> [bool; POTION_SLOTS.len()] {
        array::from_fn(|slot| !self.items[slot].is_empty())
    }

    fn tick(&mut self, resolve_fuel: impl FnOnce(&BrewingFuel) -> (i32, f32)) -> BrewingStandTick {
        let mut changed = false;
        let mut brewed = false;
        let mut dropped = SmallVec::new();

        if self.fuel <= 0 && self.items[SLOT_FUEL].has(BREWING_FUEL) {
            self.consume_fuel(resolve_fuel, &mut dropped);
            changed = true;
        }

        let brewable = self.is_brewable();
        if self.brew_time > 0 {
            self.brew_time -= 1;
            if self.brew_time == 0 && brewable {
                self.do_brew(&mut dropped);
                brewed = true;
            } else if !brewable || !self.items[SLOT_INGREDIENT].is(self.ingredient) {
                self.brew_time = 0;
            }
            changed = true;
        } else if brewable && self.fuel > 0 {
            let speed_multiplier = if self.speed_multiplier > 0.0 {
                self.speed_multiplier
            } else {
                DEFAULT_SPEED_MULTIPLIER
            };
            self.fuel -= 1;
            self.brew_time = (BREW_TICKS as f32 / speed_multiplier).ceil() as i32;
            self.total_brew_time = self.brew_time;
            self.ingredient = self.items[SLOT_INGREDIENT].item();
            changed = true;
        }

        let potion_bits = self.potion_bits();
        let potion_bits_changed = self.last_potion_count != Some(potion_bits);
        if potion_bits_changed {
            self.last_potion_count = Some(potion_bits);
        }

        BrewingStandTick {
            changed,
            brewed,
            dropped,
            potion_bits,
            potion_bits_changed,
        }
    }
}

impl Container for BrewingStandContainer {
    fn items(&self) -> &[ItemStack] {
        &self.items
    }

    fn items_mut(&mut self) -> &mut [ItemStack] {
        &mut self.items
    }

    fn set_changed(&mut self) {}

    fn can_place_item(&self, slot: usize, stack: &ItemStack) -> bool {
        match slot {
            SLOT_FUEL => stack.has(BREWING_FUEL),
            SLOT_INGREDIENT => REGISTRY
                .recipe_property_sets
                .contains(RecipeProperty::BrewingReagent, stack.item()),
            SLOT_POTION_0 | SLOT_POTION_1 | SLOT_POTION_2 => {
                PotionIngredient::is_potion_input(stack) && self.items[slot].is_empty()
            }
            _ => false,
        }
    }

    fn slots_for_face(&self, direction: Direction) -> Option<&'static [usize]> {
        Some(match direction {
            Direction::Up => SLOTS_FOR_UP,
            Direction::Down => SLOTS_FOR_DOWN,
            _ => SLOTS_FOR_SIDES,
        })
    }

    fn can_take_item_through_face(
        &self,
        slot: usize,
        stack: &ItemStack,
        _direction: Direction,
    ) -> bool {
        slot != SLOT_INGREDIENT || stack.is(&vanilla_items::GLASS_BOTTLE)
    }
}

/// Brewing stand block entity.
pub struct BrewingStandBlockEntity {
    base: Arc<BlockEntityBase>,
    container: Arc<SyncMutex<BrewingStandContainer>>,
    container_ref: ContainerRef,
    properties: ContainerProperties,
}

// SAFETY: This Steel-owned key uniquely identifies the brewing-stand block entity.
unsafe impl DowncastType for BrewingStandBlockEntity {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:block_entity/brewing_stand");
}

impl BrewingStandBlockEntity {
    /// Creates a brewing-stand block entity at a live world position.
    #[must_use]
    pub fn new(level: Weak<World>, pos: BlockPos, state: BlockStateId) -> Self {
        let base = Arc::new(BlockEntityBase::new(
            &vanilla_block_entity_types::BREWING_STAND,
            level,
            pos,
            state,
        ));
        let container = BrewingStandContainer::new().into_shared();
        let shared: SharedContainer = Arc::<SyncMutex<BrewingStandContainer>>::clone(&container);
        Self {
            container_ref: ContainerRef::owned_by_block_entity(shared, Arc::clone(&base)),
            base,
            container,
            properties: ContainerProperties::default(),
        }
    }

    /// Checks the container lock before a player opens this brewing stand.
    pub(crate) fn can_open(&self, player: &Player) -> bool {
        self.properties.can_open(player)
    }

    fn server_tick(&self, world: &Arc<World>) {
        let pos = self.base.pos();
        let state = self.base.block_state();
        let tick = self.container.lock().tick(|fuel| {
            // A local legacy RNG keeps fuel rolls synchronous while loot jobs reserve the world stream.
            let mut random = LegacyRandom::from_seed(rand::random());
            let mut context = LootContext::new(&mut random)
                .with_world(world)
                .with_block_state(state)
                .with_block_entity(self)
                .with_origin(pos.get_center());
            BrewingStandContainer::fuel_values(fuel, &mut context)
        });

        for item in tick.dropped {
            world.drop_item_stack(pos, item);
        }
        if tick.brewed {
            world.level_event(SOUND_BREWING_STAND_BREW, pos, 0, None);
        }
        if tick.potion_bits_changed {
            let mut state = self.base.block_state();
            for (property, has_bottle) in HAS_BOTTLE.into_iter().zip(tick.potion_bits) {
                state = state.set_value(property, has_bottle);
            }
            world.set_block(pos, state, UpdateFlags::UPDATE_CLIENTS);
        }
        if tick.changed {
            self.base.set_changed();
        }
    }
}

impl BlockEntity for BrewingStandBlockEntity {
    fn base(&self) -> &BlockEntityBase {
        &self.base
    }

    fn pre_remove_side_effects(&self, pos: BlockPos, _state: BlockStateId) {
        let items = {
            let mut container = self.container.lock();
            mem::replace(&mut container.items, array::from_fn(|_| ItemStack::empty()))
        };
        if let Some(world) = self.get_level() {
            for item in items {
                world.drop_item_stack(pos, item);
            }
        }
    }

    fn load_additional(&self, nbt: &BorrowedNbtCompound<'_>) {
        self.properties.load(nbt);
        let nbt: NbtCompoundView<'_, '_> = nbt.into();
        let mut container = self.container.lock();
        container.items.fill(ItemStack::empty());
        load_all_items(nbt, &mut container.items);
        container.brew_time = nbt.int_value("BrewTime").unwrap_or(DEFAULT_BREW_TIME);
        container.total_brew_time = nbt
            .int_value("total_brew_time")
            .unwrap_or(DEFAULT_TOTAL_BREW_TIME);
        container.ingredient = if container.brew_time > 0 {
            container.items[SLOT_INGREDIENT].item()
        } else {
            &vanilla_items::AIR
        };
        container.fuel = nbt.int_value("Fuel").unwrap_or(DEFAULT_FUEL);
        container.total_fuel = nbt.int_value("total_fuel").unwrap_or(DEFAULT_FUEL_USES);
        container.speed_multiplier = nbt
            .float_value("speed_multiplier")
            .unwrap_or(DEFAULT_SPEED_MULTIPLIER);
        container.last_potion_count = None;
    }

    fn save_additional(&self, nbt: &mut NbtCompound) {
        self.properties.save(nbt);
        let (brew_time, total_brew_time, fuel, total_fuel, speed_multiplier, items) = {
            let container = self.container.lock();
            let mut items = Vec::new();
            for (slot, stack) in container.items.iter().enumerate() {
                if !stack.is_empty()
                    && let NbtTag::Compound(mut item) = stack.clone().to_nbt_tag()
                {
                    item.insert("Slot", slot as i8);
                    items.push(item);
                }
            }
            (
                container.brew_time,
                container.total_brew_time,
                container.fuel,
                container.total_fuel,
                container.speed_multiplier,
                NbtList::Compound(items),
            )
        };
        nbt.insert("BrewTime", brew_time);
        nbt.insert("total_brew_time", total_brew_time);
        nbt.insert("Items", items);
        nbt.insert("Fuel", fuel);
        nbt.insert("total_fuel", total_fuel);
        nbt.insert("speed_multiplier", speed_multiplier);
    }

    fn apply_implicit_components(&self, components: &mut ImplicitComponentGetter<'_>) {
        self.properties.apply_components(components);
        let contents = components.get_or_default(CONTAINER, ItemContainerContents::empty());
        let mut container = self.container.lock();
        container.items.fill(ItemStack::empty());
        for (slot, template) in contents
            .items()
            .iter()
            .take(BREWING_STAND_SLOTS)
            .enumerate()
        {
            if let Some(template) = template {
                container.items[slot] = template.create();
            }
        }
    }

    fn collect_implicit_components(&self, components: &mut DataComponentMap) {
        self.properties.collect_components(components);
        let contents = ItemContainerContents::from_items(&self.container.lock().items);
        match contents {
            Ok(contents) => components.set(CONTAINER, Some(contents)),
            Err(error) => log::error!(
                "Invalid brewing stand contents at {:?}: {error}",
                self.base.pos()
            ),
        }
    }

    fn tick(&self, world: &Arc<World>) {
        self.server_tick(world);
    }

    fn container_ref(&self) -> Option<ContainerRef> {
        Some(self.container_ref.clone())
    }

    fn as_nameable(&self) -> Option<&dyn Nameable> {
        Some(self)
    }
}

impl Nameable for BrewingStandBlockEntity {
    fn custom_name(&self) -> Option<TextComponent> {
        self.properties.custom_name()
    }

    fn name(&self) -> TextComponent {
        self.properties
            .custom_name()
            .unwrap_or_else(|| translations::CONTAINER_BREWING.msg().component())
    }
}

#[cfg(test)]
mod tests {
    use steel_registry::block_entity_type::BlockEntityTypeRef;
    use steel_registry::data_components::components::{BlockEntityData, CustomData};
    use steel_registry::data_components::vanilla_components::{
        BLOCK_ENTITY_DATA, MAX_STACK_SIZE, POTION_CONTENTS, PotionContents,
    };
    use steel_registry::potion::PotionRef;
    use steel_registry::{init_vanilla_registry, vanilla_blocks, vanilla_potions};
    use steel_utils::types::InteractionHand;
    use steel_utils::{ChunkPos, Downcast as _};

    use super::*;
    use crate::behavior::{
        BlockHitResult, BlockItem, BlockPlaceContext, InteractionResult, PlacementOrientation,
        PlacementSource,
    };
    use crate::bootstrap::init_globals;
    use crate::inventory::container::calculate_redstone_signal_from_containers;
    use crate::test_support::{TestPlayerBuilder, fresh_test_world, insert_ready_full_chunk};

    fn potion(item: ItemRef, potion: PotionRef) -> ItemStack {
        PotionContents::create_item_stack(item, potion)
    }

    fn tick_stand(container: &mut BrewingStandContainer) -> BrewingStandTick {
        container.tick(|fuel| {
            let mut random = LegacyRandom::from_seed(0);
            let mut context = LootContext::new(&mut random);
            BrewingStandContainer::fuel_values(fuel, &mut context)
        })
    }

    #[test]
    fn brewing_consumes_fuel_once_and_uses_the_fuel_speed() {
        init_vanilla_registry();
        let mut container = BrewingStandContainer::new();
        container.set_item(
            SLOT_POTION_0,
            potion(&vanilla_items::POTION, &vanilla_potions::AWKWARD),
        );
        container.set_item(
            SLOT_INGREDIENT,
            ItemStack::new(&vanilla_items::BLAZE_POWDER),
        );
        container.set_item(SLOT_FUEL, ItemStack::new(&vanilla_items::BLAZE_POWDER));

        let tick = tick_stand(&mut container);
        assert_eq!(container.fuel, 19);
        assert_eq!(container.total_fuel, 20);
        assert_eq!(container.brew_time, 400);
        assert!(tick.changed);
        assert!(!tick.brewed);

        for _ in 0..399 {
            tick_stand(&mut container);
        }
        assert_eq!(container.brew_time, 1);
        let tick = tick_stand(&mut container);
        assert!(tick.brewed);
        assert!(container.items[SLOT_POTION_0].is(&vanilla_items::POTION));
        assert!(
            container.items[SLOT_POTION_0]
                .get(POTION_CONTENTS)
                .is_some_and(|contents| contents.is(&vanilla_potions::STRENGTH))
        );
        assert!(container.items[SLOT_INGREDIENT].is_empty());
        assert!(container.items[SLOT_FUEL].is_empty());
    }

    #[test]
    fn changing_the_ingredient_cancels_an_active_brew() {
        init_vanilla_registry();
        let mut container = BrewingStandContainer::new();
        container.set_item(
            SLOT_POTION_0,
            potion(&vanilla_items::POTION, &vanilla_potions::AWKWARD),
        );
        container.set_item(
            SLOT_INGREDIENT,
            ItemStack::new(&vanilla_items::BLAZE_POWDER),
        );
        container.set_item(SLOT_FUEL, ItemStack::new(&vanilla_items::BLAZE_POWDER));

        assert!(tick_stand(&mut container).changed);
        assert!(container.brew_time > 0);

        container.set_item(SLOT_INGREDIENT, ItemStack::new(&vanilla_items::GHAST_TEAR));
        tick_stand(&mut container);

        assert_eq!(container.brew_time, 0);
        assert!(
            container.items[SLOT_POTION_0]
                .get(POTION_CONTENTS)
                .is_some_and(|contents| contents.is(&vanilla_potions::AWKWARD))
        );
    }

    #[test]
    fn potion_bits_follow_occupied_potion_slots() {
        init_vanilla_registry();
        let mut container = BrewingStandContainer::new();
        assert_eq!(
            tick_stand(&mut container).potion_bits,
            [false, false, false]
        );

        container.set_item(SLOT_POTION_1, ItemStack::new(&vanilla_items::GLASS_BOTTLE));
        let tick = tick_stand(&mut container);
        assert_eq!(tick.potion_bits, [false, true, false]);
        assert!(tick.potion_bits_changed);
    }

    #[test]
    fn comparator_respects_custom_item_stack_limits() {
        init_vanilla_registry();
        let mut container = BrewingStandContainer::new();
        let mut fuel = ItemStack::new(&vanilla_items::BLAZE_POWDER);
        fuel.set(MAX_STACK_SIZE, 99);
        fuel.set_count(64);
        container.set_item(SLOT_FUEL, fuel);
        assert_eq!(
            calculate_redstone_signal_from_containers([&container as &dyn Container]),
            2
        );
    }

    /// Places a brewing stand item carrying five blaze powder and 20 fuel in its data.
    fn place_stand_with_data(
        world: &Arc<World>,
        data_type: BlockEntityTypeRef,
        configure: impl FnOnce(&mut ItemStack),
    ) -> (i32, i32) {
        let support = BlockPos::new(8, 63, 8);
        let pos = support.above();
        insert_ready_full_chunk(world, ChunkPos::from_block_pos(pos));
        assert!(world.set_block(
            support,
            vanilla_blocks::STONE.default_state(),
            UpdateFlags::UPDATE_NONE,
        ));

        let NbtTag::Compound(mut fuel) =
            ItemStack::with_count(&vanilla_items::BLAZE_POWDER, 5).to_nbt_tag()
        else {
            panic!("item should encode as a compound");
        };
        fuel.insert("Slot", SLOT_FUEL as i8);
        let mut payload = NbtCompound::new();
        payload.insert("Items", NbtList::Compound(vec![fuel]));
        payload.insert("Fuel", 20_i32);
        let data = CustomData::try_from_compound(payload).expect("payload should be valid");
        let mut stack = ItemStack::new(&vanilla_items::BREWING_STAND);
        stack.set(BLOCK_ENTITY_DATA, BlockEntityData::new(data_type, data));
        configure(&mut stack);

        let context = BlockPlaceContext::new(
            world,
            PlacementSource::direct(
                None,
                InteractionHand::MainHand,
                &mut stack,
                PlacementOrientation::Directional {
                    direction: Direction::North,
                },
                false,
            ),
            &BlockHitResult {
                location: pos.get_center(),
                direction: Direction::Up,
                block_pos: support,
                miss: false,
                inside: false,
                world_border_hit: false,
            },
        );
        assert_eq!(
            BlockItem::new(&vanilla_blocks::BREWING_STAND).place(context),
            InteractionResult::Success
        );
        let entity = world.get_block_entity(pos).expect("placed brewing stand");
        let stand = entity
            .downcast_ref::<BrewingStandBlockEntity>()
            .expect("brewing stand entity");
        let container = stand.container.lock();
        (container.fuel, container.items[SLOT_FUEL].count())
    }

    #[test]
    fn placement_loads_item_data_before_components_replace_the_inventory() {
        init_globals();
        let fixture = fresh_test_world("brewing_stand_item_data");
        let placed = place_stand_with_data(
            &fixture.world,
            &vanilla_block_entity_types::BREWING_STAND,
            |_| {},
        );
        assert_eq!(placed, (20, 0));
    }

    #[test]
    fn placement_without_a_container_component_still_clears_the_inventory() {
        init_globals();
        let fixture = fresh_test_world("brewing_stand_item_data_no_container");
        let placed = place_stand_with_data(
            &fixture.world,
            &vanilla_block_entity_types::BREWING_STAND,
            |stack| {
                stack.remove(CONTAINER);
                assert!(!stack.has(CONTAINER));
            },
        );
        assert_eq!(placed, (20, 0));
    }

    #[test]
    fn placement_ignores_item_data_for_another_block_entity_type() {
        init_globals();
        let fixture = fresh_test_world("brewing_stand_item_data_mismatch");
        let placed =
            place_stand_with_data(&fixture.world, &vanilla_block_entity_types::BARREL, |_| {});
        assert_eq!(placed, (0, 0));
    }

    #[test]
    fn custom_name_and_lock_round_trip_through_nbt() {
        init_vanilla_registry();
        let fixture = fresh_test_world("brewing_stand_name_and_lock");
        let world = &fixture.world;
        let state = vanilla_blocks::BREWING_STAND.default_state();
        let stand =
            BrewingStandBlockEntity::new(Arc::downgrade(world), BlockPos::new(8, 64, 8), state);
        let name = TextComponent::plain("Brewery");
        let mut lock = NbtCompound::new();
        lock.insert("items", "minecraft:diamond");
        let mut nbt = NbtCompound::new();
        nbt.insert("CustomName", name.to_codec_nbt());
        nbt.insert("lock", lock);

        stand
            .load_with_owned_components(&nbt)
            .expect("load custom name and lock");

        assert_eq!(stand.custom_name(), Some(name.clone()));
        assert_eq!(stand.name(), name);

        let player = TestPlayerBuilder::new(Arc::clone(world), "LockedOut", 1).build();
        assert!(!stand.can_open(&player));
        player
            .inventory
            .lock()
            .set_selected_item(ItemStack::new(&vanilla_items::DIAMOND));
        assert!(stand.can_open(&player));

        let saved = stand.save_custom_only();
        let reloaded =
            BrewingStandBlockEntity::new(Arc::downgrade(world), BlockPos::new(8, 64, 8), state);
        reloaded
            .load_with_owned_components(&saved)
            .expect("reload custom name and lock");
        assert_eq!(reloaded.name(), name);
    }
}
