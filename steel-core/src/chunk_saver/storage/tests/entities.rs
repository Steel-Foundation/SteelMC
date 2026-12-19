use std::slice;

use steel_registry::RegistryEntry as _;
use steel_registry::data_components::vanilla_components::{CUSTOM_NAME, MAP_ID, REPAIR_COST};
use steel_registry::item_stack::ItemStack;
use steel_registry::vanilla_items;
use steel_registry::vanilla_mob_effects;
use steel_utils::{Direction, WorldAabb, types::InteractionHand};

use super::*;
use crate::behavior::{
    BlockHitResult, ITEM_BEHAVIORS, InteractionResult, UseOnContext, items::MapItem,
};
use crate::entity::ActiveMobEffect;
use crate::entity::ItemFrame;
use crate::entity::Living;
use crate::entity::entities::{EndCrystalEntity, PigEntity};
use crate::entity::next_entity_id;
use crate::entity::prelude::*;
use crate::entity::{ENTITY_LOAD_MAX_HORIZONTAL_POSITION, ENTITY_LOAD_MAX_VERTICAL_POSITION};
use crate::test_support::{TestEntity, TestPlayerBuilder};

fn test_persistent_chicken(pos: DVec3) -> PersistentEntity {
    PersistentEntity {
        entity_type: vanilla_entities::CHICKEN.key.clone(),
        uuid: [9; 16],
        pos: [pos.x, pos.y, pos.z],
        motion: [0.0, 0.0, 0.0],
        rotation: [0.0, 0.0],
        fall_distance: 0.0,
        remaining_fire_ticks: 0,
        ticks_frozen: 0,
        is_in_powder_snow: false,
        was_in_powder_snow: false,
        has_visual_fire: false,
        on_ground: false,
        no_gravity: false,
        invulnerable: false,
        air_supply: DEFAULT_MAX_AIR_SUPPLY,
        portal_cooldown: 0,
        custom_name_nbt: Vec::new(),
        custom_name_visible: false,
        silent: false,
        glowing: false,
        tags: Vec::new(),
        custom_data_nbt: Vec::new(),
        nbt_data: Vec::new(),
        passengers: Vec::new(),
    }
}

#[test]
fn persistent_entity_load_clamps_position_like_vanilla() {
    init_globals();

    let persistent =
        test_persistent_chicken(DVec3::new(100_000_000.0, -100_000_000.0, -100_000_000.0));
    let Some(entity) =
        ChunkStorage::persistent_to_entity_at_level(&persistent, ChunkPos::new(0, 0), &Weak::new())
    else {
        panic!("entity should load with clamped position");
    };

    assert_eq!(
        entity.position(),
        DVec3::new(
            ENTITY_LOAD_MAX_HORIZONTAL_POSITION,
            -ENTITY_LOAD_MAX_VERTICAL_POSITION,
            -ENTITY_LOAD_MAX_HORIZONTAL_POSITION,
        )
    );
    assert_eq!(entity.base().old_position(), entity.position());
    assert_eq!(entity.base().old_rotation(), entity.rotation());
}

#[test]
fn persistent_entity_load_rejects_non_finite_rotation_like_vanilla() {
    init_globals();

    let mut persistent = test_persistent_chicken(DVec3::new(1.0, 2.0, 3.0));
    persistent.rotation = [f32::NAN, 0.0];

    assert!(
            ChunkStorage::persistent_to_entity_at_level(
                &persistent,
                ChunkPos::new(0, 0),
                &Weak::new(),
            )
            .is_none()
        );
}

