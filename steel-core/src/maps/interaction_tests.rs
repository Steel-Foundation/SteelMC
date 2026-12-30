use std::{io::Cursor, sync::Arc};

use glam::DVec3;
use simdnbt::{borrow::read_compound, owned::NbtCompound};

use steel_registry::{
    data_components::vanilla_components::{MAP_DECORATIONS, MAP_ID},
    init_vanilla_registry,
    item_stack::ItemStack,
    vanilla_blocks, vanilla_damage_types,
    vanilla_dimension_types::THE_NETHER,
    vanilla_entities, vanilla_items, vanilla_map_decoration_types,
};
use steel_utils::{
    BlockPos, ChunkPos, Direction,
    types::{InteractionHand, UpdateFlags},
};

use super::{ExplorationSearch, MapItemSavedData, exploration::Exploration};
use crate::{
    behavior::{
        ITEM_BEHAVIORS, InteractionResult, InventoryTickContext, UseItemContext, init_behaviors,
        items::MapItem,
    },
    bootstrap::init_globals,
    chunk::{chunk_request::ChunkTicketKind, status::ChunkStatus},
    entity::{
        HangingEntity, ItemFrame, SharedEntity, damage::DamageSource, entities::ItemFrameEntity,
        prelude::*,
    },
    inventory::container::Container,
    player::Player,
    test_support::{
        TestPlayerBuilder, TestWorld, advance_test_game_time_to, fresh_test_world,
        fresh_test_world_with_dimension_type, insert_ready_full_chunk,
    },
};

const POS: BlockPos = BlockPos::new(8, 64, 8);

#[test]
fn framed_maps_consume_one_rotate_and_remove_the_shared_marker_on_damage_and_kill() {
    init_globals();
    let fixture = fresh_test_world("framed_maps");
    let world = &fixture.world;
    insert_ready_full_chunk(world, ChunkPos::from_block_pos(POS));
    assert!(world.set_block(
        POS.relative(Direction::West),
        vanilla_blocks::STONE.default_state(),
        UpdateFlags::UPDATE_NONE
    ));
    let frame = ItemFrameEntity::new_attached(
        &vanilla_entities::ITEM_FRAME,
        11,
        POS,
        Direction::East,
        Arc::downgrade(world),
    );
    assert!(frame.survives());
    let entity: SharedEntity = Arc::<ItemFrameEntity>::clone(&frame);
    world.try_add_entity(entity).expect("frame");
    let player = TestPlayerBuilder::new(Arc::clone(world), "MapFramer", 12).build();
    assert!(world.players.insert(Arc::clone(&player)));
    let mut stack = MapItem::create(world, 8, 8, 0, true, false);
    let id = *stack.get(MAP_ID).expect("map identity");
    stack.set_count(2);
    player
        .inventory
        .lock()
        .set_item_in_hand(InteractionHand::MainHand, stack);
    assert_eq!(
        frame.interact(&player, InteractionHand::MainHand, DVec3::ZERO),
        InteractionResult::Success
    );
    assert_eq!(
        player
            .inventory
            .lock()
            .get_item_in_hand(InteractionHand::MainHand)
            .count(),
        1
    );
    assert_eq!(frame.item().count(), 1);
    assert_ne!(frame.bounding_box(), frame.pop_box());
    MapItemSavedData::synchronize_frame(frame.as_ref());
    let data = world.get_map_data(id).expect("map");
    assert_eq!(data.lock().frames.len(), 1);
    assert_eq!(
        frame.interact(&player, InteractionHand::MainHand, DVec3::ZERO),
        InteractionResult::Success
    );
    assert_eq!(frame.analog_output(), 2);
    assert!(frame.hurt(
        world,
        &DamageSource::environment(&vanilla_damage_types::PLAYER_ATTACK),
        1.0
    ));
    assert!(!frame.is_removed());
    assert!(frame.item().is_empty());
    assert!(data.lock().frames.is_empty());
    let stack = player
        .inventory
        .lock()
        .get_item_in_hand(InteractionHand::MainHand)
        .clone();
    frame.set_item(stack);
    MapItemSavedData::synchronize_frame(frame.as_ref());
    assert_eq!(data.lock().frames.len(), 1);
    frame.kill(world);
    assert!(frame.is_removed());
    assert!(data.lock().frames.is_empty());
}

