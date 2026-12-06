use std::sync::Arc;

use glam::DVec3;
use steel_registry::blocks::properties::BlockStateProperties;
use steel_registry::{
    init_vanilla_registry, item_stack::ItemStack, vanilla_blocks, vanilla_entities, vanilla_items,
};
use steel_utils::{ChunkPos, types::UpdateFlags};

use super::*;
use crate::behavior::init_behaviors;
use crate::block_entity::init_block_entities;
use crate::entity::SharedEntity;
use crate::test_support::{TestWorld, fresh_test_world, insert_ready_full_chunk};

const HOPPER_POS: BlockPos = BlockPos::new(1, 65, 1);

fn setup(name: &'static str) -> TestWorld {
    init_vanilla_registry();
    init_behaviors();
    init_block_entities();
    let fixture = fresh_test_world(name);
    insert_ready_full_chunk(&fixture.world, ChunkPos::from_block_pos(HOPPER_POS));
    fixture
}

fn place(world: &Arc<World>, pos: BlockPos, state: BlockStateId) -> SharedBlockEntity {
    assert!(world.set_block(pos, state, UpdateFlags::UPDATE_NONE));
    world.get_block_entity(pos).expect("block entity")
}

fn hopper_state(facing: Direction) -> BlockStateId {
    vanilla_blocks::HOPPER
        .default_state()
        .set_value(&BlockStateProperties::FACING_HOPPER, facing)
}

fn place_hopper(world: &Arc<World>, pos: BlockPos, facing: Direction) -> SharedBlockEntity {
    place(world, pos, hopper_state(facing))
}

fn set_slot(entity: &SharedBlockEntity, slot: usize, stack: ItemStack) {
    let container = entity.container_ref().expect("container");
    let mut guard = ContainerLockGuard::lock_all(&[&container]).expect("lock");
    guard
        .get_mut(container.container_id())
        .expect("locked")
        .set_item(slot, stack);
}

fn items(entity: &SharedBlockEntity) -> Vec<ItemStack> {
    let container = entity.container_ref().expect("container");
    let guard = ContainerLockGuard::lock_all(&[&container]).expect("lock");
    guard
        .get(container.container_id())
        .expect("locked")
        .items()
        .to_vec()
}

fn count(entity: &SharedBlockEntity) -> i32 {
    items(entity).iter().map(ItemStack::count).sum()
}

fn hopper(entity: &SharedBlockEntity) -> &HopperBlockEntity {
    entity.downcast_ref::<HopperBlockEntity>().expect("hopper")
}

#[test]
fn pushes_one_item_into_the_container_it_faces_then_waits() {
    let fixture = setup("hopper_push");
    let world = &fixture.world;
    let hopper_entity = place_hopper(world, HOPPER_POS, Direction::Down);
    let barrel = place(
        world,
        HOPPER_POS.below(),
        vanilla_blocks::BARREL.default_state(),
    );
    set_slot(
        &hopper_entity,
        0,
        ItemStack::with_count(&vanilla_items::STONE, 3),
    );

    hopper_entity.tick(world);
    assert_eq!(count(&barrel), 1);
    assert_eq!(count(&hopper_entity), 2);
    assert_eq!(hopper(&hopper_entity).cooldown(), MOVE_ITEM_SPEED);

    for _ in 0..7 {
        hopper_entity.tick(world);
    }
    assert_eq!(count(&barrel), 1, "still cooling down");
    hopper_entity.tick(world);
    assert_eq!(count(&barrel), 2);
}

#[test]
fn pulls_from_the_container_above() {
    let fixture = setup("hopper_pull");
    let world = &fixture.world;
    let hopper_entity = place_hopper(world, HOPPER_POS, Direction::Down);
    let barrel = place(
        world,
        HOPPER_POS.above(),
        vanilla_blocks::BARREL.default_state(),
    );
    set_slot(&barrel, 4, ItemStack::with_count(&vanilla_items::DIRT, 2));

    hopper_entity.tick(world);

    assert_eq!(count(&barrel), 1);
    let hopper_items = items(&hopper_entity);
    assert!(hopper_items[0].is(&vanilla_items::DIRT));
    assert_eq!(hopper_items[0].count(), 1);
}

#[test]
fn powered_hopper_is_disabled_and_does_not_move_items() {
    let fixture = setup("hopper_disabled");
    let world = &fixture.world;
    let hopper_entity = place_hopper(world, HOPPER_POS, Direction::Down);
    let barrel = place(
        world,
        HOPPER_POS.below(),
        vanilla_blocks::BARREL.default_state(),
    );
    set_slot(&hopper_entity, 0, ItemStack::new(&vanilla_items::STONE));

    assert!(world.set_block(
        HOPPER_POS.north(),
        vanilla_blocks::REDSTONE_BLOCK.default_state(),
        UpdateFlags::UPDATE_ALL,
    ));
    assert!(
        !world
            .get_block_state(HOPPER_POS)
            .get_value(&BlockStateProperties::ENABLED)
    );

    hopper_entity.tick(world);

    assert_eq!(count(&barrel), 0);
    assert_eq!(count(&hopper_entity), 1);
}