#[test]
fn block_entity_stored_components_survive_chunk_save_load() {
    init_globals();

    let pos = ChunkPos::new(0, 0);
    let block_pos = BlockPos::new(3, 4, 5);
    let chunk = Chunk::new(single_empty_section(), pos, 0, 16, Weak::new());
    let state = vanilla_blocks::ENCHANTING_TABLE.default_state();
    chunk.set_block_state_for_generation(
        ChunkStatus::Features,
        block_pos,
        state,
        UpdateFlags::UPDATE_NONE,
    );
    let entity = BLOCK_ENTITIES.create_or_unimplemented(
        &vanilla_block_entity_types::ENCHANTING_TABLE,
        Weak::new(),
        block_pos,
        state,
    );
    let name = TextComponent::from("Arcane Desk".to_owned());
    let mut item = ItemStack::new(&vanilla_items::ENCHANTING_TABLE);
    item.set(CUSTOM_NAME, name.clone());
    item.set(REPAIR_COST, 3);
    entity.apply_components_from_item_stack(&item);
    assert!(chunk.set_block_entity(entity));

    let prepared = ChunkStorage::prepare_chunk_save(&chunk, ChunkStatus::Features, &[], false)
        .expect("dirty chunk should prepare for saving");
    let saved = read_borrowed_compound(&mut Cursor::new(
        &prepared.persistent.block_entities[0].nbt_data,
    ))
    .expect("saved block entity should contain valid NBT");
    let saved = simdnbt::borrow::NbtCompound::from(&saved);
    assert_eq!(
        saved
            .compound("components")
            .and_then(|data| data.int("minecraft:repair_cost")),
        Some(3)
    );

    let loaded = ChunkStorage::persistent_to_chunk(
        &prepared.persistent,
        pos,
        ChunkStatus::Features,
        0,
        16,
        Weak::new(),
    );
    let loaded_entity = loaded
        .chunk
        .get_block_entity(block_pos)
        .expect("enchanting table should survive chunk load");
    let components = loaded_entity.collect_components();
    assert_eq!(components.get(CUSTOM_NAME), Some(name));
    assert_eq!(components.get(REPAIR_COST), Some(3));
    let full = loaded_entity.save_with_full_metadata();
    assert_eq!(
        full.compound("components")
            .and_then(|data| data.int("minecraft:repair_cost")),
        Some(3)
    );
}

#[test]
fn owned_block_entity_load_preserves_stored_components() {
    init_globals();
    assert!(
        !BLOCK_ENTITIES.has_factory(&vanilla_block_entity_types::LECTERN),
        "the lectern now has a block entity; pick another unimplemented type for this test"
    );

    for (entity_type, state) in [
        (
            &vanilla_block_entity_types::ENCHANTING_TABLE,
            vanilla_blocks::ENCHANTING_TABLE.default_state(),
        ),
        (
            &vanilla_block_entity_types::LECTERN,
            vanilla_blocks::LECTERN.default_state(),
        ),
    ] {
        let mut components = NbtCompound::new();
        components.insert("minecraft:repair_cost", 3_i32);
        let mut nbt = NbtCompound::new();
        nbt.insert("components", components);
        nbt.insert("marker", 7_i32);
        let entity = BLOCK_ENTITIES.create_and_load_owned_or_unimplemented(
            entity_type,
            Weak::new(),
            BlockPos::new(3, 4, 5),
            state,
            nbt,
        );
        assert_eq!(entity.collect_components().get(REPAIR_COST), Some(3));

        let mut item = ItemStack::new(REGISTRY.items.by_block(state.get_block()));
        item.set(REPAIR_COST, 5);
        entity.apply_components_from_item_stack(&item);
        let saved = entity.save_without_metadata();
        assert_eq!(
            saved
                .compound("components")
                .and_then(|data| data.int("minecraft:repair_cost")),
            Some(5)
        );
        assert_eq!(
            saved
                .keys()
                .filter(|key| key.to_str() == "components")
                .count(),
            1
        );
        if !BLOCK_ENTITIES.has_factory(entity_type) {
            assert_eq!(saved.int("marker"), Some(7));
        }
    }
}