#[test]
fn nether_frame_marker_pauses_outside_entity_simulation_range() {
    const SYNC_INTERVAL_TICKS: u64 = 10;

    init_globals();
    let fixture = fresh_test_world_with_dimension_type("frame_sync", "the_nether", &THE_NETHER);
    let world = &fixture.world;
    let pos = ChunkPos::from_block_pos(POS);
    insert_ready_full_chunk(world, pos);
    let load_only = world
        .chunk_map
        .request_chunk(pos, ChunkStatus::Full, ChunkTicketKind::Map);
    let viewer = TestPlayerBuilder::new(Arc::clone(world), "MapViewer", 1).build();
    assert!(world.players.insert(Arc::clone(&viewer)));

    let frame = ItemFrameEntity::new_attached(
        &vanilla_entities::ITEM_FRAME,
        2,
        POS,
        Direction::East,
        Arc::downgrade(world),
    );
    let stack = MapItem::create(world, POS.x(), POS.z(), 0, true, false);
    let id = *stack.get(MAP_ID).expect("map ID");
    let data = world.get_map_data(id).expect("map");
    frame.set_item(stack);
    let frame: SharedEntity = frame;
    world
        .try_add_entity(Arc::clone(&frame))
        .expect("track frame");
    let rotation = || {
        data.lock()
            .decorations
            .first()
            .map(|(_, marker)| marker.rotation)
    };

    world.tick_game(1, false);
    assert!(load_only.ready_chunks().is_some());
    assert_eq!(
        rotation(),
        None,
        "a stationary load-only frame must skip sync"
    );

    let viewer_id = viewer.gameprofile.id();
    world.chunk_map.queue_test_player_ticket_add(pos, viewer_id);
    world.tick_game(2, false);
    let first_rotation = rotation().expect("the first eligible pass should synchronize the frame");

    world
        .chunk_map
        .queue_test_player_ticket_remove(pos, viewer_id);
    advance_test_game_time_to(world, SYNC_INTERVAL_TICKS as i64);
    for tick in 3..3 + SYNC_INTERVAL_TICKS {
        world.tick_game(tick, false);
    }
    assert!(load_only.ready_chunks().is_some());
    assert_eq!(rotation(), Some(first_rotation));

    world.chunk_map.queue_test_player_ticket_add(pos, viewer_id);
    let resumed_tick = 3 + SYNC_INTERVAL_TICKS;
    for tick in resumed_tick..resumed_tick + SYNC_INTERVAL_TICKS - 1 {
        world.tick_game(tick, false);
    }
    assert_eq!(rotation(), Some(first_rotation));
    world.tick_game(resumed_tick + SYNC_INTERVAL_TICKS - 1, false);
    assert_ne!(
        rotation().expect("the frame marker should still exist"),
        first_rotation
    );
}

#[test]
fn framed_map_sync_removes_each_viewers_marker_when_they_stop_carrying_it() {
    init_globals();
    let fixture = fresh_test_world("shared_frame_viewers");
    let world = &fixture.world;
    insert_ready_full_chunk(world, ChunkPos::from_block_pos(POS));
    let frame = ItemFrameEntity::new_attached(
        &vanilla_entities::ITEM_FRAME,
        21,
        POS,
        Direction::East,
        Arc::downgrade(world),
    );
    let stack = MapItem::create(world, POS.x(), POS.z(), 0, true, false);
    let id = *stack.get(MAP_ID).expect("map ID");
    let data = world.get_map_data(id).expect("map");
    frame.set_item(stack.copy_with_count(1));

    let keeper = TestPlayerBuilder::new(Arc::clone(world), "MapKeeper", 22).build();
    let viewer = TestPlayerBuilder::new(Arc::clone(world), "MapViewer", 23).build();
    for player in [&keeper, &viewer] {
        assert!(world.players.insert(Arc::clone(player)));
        player
            .inventory
            .lock()
            .set_item_in_hand(InteractionHand::MainHand, stack.copy_with_count(1));
        MapItemSavedData::tick_carried_by(&data, Arc::clone(player), &stack, None);
    }
    assert_eq!(data.lock().decorations.len(), 2);
    viewer
        .inventory
        .lock()
        .set_item_in_hand(InteractionHand::MainHand, ItemStack::empty());

    MapItemSavedData::synchronize_frame(frame.as_ref());

    let mut data = data.lock();
    assert_eq!(data.carried_by.len(), 2);
    assert_eq!(data.decorations.len(), 2);
    assert!(
        data.decorations
            .iter()
            .any(|(key, _)| key == keeper.gameprofile.name())
    );
    assert!(
        !data
            .decorations
            .iter()
            .any(|(key, _)| key == viewer.gameprofile.name())
    );
    assert_eq!(data.frames.len(), 1);
    for player in [&keeper, &viewer] {
        assert!(
            data.update_packet(id, player).is_none(),
            "frame sync should have sent the viewer's update"
        );
    }
}

