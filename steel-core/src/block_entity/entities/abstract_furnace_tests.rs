use steel_registry::{
    ResolvableFloat, ResolvableInt, init_vanilla_registry, vanilla_blocks, vanilla_items,
};
use steel_utils::{ChunkPos, Downcast as _};

use super::*;
use crate::behavior::init_behaviors;
use crate::block_entity::init_block_entities;
use crate::inventory::slots::{FurnaceFuelSlot, Slot as _};
use crate::test_support::{fresh_test_world, insert_ready_full_chunk};

fn tick(furnace: &mut FurnaceContainer, state: BlockStateId) -> FurnaceTickResult {
    let mut random = LegacyRandom::from_seed(1);
    let mut context = LootContext::new(&mut random).with_block_state(state);
    furnace.tick(|fuel| FurnaceContainer::fuel_values(fuel, &mut context))
}

fn custom_fuel(burn_time: i32, speed_multiplier: f32) -> ItemStack {
    let mut stack = ItemStack::new(&vanilla_items::DIAMOND);
    stack.set(
        COOKING_FUEL,
        CookingFuel::new(
            ResolvableInt::constant(burn_time),
            ResolvableFloat::constant(speed_multiplier),
        ),
    );
    stack
}

fn cook_iron(
    kind: FurnaceKind,
    state: BlockStateId,
    expected_ticks: usize,
    expected_fuel_time: i32,
) {
    let mut furnace = FurnaceContainer::new(kind);
    furnace.set_item(SLOT_INPUT, ItemStack::new(&vanilla_items::IRON_ORE));
    furnace.set_item(SLOT_FUEL, ItemStack::new(&vanilla_items::COAL));

    for _ in 1..expected_ticks {
        tick(&mut furnace, state);
    }
    assert!(furnace.items[SLOT_RESULT].is_empty());
    tick(&mut furnace, state);

    assert!(furnace.items[SLOT_INPUT].is_empty());
    assert!(furnace.items[SLOT_FUEL].is_empty());
    assert!(furnace.items[SLOT_RESULT].is(&vanilla_items::IRON_INGOT));
    assert_eq!(furnace.items[SLOT_RESULT].count(), 1);
    assert_eq!(furnace.lit_total_time, expected_fuel_time);
    assert_eq!(furnace.recipes_used.values().sum::<i32>(), 1);
}

#[test]
fn furnace_consumes_one_fuel_and_finishes_at_recipe_cooking_time() {
    init_vanilla_registry();
    cook_iron(
        FurnaceKind::Furnace,
        vanilla_blocks::FURNACE.default_state(),
        200,
        1600,
    );
}

#[test]
fn blast_furnace_uses_blasting_time_and_half_fuel_duration() {
    init_vanilla_registry();
    cook_iron(
        FurnaceKind::BlastFurnace,
        vanilla_blocks::BLAST_FURNACE.default_state(),
        100,
        800,
    );
}

#[test]
fn furnace_rescales_progress_when_the_next_fuel_changes_speed() {
    init_vanilla_registry();
    let state = vanilla_blocks::FURNACE.default_state();
    let mut furnace = FurnaceContainer::new(FurnaceKind::Furnace);
    furnace.set_item(SLOT_INPUT, ItemStack::new(&vanilla_items::IRON_ORE));
    furnace.set_item(SLOT_FUEL, custom_fuel(5, 1.0));

    for _ in 0..5 {
        tick(&mut furnace, state);
    }
    assert_eq!(furnace.cooking_timer, 5);
    furnace.set_item(SLOT_FUEL, custom_fuel(300, 2.0));
    tick(&mut furnace, state);

    assert_eq!(furnace.cooking_total_time, 100);
    assert_eq!(furnace.cooking_timer, 4);
    assert_eq!(furnace.lit_time_remaining, 300);
}

#[test]
fn furnace_uses_stack_fuel_and_restores_its_speed_after_reload() {
    init_vanilla_registry();
    init_behaviors();
    init_block_entities();
    let fixture = fresh_test_world("furnace_cooking_fuel");
    let world = &fixture.world;
    let pos = BlockPos::new(1, 64, 1);
    insert_ready_full_chunk(world, ChunkPos::from_block_pos(pos));
    let state = vanilla_blocks::FURNACE.default_state();
    assert!(world.set_block(pos, state, UpdateFlags::UPDATE_NONE));
    let entity = world.get_block_entity(pos).expect("placed furnace");
    let furnace = entity
        .downcast_ref::<FurnaceBlockEntity>()
        .expect("furnace entity");
    let fuel = custom_fuel(400, 2.5);
    let slot = FurnaceFuelSlot::new(furnace.common.container_ref(), SLOT_FUEL);
    assert!(slot.may_place(&fuel));
    let mut coal = ItemStack::new(&vanilla_items::COAL);
    coal.remove(COOKING_FUEL);
    assert!(!slot.may_place(&coal));

    {
        let mut container = furnace.common.container.lock();
        assert!(container.can_place_item(SLOT_FUEL, &fuel));
        assert!(!container.can_place_item(SLOT_FUEL, &coal));
        container.set_item(SLOT_INPUT, ItemStack::new(&vanilla_items::IRON_ORE));
        container.set_item(SLOT_FUEL, fuel);
    }
    furnace.tick(world);
    assert_eq!(furnace.common.container.lock().data(), [400, 400, 1, 80]);

    let loaded = FurnaceBlockEntity::new(Arc::downgrade(world), pos, furnace.get_block_state());
    loaded
        .load_with_owned_components(&furnace.save_without_metadata())
        .expect("reload active furnace");
    let mut container = loaded.common.container.lock();
    container.set_item(SLOT_INPUT, ItemStack::new(&vanilla_items::GOLD_ORE));
    assert_eq!(container.data(), [400, 400, 0, 80]);
}

#[test]
fn furnace_sided_inventory_matches_vanilla_faces_and_bucket_rule() {
    init_vanilla_registry();
    let furnace = FurnaceContainer::new(FurnaceKind::Furnace);

    assert_eq!(
        furnace.slots_for_face(Direction::Up),
        Some(&[SLOT_INPUT][..])
    );
    assert_eq!(
        furnace.slots_for_face(Direction::Down),
        Some(&[SLOT_RESULT, SLOT_FUEL][..])
    );
    assert_eq!(
        furnace.slots_for_face(Direction::North),
        Some(&[SLOT_FUEL][..])
    );
    assert!(!furnace.can_take_item_through_face(
        SLOT_FUEL,
        &ItemStack::new(&vanilla_items::COAL),
        Direction::Down,
    ));
    assert!(furnace.can_take_item_through_face(
        SLOT_FUEL,
        &ItemStack::new(&vanilla_items::WATER_BUCKET),
        Direction::Down,
    ));
}