#[test]
fn proto_block_entities_roundtrip_and_promote_to_full_chunk() {
    init_globals();

    let pos = ChunkPos::new(0, 0);
    let block_pos = BlockPos::new(3, 4, 5);
    let proto = Chunk::new(single_empty_section(), pos, 0, 16, Weak::new());
    let barrel = REGISTRY
        .blocks
        .get_default_state_id(&vanilla_blocks::BARREL);
    proto.set_block_state_for_generation(
        ChunkStatus::Features,
        block_pos,
        barrel,
        UpdateFlags::UPDATE_NONE,
    );
    proto.set_pending_block_entity(block_pos);

    assert!(proto.get_block_entity(block_pos).is_none());
    assert_eq!(proto.pending_block_entity_positions(), [block_pos]);

    let chunk = proto;
    let Some(prepared) =
        ChunkStorage::prepare_chunk_save(&chunk, ChunkStatus::Features, &[], false)
    else {
        panic!("dirty proto chunk should prepare for saving");
    };
    assert_eq!(prepared.persistent.block_entities.len(), 1);
    assert!(prepared.persistent.block_entities[0].entity_type.is_none());

    let loaded = ChunkStorage::persistent_to_chunk(
        &prepared.persistent,
        pos,
        ChunkStatus::Features,
        0,
        16,
        Weak::new(),
    );
    let loaded_proto = loaded.chunk;
    assert!(loaded_proto.get_block_entity(block_pos).is_none());
    assert_eq!(loaded_proto.pending_block_entity_positions(), [block_pos]);

    let full_ref = loaded_proto.promote_to_full().chunk;
    assert!(full_ref.get_block_entities().is_empty());
    assert_eq!(full_ref.pending_block_entity_positions(), [block_pos]);

    let Some(full_save) =
        ChunkStorage::prepare_chunk_save(&loaded_proto, ChunkStatus::Full, &[], true)
    else {
        panic!("forced full-chunk save should retain the pending marker");
    };
    assert_eq!(full_save.persistent.block_entities.len(), 1);
    assert!(full_save.persistent.block_entities[0].entity_type.is_none());
    let loaded = ChunkStorage::persistent_to_chunk(
        &full_save.persistent,
        pos,
        ChunkStatus::Full,
        0,
        16,
        Weak::new(),
    );
    let loaded_full = loaded.chunk;
    let loaded_full = FullChunkRef::from_full_context(&loaded_full);
    assert!(loaded_full.get_block_entities().is_empty());
    assert_eq!(loaded_full.pending_block_entity_positions(), [block_pos]);
    assert!(loaded_full.get_block_entity(block_pos).is_some());
    assert_eq!(loaded_full.pending_block_entity_positions().len(), 0);
}

#[test]
fn persistent_block_entity_with_invalid_live_state_is_rejected_before_construction() {
    init_globals();
    let persistent = PersistentBlockEntity {
        x: 1,
        y: 2,
        z: 3,
        entity_type: Some(vanilla_block_entity_types::BARREL.key.clone()),
        nbt_data: Vec::new(),
    };

    assert!(
        ChunkStorage::persistent_to_block_entity_at(
            &persistent,
            BlockPos::new(1, 2, 3),
            Weak::new(),
            vanilla_blocks::STONE.default_state(),
        )
        .is_none()
    );
}

#[test]
fn persistent_block_entity_with_malformed_nbt_is_dropped() {
    init_globals();
    let persistent = PersistentBlockEntity {
        x: 1,
        y: 2,
        z: 3,
        entity_type: Some(vanilla_block_entity_types::BARREL.key.clone()),
        nbt_data: vec![0xff],
    };

    assert!(
        ChunkStorage::persistent_to_block_entity_at(
            &persistent,
            BlockPos::new(1, 2, 3),
            Weak::new(),
            vanilla_blocks::BARREL.default_state(),
        )
        .is_none()
    );
}

#[test]
fn unsupported_persistent_entity_is_dropped_after_load_and_resave() {
    init_globals();

    let pos = ChunkPos::new(0, 0);
    let proto = Chunk::new(single_empty_section(), pos, 0, 16, Weak::new());
    let Some(mut prepared) =
        ChunkStorage::prepare_chunk_save(&proto, ChunkStatus::Features, &[], true)
    else {
        panic!("forced proto chunk save should prepare");
    };
    let mut unsupported = test_persistent_chicken(DVec3::new(5.5, 6.0, 7.5));
    unsupported.entity_type = vanilla_entities::VILLAGER.key.clone();
    prepared.persistent.entities.push(unsupported);

    let loaded = ChunkStorage::persistent_to_chunk(
        &prepared.persistent,
        pos,
        ChunkStatus::Features,
        0,
        16,
        Weak::new(),
    );
    assert!(loaded.pending_entities.is_empty());
    assert!(loaded.chunk.get_entities().is_empty());

    let Some(resaved) =
        ChunkStorage::prepare_chunk_save(&loaded.chunk, ChunkStatus::Features, &[], true)
    else {
        panic!("forced loaded chunk save should prepare");
    };
    assert!(resaved.persistent.entities.is_empty());
}