#[test]
fn loading_frame_flags_preserves_fixed_invisible_and_drop_chance_and_removes_replaced_maps() {
    init_globals();
    let fixture = fresh_test_world("fixed_map_frame");
    let world = &fixture.world;
    insert_ready_full_chunk(world, ChunkPos::from_block_pos(POS));
    let frame = ItemFrameEntity::new_attached(
        &vanilla_entities::GLOW_ITEM_FRAME,
        21,
        POS,
        Direction::Up,
        Arc::downgrade(world),
    );
    let player = TestPlayerBuilder::new(Arc::clone(world), "FixedFrame", 22).build();
    assert!(world.players.insert(Arc::clone(&player)));
    let stack = MapItem::create(world, 8, 8, 0, true, false);
    let id = *stack.get(MAP_ID).expect("map ID");
    frame.set_item(stack);
    MapItemSavedData::synchronize_frame(frame.as_ref());
    let data = world.get_map_data(id).expect("map");
    assert_eq!(data.lock().frames.len(), 1);
    let mut nbt = NbtCompound::new();
    nbt.insert("Fixed", 1_i8);
    nbt.insert("Invisible", 1_i8);
    nbt.insert("ItemDropChance", 0.25_f32);
    let mut bytes = Vec::new();
    nbt.write(&mut bytes);
    let borrowed = read_compound(&mut Cursor::new(bytes.as_slice())).expect("frame NBT");
    frame.load_additional((&borrowed).into());
    assert!(data.lock().frames.is_empty());
    assert!(frame.survives());
    assert!(frame.is_invisible());
    assert_eq!(
        frame.interact(&player, InteractionHand::MainHand, DVec3::ZERO),
        InteractionResult::Pass
    );
    assert!(!frame.hurt(
        world,
        &DamageSource::environment(&vanilla_damage_types::PLAYER_ATTACK),
        1.0
    ));
    let before = frame.position();
    frame.push_impulse(DVec3::X);
    assert_eq!(frame.position(), before);
    assert!(!frame.is_removed());
    let mut saved = NbtCompound::new();
    frame.save_additional(&mut saved);
    assert_eq!(saved.byte("Fixed"), Some(1));
    assert_eq!(saved.byte("Invisible"), Some(1));
    assert_eq!(saved.float("ItemDropChance"), Some(0.25));
}

fn map_item_fixture(name: &'static str) -> (TestWorld, Arc<Player>) {
    init_vanilla_registry();
    init_behaviors();
    let fixture = fresh_test_world(name);
    let player = TestPlayerBuilder::new(Arc::clone(&fixture.world), "Cartographer", 1).build();
    (fixture, player)
}

#[test]
fn empty_maps_consume_one_and_replace_the_last_map_in_the_used_hand() {
    let (fixture, player) = map_item_fixture("empty_map_use");
    let world = &fixture.world;
    player.inventory.lock().set_item_in_hand(
        InteractionHand::OffHand,
        ItemStack::with_count(&vanilla_items::MAP, 2),
    );
    let mut context = UseItemContext::new(
        &player,
        InteractionHand::OffHand,
        world,
        Arc::clone(&player.inventory),
    );
    let behavior = ITEM_BEHAVIORS.get_behavior(&vanilla_items::MAP);
    assert_eq!(behavior.use_item(&mut context), InteractionResult::Success);
    let first = {
        let inventory = player.inventory.lock();
        assert_eq!(
            inventory.get_item_in_hand(InteractionHand::OffHand).count(),
            1
        );
        let stack = inventory.get_item(0);
        assert!(stack.is(&vanilla_items::FILLED_MAP));
        *stack.get(MAP_ID).expect("created map ID")
    };
    assert_eq!(behavior.use_item(&mut context), InteractionResult::Success);
    let second = {
        let inventory = player.inventory.lock();
        let stack = inventory.get_item_in_hand(InteractionHand::OffHand);
        assert!(stack.is(&vanilla_items::FILLED_MAP));
        *stack.get(MAP_ID).expect("replacement map ID")
    };
    assert_ne!(first, second);
    assert!(world.get_map_data(first).is_some());
    assert!(world.get_map_data(second).is_some());
}