#[test]
fn does_not_push_into_a_full_container() {
    let fixture = setup("hopper_full_target");
    let world = &fixture.world;
    let source = place_hopper(world, HOPPER_POS, Direction::Down);
    let target = place_hopper(world, HOPPER_POS.below(), Direction::Down);
    for slot in 0..HOPPER_SLOTS {
        set_slot(
            &target,
            slot,
            ItemStack::with_count(&vanilla_items::DIRT, 64),
        );
    }
    set_slot(&source, 0, ItemStack::new(&vanilla_items::STONE));

    source.tick(world);

    assert_eq!(count(&source), 1);
}

#[test]
fn side_hopper_feeds_furnace_fuel_slot_only() {
    let fixture = setup("hopper_furnace_side");
    let world = &fixture.world;
    let hopper_entity = place_hopper(world, HOPPER_POS, Direction::East);
    let furnace = place(
        world,
        HOPPER_POS.east(),
        vanilla_blocks::FURNACE.default_state(),
    );
    set_slot(&hopper_entity, 0, ItemStack::new(&vanilla_items::IRON_ORE));
    set_slot(&hopper_entity, 1, ItemStack::new(&vanilla_items::COAL));

    hopper_entity.tick(world);

    let furnace_items = items(&furnace);
    assert!(
        furnace_items[0].is_empty(),
        "input slot is not reachable from the side"
    );
    assert!(furnace_items[1].is(&vanilla_items::COAL));
    assert!(items(&hopper_entity)[0].is(&vanilla_items::IRON_ORE));
}

#[test]
fn does_not_push_a_shulker_box_into_a_shulker_box() {
    let fixture = setup("hopper_shulker_nesting");
    let world = &fixture.world;
    let hopper_entity = place_hopper(world, HOPPER_POS, Direction::Down);
    let shulker_box = place(
        world,
        HOPPER_POS.below(),
        vanilla_blocks::SHULKER_BOX.default_state(),
    );
    set_slot(
        &hopper_entity,
        0,
        ItemStack::new(&vanilla_items::RED_SHULKER_BOX),
    );

    hopper_entity.tick(world);

    assert_eq!(count(&shulker_box), 0);
    assert_eq!(count(&hopper_entity), 1);
}

#[test]
fn receiving_hopper_cooldown_depends_on_whether_it_already_ticked() {
    let fixture = setup("hopper_chain");
    let world = &fixture.world;
    let upper = place_hopper(world, HOPPER_POS, Direction::Down);
    let lower = place_hopper(world, HOPPER_POS.below(), Direction::Down);
    let now = world.game_time();

    // The lower hopper already ticked this game tick: it waits one tick less.
    set_slot(&upper, 0, ItemStack::new(&vanilla_items::STONE));
    hopper(&lower)
        .ticked_game_time
        .store(now, Ordering::Relaxed);
    upper.tick(world);
    assert_eq!(count(&lower), 1);
    assert_eq!(hopper(&lower).cooldown(), MOVE_ITEM_SPEED - 1);

    // The lower hopper has not ticked yet this game tick: it waits the full time.
    set_slot(&lower, 0, ItemStack::empty());
    set_slot(&upper, 0, ItemStack::new(&vanilla_items::STONE));
    hopper(&upper).set_cooldown(0);
    hopper(&lower).set_cooldown(NO_COOLDOWN_TIME);
    hopper(&lower)
        .ticked_game_time
        .store(now - 1, Ordering::Relaxed);
    upper.tick(world);
    assert_eq!(count(&lower), 1);
    assert_eq!(hopper(&lower).cooldown(), MOVE_ITEM_SPEED);
}

#[test]
fn collects_item_entities_above() {
    let fixture = setup("hopper_item_entity");
    let world = &fixture.world;
    let hopper_entity = place_hopper(world, HOPPER_POS, Direction::Down);
    let item = Arc::new(ItemEntity::with_item(
        &vanilla_entities::ITEM,
        2,
        DVec3::new(1.5, 66.0, 1.5),
        ItemStack::with_count(&vanilla_items::STONE, 5),
        Arc::downgrade(world),
    ));
    world
        .try_add_entity(Arc::clone(&item) as SharedEntity)
        .expect("item entity attaches");

    hopper_entity.tick(world);

    assert!(item.is_removed());
    assert_eq!(count(&hopper_entity), 5);
}

#[test]
fn transfer_cooldown_round_trips_through_nbt() {
    let fixture = setup("hopper_nbt");
    let world = &fixture.world;
    let hopper_entity = place_hopper(world, HOPPER_POS, Direction::Down);
    hopper(&hopper_entity).set_cooldown(5);

    let saved = hopper_entity.save_custom_only();
    assert_eq!(saved.int("TransferCooldown"), Some(5));

    let restored = place_hopper(world, HOPPER_POS.north(), Direction::Down);
    restored
        .load_with_owned_components(&saved)
        .expect("reload hopper");
    assert_eq!(hopper(&restored).cooldown(), 5);
}