#[test]
fn unimplemented_block_entities_preserve_nbt_through_proto_save_load() {
    init_globals();
    assert!(
        !BLOCK_ENTITIES.has_factory(&vanilla_block_entity_types::DISPENSER),
        "this test requires a block entity type without a registered factory"
    );

    let pos = ChunkPos::new(0, 0);
    let block_pos = BlockPos::new(4, 4, 6);
    let proto = Chunk::new(single_empty_section(), pos, 0, 16, Weak::new());
    let dispenser = vanilla_blocks::DISPENSER.default_state();
    proto.set_block_state_for_generation(
        ChunkStatus::Features,
        block_pos,
        dispenser,
        UpdateFlags::UPDATE_NONE,
    );

    let mut nbt = NbtCompound::new();
    nbt.insert("LootTable", "minecraft:chests/simple_dungeon");
    nbt.insert("LootTableSeed", 42_i64);
    let mut components = NbtCompound::new();
    components.insert("minecraft:repair_cost", 3_i32);
    nbt.insert("components", components);
    let entity = BLOCK_ENTITIES.create_and_load_owned_or_unimplemented(
        &vanilla_block_entity_types::DISPENSER,
        proto.level_weak(),
        block_pos,
        dispenser,
        nbt,
    );
    assert!(proto.set_block_entity(entity));

    let chunk = proto;
    let Some(prepared) =
        ChunkStorage::prepare_chunk_save(&chunk, ChunkStatus::Features, &[], false)
    else {
        panic!("dirty proto chunk should prepare for saving");
    };
    assert_eq!(prepared.persistent.block_entities.len(), 1);

    let loaded = ChunkStorage::persistent_to_chunk(
        &prepared.persistent,
        pos,
        ChunkStatus::Features,
        0,
        16,
        Weak::new(),
    );
    let loaded_proto = loaded.chunk;
    let Some(loaded_entity) = loaded_proto.get_block_entity(block_pos) else {
        panic!("unimplemented block entity should survive chunk load");
    };

    let mut saved = NbtCompound::new();
    assert_eq!(
        loaded_entity.get_type().id(),
        vanilla_block_entity_types::DISPENSER.id()
    );
    loaded_entity.save_additional(&mut saved);

    assert_eq!(
        saved.string("LootTable").map(ToString::to_string),
        Some("minecraft:chests/simple_dungeon".to_owned())
    );
    assert_eq!(saved.long("LootTableSeed"), Some(42));
    assert_eq!(loaded_entity.collect_components().get(REPAIR_COST), Some(3));
}

#[test]
fn proto_entities_roundtrip_and_promote_to_full_chunk() {
    init_globals();

    let pos = ChunkPos::new(0, 0);
    let entity_pos = DVec3::new(5.5, 6.0, 7.5);
    let proto = Chunk::new(single_empty_section(), pos, 0, 16, Weak::new());
    let crystal = EndCrystalEntity::new(
        &vanilla_entities::END_CRYSTAL,
        next_entity_id(),
        entity_pos,
        Weak::new(),
    );
    crystal.set_beam_target(Some(BlockPos::new(0, 64, 0)));
    crystal.set_invulnerable(true);
    crystal.set_fall_distance(3.75);
    crystal.set_no_gravity(true);
    crystal.set_air_supply(120);
    crystal.set_portal_cooldown(9);
    crystal.set_custom_name(Some(TextComponent::plain("End Test")));
    crystal.set_custom_name_visible(true);
    crystal.set_silent(true);
    crystal.set_glowing_tag(true);
    assert!(crystal.add_tag("steel:test".to_owned()));
    let mut custom_data = NbtCompound::new();
    custom_data.insert("marker", "roundtrip");
    crystal.set_custom_data(custom_data);
    proto.add_entity(crystal);

    let chunk = proto;
    let Some(prepared) =
        ChunkStorage::prepare_chunk_save(&chunk, ChunkStatus::Features, &[], false)
    else {
        panic!("dirty proto chunk should prepare for saving");
    };
    assert_eq!(prepared.persistent.entities.len(), 1);
    assert!((prepared.persistent.entities[0].fall_distance - 3.75).abs() <= f64::EPSILON);
    assert!(prepared.persistent.entities[0].no_gravity);
    assert!(prepared.persistent.entities[0].invulnerable);
    assert_eq!(prepared.persistent.entities[0].air_supply, 120);
    assert_eq!(prepared.persistent.entities[0].portal_cooldown, 9);
    assert!(prepared.persistent.entities[0].custom_name_visible);
    assert!(prepared.persistent.entities[0].silent);
    assert!(prepared.persistent.entities[0].glowing);
    assert_eq!(
        prepared.persistent.entities[0].tags,
        vec!["steel:test".to_owned()]
    );
    assert_ne!(prepared.persistent.entities[0].custom_name_nbt.len(), 0);
    assert_ne!(prepared.persistent.entities[0].custom_data_nbt.len(), 0);
    let custom_name_nbt = read_borrowed_compound(&mut Cursor::new(
        &prepared.persistent.entities[0].custom_name_nbt,
    ))
    .expect("saved custom name should be valid NBT");
    let custom_name_nbt = simdnbt::borrow::NbtCompound::from(&custom_name_nbt);
    assert_eq!(
        custom_name_nbt
            .string("CustomName")
            .map(|value| value.to_str().into_owned()),
        Some("End Test".to_owned())
    );

    let loaded = ChunkStorage::persistent_to_chunk(
        &prepared.persistent,
        pos,
        ChunkStatus::Features,
        0,
        16,
        Weak::new(),
    );
    assert!(loaded.pending_entities.is_empty());
    let loaded_proto = loaded.chunk;
    assert_eq!(loaded_proto.get_entities().len(), 1);

    let promoted = loaded_proto.promote_to_full();
    assert_eq!(promoted.pending_entities.len(), 1);
    assert!(promoted.pending_entities[0].is_no_gravity());
    assert!(promoted.pending_entities[0].is_invulnerable());
    assert_eq!(promoted.pending_entities[0].air_supply(), 120);
    assert_eq!(promoted.pending_entities[0].portal_cooldown(), 9);
    assert_eq!(
        promoted.pending_entities[0].custom_name(),
        Some(TextComponent::plain("End Test"))
    );
    assert!(promoted.pending_entities[0].is_custom_name_visible());
    assert!(promoted.pending_entities[0].is_silent());
    assert!(promoted.pending_entities[0].has_glowing_tag());
    assert_eq!(
        promoted.pending_entities[0].tags(),
        vec!["steel:test".to_owned()]
    );
    assert_eq!(
        promoted.pending_entities[0]
            .custom_data()
            .string("marker")
            .map(ToString::to_string),
        Some("roundtrip".to_owned())
    );
}