#[test]
fn exploration_saved_data_keeps_the_original_item_type_and_count() {
    let (fixture, _) = map_item_fixture("exploration_map_item_type");
    let mut stack = ItemStack::with_count(&vanilla_items::DIAMOND, 3);
    MapItem::apply_new_saved_data(&fixture.world, &mut stack, 17, -25, 2, true, true);
    assert!(stack.is(&vanilla_items::DIAMOND));
    assert_eq!(stack.count(), 3);
    assert!(MapItem::get_saved_data(&fixture.world, &stack).is_some());
}

#[test]
fn carried_exploration_map_stays_blank_until_its_search_ends() {
    let (fixture, player) = map_item_fixture("exploration_map_carrying");
    let world = &fixture.world;
    assert!(world.players.insert(Arc::clone(&player)));
    let mut data = MapItemSavedData::create_fresh(8.0, 8.0, 0, true, true, world.key.clone());
    data.exploration = Some(Exploration::Searching(ExplorationSearch {
        destinations: Vec::new(),
        origin: POS,
        radius: 0,
        skip_known_structures: false,
        decoration: &vanilla_map_decoration_types::RED_X,
    }));
    let id = world.add_map_data(data);
    let data = world.get_map_data(id).expect("map data");
    let mut stack = ItemStack::new(&vanilla_items::BURIED_TREASURE_MAP);
    stack.set(MAP_ID, id);
    player
        .inventory
        .lock()
        .set_item_in_hand(InteractionHand::MainHand, stack);
    let carried = || {
        InventoryTickContext::tick_player_inventory(world, &player);
        let inventory = player.inventory.lock();
        let stack = inventory.get_item_in_hand(InteractionHand::MainHand);
        stack.copy_with_count(stack.count())
    };

    assert!(
        carried()
            .get(MAP_DECORATIONS)
            .is_none_or(|decorations| decorations.decorations().get("+").is_none())
    );
    assert!(data.lock().decorations.is_empty());

    data.lock().exploration = Some(Exploration::Found {
        target: POS,
        decoration: &vanilla_map_decoration_types::RED_X,
    });
    let decorations = carried();
    let decorations = decorations.get(MAP_DECORATIONS).expect("target marker");
    assert!(decorations.decorations().get("+").is_some());
    let markers = data
        .lock()
        .decorations
        .iter()
        .map(|(key, _)| key.clone())
        .collect::<Vec<_>>();
    assert_eq!(markers, [player.gameprofile.name(), "+"]);

    data.lock().exploration = Some(Exploration::NotFound);
    let fallback = carried();
    assert!(fallback.is(&vanilla_items::MAP));
    assert_eq!(fallback.count(), 1);
    assert!(!fallback.has(MAP_ID));
}