#[test]
fn prepared_save_reports_handled_runtime_entity_ids() {
    init_globals();

    let pos = ChunkPos::new(0, 0);
    let proto = Chunk::new(single_empty_section(), pos, 0, 16, Weak::new());
    let chunk = proto;
    let entity: SharedEntity = EndCrystalEntity::new(
        &vanilla_entities::END_CRYSTAL,
        next_entity_id(),
        DVec3::new(5.5, 6.0, 7.5),
        Weak::new(),
    );

    let Some(prepared) = ChunkStorage::prepare_chunk_save(
        &chunk,
        ChunkStatus::Features,
        slice::from_ref(&entity),
        true,
    ) else {
        panic!("forced runtime entity save should prepare a chunk save");
    };

    assert_eq!(prepared.handled_runtime_entity_ids, vec![entity.id()]);
    assert_eq!(prepared.persistent.entities.len(), 1);
}

#[test]
fn full_chunk_load_defers_entities_to_world_registration() {
    init_globals();

    let pos = ChunkPos::new(0, 0);
    let proto = Chunk::new(single_empty_section(), pos, 0, 16, Weak::new());
    let chunk = proto;
    let entity: SharedEntity = EndCrystalEntity::new(
        &vanilla_entities::END_CRYSTAL,
        next_entity_id(),
        DVec3::new(5.5, 6.0, 7.5),
        Weak::new(),
    );

    let Some(prepared) = ChunkStorage::prepare_chunk_save(
        &chunk,
        ChunkStatus::Features,
        slice::from_ref(&entity),
        true,
    ) else {
        panic!("forced runtime entity save should prepare a chunk save");
    };

    let loaded = ChunkStorage::persistent_to_chunk(
        &prepared.persistent,
        pos,
        ChunkStatus::Full,
        0,
        16,
        Weak::new(),
    );

    assert_eq!(loaded.status, ChunkStatus::Full);
    assert_eq!(loaded.pending_entities.len(), 1);
    assert_eq!(loaded.pending_entities[0].uuid(), entity.uuid());
}