#[test]
fn open_menu_refreshes_completed_exploration_maps() {
    use std::slice;

    use smallvec::smallvec;

    use crate::{
        block_entity::entities::CHEST_SLOTS,
        inventory::{lock::ContainerLockGuard, menu::kinds::block_chest},
    };

    let (fixture, player) = map_item_fixture("exploration_map_chest_refresh");
    let world = &fixture.world;
    insert_ready_full_chunk(world, ChunkPos::from_block_pos(POS));
    assert!(world.set_block(
        POS,
        vanilla_blocks::CHEST.default_state(),
        UpdateFlags::UPDATE_NONE
    ));
    let chest_entity = world.get_block_entity(POS).expect("chest block entity");
    let chest_ref = chest_entity.container_ref().expect("chest container");

    let mut data = MapItemSavedData::create_fresh(8.0, 8.0, 1, true, true, world.key.clone());
    data.exploration = Some(Exploration::Searching(ExplorationSearch {
        destinations: Vec::new(),
        origin: POS,
        radius: 0,
        skip_known_structures: false,
        decoration: &vanilla_map_decoration_types::RED_X,
    }));
    let id = world.add_map_data(data);
    let data = world.get_map_data(id).expect("map data");
    let mut stack = ItemStack::new(&vanilla_items::BURIED_TREASURE_MAP);
    stack.set(MAP_ID, id);
    let chest_slot = |slot| {
        let guard = ContainerLockGuard::lock_all(slice::from_ref(&chest_ref)).expect("chest lock");
        guard
            .get(chest_ref.container_id())
            .expect("chest")
            .get_item(slot)
            .clone()
    };
    {
        let mut guard =
            ContainerLockGuard::lock_all(slice::from_ref(&chest_ref)).expect("chest lock");
        guard
            .get_mut(chest_ref.container_id())
            .expect("chest")
            .set_item(0, stack.clone());
    }

    let mut menu = block_chest(
        Arc::clone(&player.inventory),
        1,
        smallvec![Arc::clone(&chest_entity)],
        smallvec![chest_ref.clone()],
        CHEST_SLOTS,
    );
    *menu.behavior_mut().carried_mut() = stack;

    // While searching, both the chest slot and cursor item stay unchanged.
    menu.on_open(&player);
    menu.on_tick(&player);
    let item = chest_slot(0);
    assert!(item.is(&vanilla_items::BURIED_TREASURE_MAP));
    assert!(
        item.get(MAP_DECORATIONS)
            .is_none_or(|decorations| decorations.decorations().is_empty())
    );

    // Completing the search updates both the open chest slot and the cursor item on tick.
    data.lock().exploration = Some(Exploration::Found {
        target: POS,
        decoration: &vanilla_map_decoration_types::RED_X,
    });
    menu.on_tick(&player);
    assert!(
        chest_slot(0)
            .get(MAP_DECORATIONS)
            .is_some_and(|decorations| decorations.decorations().contains_key("+"))
    );
    assert!(
        menu.behavior()
            .carried()
            .get(MAP_DECORATIONS)
            .is_some_and(|decorations| decorations.decorations().contains_key("+"))
    );

    // NotFound turns the chest slot and cursor stack into empty maps on menu open/tick.
    data.lock().exploration = Some(Exploration::NotFound);
    menu.on_open(&player);
    let slot = chest_slot(0);
    assert!(slot.is(&vanilla_items::MAP));
    assert!(!slot.has(MAP_ID));
    assert!(menu.behavior().carried().is(&vanilla_items::MAP));
    assert!(!menu.behavior().carried().has(MAP_ID));
}

#[test]
fn completed_search_refreshes_its_origin_chest() {
    use std::{slice, sync::Weak};

    use crate::{inventory::lock::ContainerLockGuard, server::jobs::ServerJobQueue};

    let (fixture, _) = map_item_fixture("exploration_map_origin_refresh");
    let world = &fixture.world;
    insert_ready_full_chunk(world, ChunkPos::from_block_pos(POS));
    assert!(world.set_block(
        POS,
        vanilla_blocks::CHEST.default_state(),
        UpdateFlags::UPDATE_NONE
    ));
    let chest_entity = world.get_block_entity(POS).expect("chest block entity");
    let chest_ref = chest_entity.container_ref().expect("chest container");
    let jobs = Arc::new(ServerJobQueue::new());
    *world.maps.read().jobs.write() = Arc::downgrade(&jobs);

    let mut data = MapItemSavedData::create_fresh(8.0, 8.0, 1, true, true, world.key.clone());
    data.exploration = Some(Exploration::Searching(ExplorationSearch {
        destinations: Vec::new(),
        origin: POS,
        radius: 0,
        skip_known_structures: false,
        decoration: &vanilla_map_decoration_types::RED_X,
    }));
    let id = world.add_map_data(data);
    let data = world.get_map_data(id).expect("origin map data");
    let mut stack = ItemStack::new(&vanilla_items::BURIED_TREASURE_MAP);
    stack.set(MAP_ID, id);
    {
        let mut guard =
            ContainerLockGuard::lock_all(slice::from_ref(&chest_ref)).expect("chest lock");
        guard
            .get_mut(chest_ref.container_id())
            .expect("chest")
            .set_item(0, stack);
    }

    MapItemSavedData::resume_exploration(&data, world);
    jobs.tick(Weak::new(), 0, false);
    assert!(jobs.is_empty());
    let guard = ContainerLockGuard::lock_all(slice::from_ref(&chest_ref)).expect("chest lock");
    let item = guard
        .get(chest_ref.container_id())
        .expect("chest")
        .get_item(0);
    assert!(item.is(&vanilla_items::MAP));
    assert!(!item.has(MAP_ID));
}