#[test]
fn placed_glow_item_frame_keeps_its_map_through_chunk_save_and_load() {
    init_globals();

    let fixture = fresh_test_world("glow_frame_reload");
    let world = &fixture.world;
    let support = BlockPos::new(8, 64, 8);
    let direction = Direction::East;
    let attachment = support.relative(direction);
    let pos = ChunkPos::from_block_pos(attachment);
    let holder = insert_ready_full_chunk(world, pos);
    assert!(world.set_block(
        support,
        vanilla_blocks::STONE.default_state(),
        UpdateFlags::UPDATE_NONE,
    ));

    let player = TestPlayerBuilder::new(Arc::clone(world), "FrameTester", next_entity_id()).build();
    let hand = InteractionHand::MainHand;
    let frame_item = &*vanilla_items::GLOW_ITEM_FRAME;
    player
        .inventory
        .lock()
        .set_item_in_hand(hand, ItemStack::new(frame_item));
    let mut context = UseOnContext::new(
        &player,
        hand,
        BlockHitResult {
            location: support.get_center(),
            direction,
            block_pos: support,
            miss: false,
            inside: false,
            world_border_hit: false,
        },
        world,
        Arc::clone(&player.inventory),
    );
    assert_eq!(
        ITEM_BEHAVIORS.get_behavior(frame_item).use_on(&mut context),
        InteractionResult::Success
    );
    assert!(player.inventory.lock().get_item_in_hand(hand).is_empty());
    let frames = world.get_entities_in_aabb_matching(
        &WorldAabb::of_size(attachment.get_center(), 1.0, 1.0, 1.0),
        |entity| entity.entity_type() == &vanilla_entities::GLOW_ITEM_FRAME,
    );
    let [placed_frame] = frames.as_slice() else {
        panic!("using the item should place one glow frame");
    };
    let map = MapItem::create(world, support.x(), support.z(), 0, true, false);
    let map_id = *map.get(MAP_ID).expect("filled map ID");
    player.inventory.lock().set_item_in_hand(hand, map);
    assert_eq!(
        placed_frame.interact(&player, hand, DVec3::ZERO),
        InteractionResult::Success
    );

    let chunk = holder.try_chunk(ChunkStatus::Full).expect("ready chunk");
    let prepared = ChunkStorage::prepare_chunk_save(chunk, ChunkStatus::Full, &frames, true)
        .expect("full chunk should prepare for saving");
    assert_eq!(prepared.persistent.entities.len(), 1);
    let loaded = ChunkStorage::persistent_to_chunk(
        &prepared.persistent,
        pos,
        ChunkStatus::Full,
        holder.min_y(),
        holder.height(),
        Weak::new(),
    );
    let [entity] = loaded.pending_entities.as_slice() else {
        panic!("glow item frame should survive chunk load");
    };
    assert_eq!(entity.entity_type(), &vanilla_entities::GLOW_ITEM_FRAME);
    let loaded_frame = entity
        .cast::<dyn ItemFrame>()
        .expect("loaded item frame behavior");
    assert_eq!(loaded_frame.block_position(), attachment);
    assert_eq!(loaded_frame.direction(), direction);
    let item = loaded_frame.item();
    assert!(item.is(&vanilla_items::FILLED_MAP));
    assert_eq!(item.get(MAP_ID), Some(&map_id));
}

#[test]
fn runtime_entity_passengers_save_nested_and_load_flattened_for_registration() {
    init_globals();

    let pos = ChunkPos::new(0, 0);
    let proto = Chunk::new(single_empty_section(), pos, 0, 16, Weak::new());
    let chunk = proto;
    let vehicle: SharedEntity = EndCrystalEntity::new(
        &vanilla_entities::END_CRYSTAL,
        next_entity_id(),
        DVec3::new(5.5, 6.0, 7.5),
        Weak::new(),
    );
    let passenger: SharedEntity = EndCrystalEntity::new(
        &vanilla_entities::END_CRYSTAL,
        next_entity_id(),
        DVec3::new(5.5, 8.0, 7.5),
        Weak::new(),
    );
    EntityBase::restore_passenger_relationship(&vehicle, &passenger);
    let vehicle_uuid = vehicle.uuid();
    let passenger_uuid = passenger.uuid();
    let entities = [Arc::clone(&vehicle), Arc::clone(&passenger)];

    let Some(prepared) =
        ChunkStorage::prepare_chunk_save(&chunk, ChunkStatus::Features, &entities, true)
    else {
        panic!("forced runtime entity save should prepare a chunk save");
    };

    assert_eq!(prepared.persistent.entities.len(), 1);
    assert_eq!(
        prepared.persistent.entities[0].uuid,
        *vehicle_uuid.as_bytes()
    );
    assert_eq!(prepared.persistent.entities[0].passengers.len(), 1);
    assert_eq!(
        prepared.persistent.entities[0].passengers[0].uuid,
        *passenger_uuid.as_bytes()
    );

    let loaded = ChunkStorage::persistent_to_chunk(
        &prepared.persistent,
        pos,
        ChunkStatus::Full,
        0,
        16,
        Weak::new(),
    );

    assert_eq!(loaded.status, ChunkStatus::Full);
    assert_eq!(loaded.pending_entities.len(), 2);
    let Some(loaded_passenger) = loaded
        .pending_entities
        .iter()
        .find(|entity| entity.uuid() == passenger_uuid)
    else {
        panic!("passenger should load into pending registration list");
    };
    let Some(loaded_vehicle) = loaded_passenger.vehicle() else {
        panic!("passenger should restore its vehicle relationship");
    };
    assert_eq!(loaded_vehicle.uuid(), vehicle_uuid);
    assert!(loaded_vehicle.has_passenger(loaded_passenger.as_ref()));
}