#[test]
fn framed_exploration_map_becomes_an_empty_map_without_unpowering_comparators() {
    use steel_registry::blocks::{
        block_state_ext::BlockStateExt, properties::BlockStateProperties,
    };

    use crate::test_support::tick_test_world;

    let (fixture, _) = map_item_fixture("framed_not_found_comparator");
    let world = &fixture.world;
    insert_ready_full_chunk(world, ChunkPos::from_block_pos(POS));

    let support_pos = POS.relative(Direction::West);
    let comparator_pos = support_pos.relative(Direction::West);
    assert!(world.set_block(
        support_pos,
        vanilla_blocks::STONE.default_state(),
        UpdateFlags::UPDATE_NONE
    ));
    assert!(world.set_block(
        comparator_pos.below(),
        vanilla_blocks::STONE.default_state(),
        UpdateFlags::UPDATE_NONE
    ));
    let comparator_state = vanilla_blocks::COMPARATOR
        .default_state()
        .set_value(&BlockStateProperties::HORIZONTAL_FACING, Direction::East);
    assert!(world.set_block(comparator_pos, comparator_state, UpdateFlags::UPDATE_NONE));

    let frame = ItemFrameEntity::new_attached(
        &vanilla_entities::ITEM_FRAME,
        31,
        POS,
        Direction::East,
        Arc::downgrade(world),
    );
    world
        .try_add_entity(Arc::<ItemFrameEntity>::clone(&frame))
        .expect("frame");

    let mut data = MapItemSavedData::create_fresh(8.0, 8.0, 1, true, true, world.key.clone());
    data.exploration = Some(Exploration::Found {
        target: POS,
        decoration: &vanilla_map_decoration_types::RED_X,
    });
    let id = world.add_map_data(data);
    let data = world.get_map_data(id).expect("map data");
    let mut stack = ItemStack::new(&vanilla_items::BURIED_TREASURE_MAP);
    stack.set(MAP_ID, id);
    frame.set_item(stack);

    for tick in 1..=4 {
        tick_test_world(world, tick, true);
    }
    assert!(
        world
            .get_block_state(comparator_pos)
            .get_value(&BlockStateProperties::POWERED)
    );

    // Decoration-only updates keep the frame occupied without scheduling a comparator update.
    MapItemSavedData::synchronize_frame(frame.as_ref());
    assert!(
        frame
            .item()
            .get(MAP_DECORATIONS)
            .is_some_and(|decorations| decorations.decorations().contains_key("+"))
    );
    assert!(!world.has_scheduled_block_tick(comparator_pos, &vanilla_blocks::COMPARATOR));

    // Replacing the framed map with an empty map on NotFound shrinks the hit box
    // while keeping the frame occupied and the comparator powered.
    assert_ne!(frame.bounding_box(), frame.pop_box());
    data.lock().exploration = Some(Exploration::NotFound);
    MapItemSavedData::synchronize_frame(frame.as_ref());
    assert!(frame.item().is(&vanilla_items::MAP));
    assert!(!frame.item().has(MAP_ID));
    assert_eq!(frame.bounding_box(), frame.pop_box());
    assert_eq!(frame.analog_output(), 1);
    assert!(!world.has_scheduled_block_tick(comparator_pos, &vanilla_blocks::COMPARATOR));

    for tick in 5..=8 {
        tick_test_world(world, tick, true);
    }
    assert!(
        world
            .get_block_state(comparator_pos)
            .get_value(&BlockStateProperties::POWERED)
    );
}