#[test]
fn runtime_entity_passengers_skip_non_serializable_entities_like_vanilla() {
    init_globals();

    let pos = ChunkPos::new(0, 0);
    let proto = Chunk::new(single_empty_section(), pos, 0, 16, Weak::new());
    let chunk = proto;
    let vehicle: SharedEntity = EndCrystalEntity::new(
        &vanilla_entities::END_CRYSTAL,
        next_entity_id(),
        DVec3::new(5.5, 6.0, 7.5),
        Weak::new(),
    );
    let passenger: SharedEntity = TestEntity::shared(
        next_entity_id(),
        DVec3::new(5.5, 8.0, 7.5),
        Weak::new(),
        &vanilla_entities::PLAYER,
    );
    EntityBase::restore_passenger_relationship(&vehicle, &passenger);
    let vehicle_uuid = vehicle.uuid();

    let Some(prepared) = ChunkStorage::prepare_chunk_save(
        &chunk,
        ChunkStatus::Features,
        slice::from_ref(&vehicle),
        true,
    ) else {
        panic!("forced runtime entity save should prepare a chunk save");
    };

    assert_eq!(prepared.persistent.entities.len(), 1);
    assert_eq!(
        prepared.persistent.entities[0].uuid,
        *vehicle_uuid.as_bytes()
    );
    assert!(prepared.persistent.entities[0].passengers.is_empty());

    let loaded = ChunkStorage::persistent_to_chunk(
        &prepared.persistent,
        pos,
        ChunkStatus::Full,
        0,
        16,
        Weak::new(),
    );

    assert_eq!(loaded.status, ChunkStatus::Full);
    assert_eq!(loaded.pending_entities.len(), 1);
    assert_eq!(loaded.pending_entities[0].uuid(), vehicle_uuid);
}

#[test]
fn living_mob_health_and_effects_roundtrip_with_chunk_entities() {
    init_globals();

    let world_fixture = fresh_test_world("living_entity_persistence");
    let pos = DVec3::new(1.5, 64.0, 1.5);
    let pig: SharedEntity =
        PigEntity::new(&vanilla_entities::PIG, next_entity_id(), pos, Weak::new());
    let living = pig
        .cast::<Living<'_>>()
        .expect("pig should be a living entity");
    living.set_health(7.5);
    living.add_mob_effect(ActiveMobEffect::with_duration(
        vanilla_mob_effects::HASTE,
        100,
        1,
    ));

    let persistent = ChunkStorage::entities_to_persistent(slice::from_ref(&pig));
    assert_eq!(persistent.len(), 1);
    assert!(!persistent[0].nbt_data.is_empty());

    let level = Arc::downgrade(&world_fixture.world);
    let loaded =
        ChunkStorage::persistent_to_entity_at_level(&persistent[0], ChunkPos::new(0, 0), &level)
            .expect("saved pig should load");
    let living = loaded
        .cast::<Living<'_>>()
        .expect("loaded pig should be a living entity");

    assert_eq!(living.health(), 7.5);
    let effect = living
        .living_base()
        .mob_effect(vanilla_mob_effects::HASTE)
        .expect("haste effect should persist with the entity");
    assert_eq!(effect.duration(), 100);
    assert_eq!(effect.amplifier(), 1);
}
