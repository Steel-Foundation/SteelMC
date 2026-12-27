use std::{
    sync::{Arc, Weak},
    thread,
};

use uuid::Uuid;

use steel_registry::entity_type::EntityTypeRef;
use steel_registry::sound_event::SoundEventHolder;
use steel_registry::{
    init_vanilla_registry, sound_events, stat::vanilla_stat_types, vanilla_block_entity_types,
    vanilla_custom_stats, vanilla_damage_types, vanilla_entities, vanilla_fluids,
    vanilla_game_rules, vanilla_items,
};

use super::*;
use crate::behavior::init_behaviors;
use crate::block_entity::entities::SignBlockEntity;
use crate::chunk::chunk_ticket_manager::ChunkTicketLevel;
use crate::entity::EntityMethods;
use crate::entity::WeakSelf;
use crate::entity::prelude::*;
use crate::entity::{
    DEATH_DURATION, EntityBase,
    damage::DamageSource,
    entities::{ChickenEntity, PigEntity},
    next_entity_id,
};
use crate::entity::{EntityProps, EntityTable};
use crate::player::{Player, ResetReason};
use crate::test_support::{
    TestPlayerBuilder, dropped_items, fresh_loaded_test_world, fresh_test_world,
    insert_ready_full_chunk, test_world, tick_test_world,
};

const FIRST_HALF: BlockLocalAabb = BlockLocalAabb::new(0.0, 0.0, 0.0, 0.5, 1.0, 1.0);
const SECOND_HALF: BlockLocalAabb = BlockLocalAabb::new(0.5, 0.0, 0.0, 1.0, 1.0, 1.0);
static SPLIT_BLOCK: &[BlockLocalAabb] = &[FIRST_HALF, SECOND_HALF];

#[test]
fn respawn_world_handoff_requires_the_exact_old_player() {
    init_vanilla_registry();
    init_behaviors();
    let world_fixture = fresh_test_world("exact_respawn_world_handoff");
    let world = &world_fixture.world;
    let uuid = Uuid::from_u128(1);
    let old = TestPlayerBuilder::new(Arc::clone(world), "Old", 1)
        .uuid(uuid)
        .build();
    let replacement = TestPlayerBuilder::new(Arc::clone(world), "Replacement", 1)
        .uuid(uuid)
        .build();
    let stale = TestPlayerBuilder::new(Arc::clone(world), "Stale", 1)
        .uuid(uuid)
        .build();

    assert!(world.add_player(Arc::clone(&old), ResetReason::InitialJoin));
    assert!(!world.player_area_map.is_empty());
    let tracked = TrackerTestEntity::shared(2);
    world.entity_tracker().add(
        &tracked,
        |_| vec![old.id()],
        |player_id| (player_id == old.id()).then(|| Arc::clone(&old)),
    );
    assert_eq!(world.entity_tracker().tracking_player_ids(2), [old.id()]);
    old.living().set_sleeping_pos(BlockPos::new(0, 64, 0));
    assert!(old.living().is_sleeping());

    assert!(world.detach_player_for_respawn(&old, true));
    let Some(retained) = world.players.get_by_uuid(&uuid) else {
        panic!("same-world respawn should retain its exact old map occupant");
    };
    assert!(Arc::ptr_eq(&retained, &old));
    assert!(world.get_entity_by_id(old.id()).is_none());
    assert!(world.player_area_map.is_empty());
    assert_eq!(
        world.entity_tracker().tracking_player_ids(2),
        Vec::<i32>::new()
    );
    assert!(old.last_tracking_view.lock().is_none());
    assert!(!old.living().is_sleeping());
    assert!(old.try_set_position(DVec3::new(1.0, 64.0, 1.0)).is_ok());

    let leave_game = vanilla_stat_types::CUSTOM.get(&vanilla_custom_stats::LEAVE_GAME);
    assert!(
        old.stats()
            .iter()
            .all(|(stat, count)| *stat != leave_game || *count == 0)
    );

    assert!(world.install_respawned_player(Arc::clone(&replacement), Some(&old)));
    let Some(installed) = world.players.get_by_uuid(&uuid) else {
        panic!("fresh player should own the world player map");
    };
    assert!(Arc::ptr_eq(&installed, &replacement));
    assert!(world.get_entity_by_id(replacement.id()).is_some());
    assert!(!world.player_area_map.is_empty());
    assert!(replacement.last_tracking_view.lock().is_some());

    assert!(!world.install_respawned_player(stale, Some(&old)));
    assert!(!world.detach_player_for_respawn(&old, false));
    let Some(still_installed) = world.players.get_by_uuid(&uuid) else {
        panic!("stale cleanup must not remove the installed replacement");
    };
    assert!(Arc::ptr_eq(&still_installed, &replacement));

    assert!(world.remove_respawned_player(&replacement));
    assert!(world.players.get_by_uuid(&uuid).is_none());
    assert!(world.get_entity_by_id(replacement.id()).is_none());
}

#[test]
// Vanilla removes the whole mount tree on disconnect and keeps it in the player's
// `RootVehicle` data. The mount disappearing is expected, not a lost entity.
// https://feedback.minecraft.net/hc/en-us/community/posts/18425696179213-Dismount-on-Disconnect-Gamerule
fn disconnect_while_riding_removes_the_vehicle_like_vanilla() {
    init_vanilla_registry();
    init_behaviors();
    let world_fixture = fresh_test_world("disconnect_riding_vehicle");
    let world = &world_fixture.world;
    insert_ready_full_chunk(world, ChunkPos::new(0, 0));

    let vehicle: SharedEntity = PigEntity::new(
        &vanilla_entities::PIG,
        next_entity_id(),
        DVec3::new(1.0, 64.0, 1.0),
        Arc::downgrade(world),
    );
    world
        .try_add_entity(Arc::clone(&vehicle))
        .expect("the test vehicle should attach to the loaded chunk");

    let player = TestPlayerBuilder::new(Arc::clone(world), "Rider", next_entity_id()).build();
    assert!(world.add_player(Arc::clone(&player), ResetReason::InitialJoin));
    assert!(player.start_riding(&vehicle, false));
    assert_eq!(
        player.root_vehicle().map(|root| root.id()),
        Some(vehicle.id())
    );

    let (player, _domain, saved) = world.detach_player_for_disconnect(Arc::clone(&player));

    assert!(vehicle.is_removed());
    assert_eq!(
        vehicle.removal_reason(),
        Some(RemovalReason::StoredWithPlayer),
        "vanilla removes the mount with UNLOADED_WITH_PLAYER"
    );
    assert!(
        world.get_entity_by_id(vehicle.id()).is_none(),
        "the mount disappears from the world when its rider disconnects"
    );
    assert!(player.vehicle().is_none());
    assert_eq!(
        saved.root_vehicle.as_ref().map(|root| root.entity.uuid),
        Some(*vehicle.uuid().as_bytes()),
        "the mount is carried in the player's saved data"
    );
}

fn advance_scheduling_until(world: &Arc<World>, mut ready: impl FnMut() -> bool) {
    let _runtime_guard = world.chunk_map.chunk_runtime.enter();
    for _ in 0..10_000 {
        world.chunk_map.advance_scheduling();
        if ready() {
            return;
        }
        thread::sleep(Duration::from_millis(1));
    }
    panic!("chunk scheduling condition did not become ready");
}

#[test]
fn sound_range_uses_event_range_and_strict_vanilla_boundary() {
    init_vanilla_registry();
    let sound = SoundEventHolder::Registry(&sound_events::ENTITY_PLAYER_LEVELUP);

    assert!(sound_is_within_range(&sound, 0.75, 255.0));
    assert!(!sound_is_within_range(&sound, 0.75, 256.0));
}

#[test]
fn face_directed_item_drops_respect_block_drops_game_rule() {
    init_vanilla_registry();
    let world_fixture = fresh_loaded_test_world("face_drop_game_rule");
    let world = &world_fixture.world;
    assert!(world.set_game_rule(&vanilla_game_rules::BLOCK_DROPS, false));

    let dropped = world.pop_resource_from_face(
        BlockPos::new(8, 64, 8),
        Direction::Up,
        ItemStack::new(&vanilla_items::HANGING_ROOTS),
    );

    assert!(dropped.is_none());
}

#[test]
fn container_item_drops_have_no_pickup_delay() {
    init_vanilla_registry();
    let world_fixture = fresh_loaded_test_world("container_drop_pickup_delay");
    let world = &world_fixture.world;
    let pos = BlockPos::new(8, 64, 8);
    world.drop_item_stack(pos, ItemStack::new(&vanilla_items::BUCKET));

    let drops = dropped_items(world, pos.get_center());
    assert_eq!(drops.len(), 1);
    let Some(item) = drops[0].downcast_ref::<ItemEntity>() else {
        panic!("expected a dropped item entity");
    };
    assert!(!item.has_pickup_delay());
}

#[test]
fn generic_shape_update_does_not_schedule_non_source_fluid() {
    init_vanilla_registry();
    init_behaviors();
    let world_fixture = fresh_loaded_test_world("shape_update_fluid_ownership");
    let world = &world_fixture.world;
    let pos = BlockPos::new(0, 64, 0);
    let flowing_water = vanilla_blocks::WATER
        .default_state()
        .set_value(&BlockStateProperties::LEVEL, 1);

    assert!(world.set_block(pos, flowing_water, UpdateFlags::UPDATE_SKIP_ON_PLACE));
    assert!(!world.has_scheduled_fluid_tick(pos, &vanilla_fluids::FLOWING_WATER));

    world.execute_neighbor_shape_update(
        Direction::North,
        pos,
        pos.north(),
        flowing_water,
        UpdateFlags::UPDATE_NONE,
        512,
    );

    assert!(!world.has_scheduled_fluid_tick(pos, &vanilla_fluids::FLOWING_WATER));
}

#[test]
fn closest_portal_candidate_filters_then_tiebreaks_by_y() {
    let center = BlockPos::new(0, 64, 0);
    let candidates = [
        BlockPos::new(1, 64, 0),
        BlockPos::new(0, 67, 0),
        BlockPos::new(0, 61, 0),
    ];

    assert_eq!(
        closest_portal_candidate(candidates, center, |pos| pos.x() != 1),
        Some(BlockPos::new(0, 61, 0))
    );
}

#[test]
fn nether_portal_frame_offsets_match_vanilla_create_portal_axes() {
    let origin = BlockPos::new(10, 70, 20);

    assert_eq!(
        nether_portal_frame_offset_pos(origin, Direction::East, 1, 2, -1),
        BlockPos::new(11, 72, 19)
    );
    assert_eq!(
        nether_portal_frame_offset_pos(origin, Direction::South, 1, 2, -1),
        BlockPos::new(11, 72, 21)
    );
    assert_eq!(
        nether_portal_frame_offset_pos(origin, Direction::East, 0, -1, 1),
        BlockPos::new(10, 69, 21)
    );
}

#[test]
fn nether_portal_creation_scan_origin_matches_vanilla_column_shift() {
    let column = BlockPos::new(10, 0, 20);

    assert_eq!(
        nether_portal_creation_scan_origin(column, Direction::East, 70),
        BlockPos::new(9, 70, 20)
    );
    assert_eq!(
        nether_portal_creation_scan_origin(column, Direction::South, 70),
        BlockPos::new(10, 70, 19)
    );
}

struct TrackerTestEntity {
    base: EntityBase,
}

impl TrackerTestEntity {
    fn shared(id: i32) -> SharedEntity {
        Arc::new(Self {
            base: EntityBase::with_uuid(
                id,
                Uuid::from_u128(id as u128),
                DVec3::ZERO,
                vanilla_entities::ITEM.dimensions,
                Weak::new(),
                WeakSelf::detached(),
            ),
        })
    }
}

crate::entity::impl_test_downcast_type!(TrackerTestEntity);

impl Entity for TrackerTestEntity {
    fn base(&self) -> &EntityBase {
        &self.base
    }

    fn entity_type(&self) -> EntityTypeRef {
        &vanilla_entities::ITEM
    }
}

impl EntityTable for TrackerTestEntity {
    type Layer = EntityLayer;
    const ENTITY: EntityProps<Self> = EntityProps::new();
}

#[test]
fn entity_breaker_is_available_to_chorus_flower_loot() {
    init_vanilla_registry();
    init_behaviors();

    let state = vanilla_blocks::CHORUS_FLOWER.default_state();
    let pos = BlockPos::new(1_312, 64, 1_312);
    let breaker = TrackerTestEntity::shared(987_654);
    let world_fixture = fresh_test_world("entity_breaker_loot");
    let world = &world_fixture.world;
    let context = BlockLootContext::new(world, pos).with_entity(Some(breaker.as_ref()));
    let drops = context.get_drops(state);

    assert_eq!(drops.len(), 1);
    assert_eq!(drops[0].item(), &*vanilla_items::CHORUS_FLOWER);
    assert_eq!(drops[0].count(), 1);
    assert_eq!(BlockLootContext::new(world, pos).get_drops(state).len(), 0);
}

#[test]
fn wall_torch_variants_use_their_standing_torch_loot_tables() {
    init_vanilla_registry();
    init_behaviors();

    let world_fixture = fresh_test_world("wall_torch_variant_loot");
    let world = &world_fixture.world;
    let context = BlockLootContext::new(world, BlockPos::new(0, 64, 0));
    let cases = [
        (&vanilla_blocks::WALL_TORCH, &*vanilla_items::TORCH),
        (
            &vanilla_blocks::SOUL_WALL_TORCH,
            &*vanilla_items::SOUL_TORCH,
        ),
        (
            &vanilla_blocks::COPPER_WALL_TORCH,
            &*vanilla_items::COPPER_TORCH,
        ),
    ];

    for (block, expected_item) in cases {
        let drops = context.get_drops(block.default_state());
        assert_eq!(drops.len(), 1, "{block:?}");
        assert_eq!(drops[0].item(), expected_item, "{block:?}");
        assert_eq!(drops[0].count(), 1, "{block:?}");
    }
}

fn assert_vec3_close(left: DVec3, right: DVec3) {
    let diff = left - right;
    assert!(
        diff.length_squared() < 1.0e-24,
        "expected {left:?} to equal {right:?}"
    );
}

#[test]
fn nearest_player_range_uses_vanilla_strict_boundary() {
    assert!(nearest_player_distance_in_range(63.999, 8.0, 64.0));
    assert!(!nearest_player_distance_in_range(64.0, 8.0, 64.0));
}

#[test]
fn nearest_player_negative_range_is_unbounded() {
    assert!(nearest_player_distance_in_range(1_000_000.0, -1.0, 1.0));
}

#[test]
fn level_event_recipient_range_uses_block_corner_and_strict_boundary() {
    let event_pos = BlockPos::ZERO;

    assert!(World::recipient_within_64_blocks(
        DVec3::new(-63.999, 0.0, 0.0),
        event_pos,
    ));
    assert!(!World::recipient_within_64_blocks(
        DVec3::new(-64.0, 0.0, 0.0),
        event_pos,
    ));
    assert!(!World::recipient_within_64_blocks(
        DVec3::new(64.25, 0.0, 0.0),
        event_pos,
    ));
}

#[test]
fn level_event_range_is_independent_of_chunk_tracking_view() {
    let player_pos = DVec3::new(15.9, 64.0, 0.0);
    let event_pos = BlockPos::new(64, 64, 0);
    let view = PlayerChunkView::new(ChunkPos::new(0, 0), 2);

    assert!(!view.contains(ChunkPos::from_block_pos(event_pos)));
    assert!(World::recipient_within_64_blocks(player_pos, event_pos));
}

#[test]
fn particle_recipient_range_uses_block_center_and_strict_boundary() {
    let player_pos = BlockPos::ZERO;

    assert!(World::particle_recipient_in_range(
        player_pos,
        DVec3::new(32.499, 0.5, 0.5),
        false,
    ));
    assert!(!World::particle_recipient_in_range(
        player_pos,
        DVec3::new(32.5, 0.5, 0.5),
        false,
    ));
    assert!(World::particle_recipient_in_range(
        player_pos,
        DVec3::new(512.499, 0.5, 0.5),
        true,
    ));
    assert!(!World::particle_recipient_in_range(
        player_pos,
        DVec3::new(512.5, 0.5, 0.5),
        true,
    ));
}

#[test]
fn spawnable_bounds_match_vanilla_teleport_command_bounds() {
    assert!(World::is_in_spawnable_bounds(BlockPos::new(0, 320, 0)));
    assert!(World::is_in_spawnable_bounds(BlockPos::new(
        29_999_999,
        19_999_999,
        -30_000_000
    )));
    assert!(!World::is_in_spawnable_bounds(BlockPos::new(
        30_000_000, 0, 0
    )));
    assert!(!World::is_in_spawnable_bounds(BlockPos::new(
        0,
        -20_000_001,
        0
    )));
    assert!(!World::is_in_spawnable_bounds(BlockPos::new(
        0, 20_000_000, 0
    )));
}

#[test]
fn absolute_world_bounds_use_the_vanilla_limit_instead_of_chunk_storage_bounds() {
    const VANILLA_HORIZONTAL_LIMIT: i32 = 30_000_000;

    let world = test_world();
    let edge = BlockPos::new(
        VANILLA_HORIZONTAL_LIMIT - 1,
        world.get_max_y(),
        -VANILLA_HORIZONTAL_LIMIT,
    );
    let outside_vanilla = BlockPos::new(VANILLA_HORIZONTAL_LIMIT, world.get_max_y(), 0);

    assert!(world.is_in_world_bounds(edge));
    assert!(world.is_in_valid_bounds(outside_vanilla));
    assert!(!world.is_in_world_bounds(outside_vanilla));
    assert!(!world.is_in_world_bounds(BlockPos::new(0, world.get_max_y() + 1, 0,)));
}

#[test]
fn block_state_outside_world_bounds_is_void_air() {
    init_vanilla_registry();
    let world = test_world();

    assert_eq!(
        world.get_block_state(BlockPos::new(0, world.get_min_y() - 1, 0)),
        vanilla_blocks::VOID_AIR.default_state()
    );
    assert_eq!(
        world.get_block_state(BlockPos::new(BlockPos::MAX_HORIZONTAL_COORDINATE, 0, 0)),
        vanilla_blocks::VOID_AIR.default_state()
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one state sequence documents the Vanilla client-publication gates"
)]
fn set_block_matches_vanilla_update_limit_and_client_publication_gates() {
    init_vanilla_registry();
    init_behaviors();

    let world_fixture = fresh_test_world("set_block_publication_gates");
    let world = &world_fixture.world;
    let pos = BlockPos::new(1_504, 64, 1_504);
    let chunk_pos = ChunkPos::from_block_pos(pos);
    let player_id = Uuid::from_u128(1);
    let simulation_receipt = world
        .chunk_map
        .queue_test_player_ticket_add(chunk_pos, player_id);
    advance_scheduling_until(world, || {
        world
            .chunk_map
            .is_ticket_receipt_committed(simulation_receipt)
            && world.chunk_map.with_full_chunk(chunk_pos, |_| ()).is_some()
            && world
                .chunk_map
                .is_block_ticking_full_chunk_loaded(chunk_pos)
    });

    // Stop background generation and wait for in-flight setup work before
    // measuring client-visible revisions. Chunk lighting can publish
    // independently of the block updates exercised below.
    world.chunk_map.stop_generation_refill_loop();
    world.chunk_map.task_tracker.close();
    world
        .chunk_map
        .chunk_runtime
        .block_on(world.chunk_map.task_tracker.wait());

    let holder = world
        .chunk_map
        .chunks
        .read_sync(&chunk_pos, |_, holder| Arc::clone(holder))
        .expect("loaded test chunk should have a holder");
    assert!(
        world
            .chunk_map
            .is_block_ticking_full_chunk_loaded(chunk_pos)
    );

    let pre_light_revision = holder.packet_content_revision();
    assert!(world.set_block_with_limit(
        pos,
        vanilla_blocks::DIRT.default_state(),
        UpdateFlags::UPDATE_NONE,
        0,
    ));
    assert_eq!(
        world.get_block_state(pos),
        vanilla_blocks::DIRT.default_state()
    );
    assert_eq!(holder.packet_content_revision(), pre_light_revision);

    // The first non-air block queues lighting independently of client updates.
    // Settle it before measuring block-publication-only revisions.
    world.chunk_map.broadcast_changed_chunks();
    let publication_revision = holder.packet_content_revision();

    assert!(world.set_block(
        pos,
        vanilla_blocks::STONE.default_state(),
        UpdateFlags::UPDATE_NONE,
    ));
    assert_eq!(holder.packet_content_revision(), publication_revision);

    assert!(world.set_block(
        pos,
        vanilla_blocks::DIRT.default_state(),
        UpdateFlags::UPDATE_CLIENTS,
    ));
    assert_eq!(holder.packet_content_revision(), publication_revision + 1);

    assert!(world.set_block(
        pos,
        vanilla_blocks::STONE.default_state(),
        UpdateFlags::UPDATE_CLIENTS | UpdateFlags::UPDATE_INVISIBLE,
    ));
    assert_eq!(holder.packet_content_revision(), publication_revision + 2);

    let unsupported_fire_pos = pos.offset(2, 0, 0);
    assert!(world.get_block_state(unsupported_fire_pos).is_air());
    assert!(world.set_block(
        unsupported_fire_pos,
        vanilla_blocks::FIRE.default_state(),
        UpdateFlags::UPDATE_CLIENTS,
    ));
    assert!(world.get_block_state(unsupported_fire_pos).is_air());
    assert_eq!(holder.packet_content_revision(), publication_revision + 3);

    let loading_level = ChunkTicketLevel::BLOCK_TICKING_CHUNK;
    let loading_receipt = world
        .chunk_map
        .acquire_chunk_request_leases(&[chunk_pos], loading_level)
        .expect("one request lease should produce a receipt");
    let removal_receipt = world
        .chunk_map
        .queue_test_player_ticket_remove(chunk_pos, player_id);
    advance_scheduling_until(world, || {
        world.chunk_map.is_ticket_receipt_committed(loading_receipt)
            && world.chunk_map.is_ticket_receipt_committed(removal_receipt)
    });

    assert!(
        world
            .chunk_map
            .is_block_ticking_full_chunk_loaded(chunk_pos),
        "client publication should remain enabled for load-only BlockTicking chunks"
    );
    let load_only_revision = holder.packet_content_revision();
    assert!(world.set_block(
        pos,
        vanilla_blocks::DIRT.default_state(),
        UpdateFlags::UPDATE_CLIENTS,
    ));
    assert_eq!(holder.packet_content_revision(), load_only_revision + 1);

    let full_only_level = ChunkTicketLevel::FULL_CHUNK;
    let full_only_receipt = world
        .chunk_map
        .acquire_chunk_request_leases(&[chunk_pos], full_only_level)
        .expect("one request lease should produce a receipt");
    let loading_removal_receipt = world
        .chunk_map
        .release_chunk_request_leases(&[chunk_pos], loading_level)
        .expect("one request lease release should produce a receipt");
    advance_scheduling_until(world, || {
        world
            .chunk_map
            .is_ticket_receipt_committed(full_only_receipt)
            && world
                .chunk_map
                .is_ticket_receipt_committed(loading_removal_receipt)
    });

    assert!(
        !world
            .chunk_map
            .is_block_ticking_full_chunk_loaded(chunk_pos)
    );
    let non_ticking_revision = holder.packet_content_revision();

    assert!(world.set_block(
        pos,
        vanilla_blocks::STONE.default_state(),
        UpdateFlags::UPDATE_CLIENTS,
    ));
    assert_eq!(holder.packet_content_revision(), non_ticking_revision);
    world.send_block_updated(pos);
    assert_eq!(holder.packet_content_revision(), non_ticking_revision);

    let _ = world
        .chunk_map
        .release_chunk_request_leases(&[chunk_pos], full_only_level);
    world.chunk_map.advance_scheduling();
    world
        .chunk_map
        .chunk_runtime
        .block_on(world.chunk_map.task_tracker.wait());
}

#[test]
fn block_entity_update_invalidates_cached_chunk_packet_revision() {
    init_vanilla_registry();
    init_behaviors();
    let fixture = fresh_loaded_test_world("block_entity_update_chunk_revision");
    let world = &fixture.world;
    let holder = world
        .chunk_map
        .chunks
        .read_sync(&ChunkPos::new(0, 0), |_, holder| Arc::clone(holder))
        .expect("loaded test chunk should have a holder");
    let revision = holder.packet_content_revision();

    world.broadcast_block_entity_update(
        BlockPos::new(8, 64, 8),
        &vanilla_block_entity_types::SIGN,
        NbtCompound::new(),
    );

    assert_eq!(holder.packet_content_revision(), revision + 1);
}

#[test]
fn block_entity_add_and_remove_invalidate_cached_chunk_packet_revision() {
    init_vanilla_registry();
    init_behaviors();
    let fixture = fresh_loaded_test_world("block_entity_membership_chunk_revision");
    let world = &fixture.world;
    let holder = world
        .chunk_map
        .chunks
        .read_sync(&ChunkPos::new(0, 0), |_, holder| Arc::clone(holder))
        .expect("loaded test chunk should have a holder");
    let pos = BlockPos::new(8, 64, 8);
    let state = vanilla_blocks::OAK_SIGN.default_state();
    assert!(world.set_block(pos, state, UpdateFlags::UPDATE_NONE));
    let revision = holder.packet_content_revision();

    let sign: SharedBlockEntity = Arc::new(SignBlockEntity::new(Arc::downgrade(world), pos, state));
    assert!(world.set_block_entity(Arc::clone(&sign)));
    assert_eq!(holder.packet_content_revision(), revision + 1);

    assert!(world.remove_block_entity_if_same(sign.as_ref()));
    assert_eq!(holder.packet_content_revision(), revision + 2);
}

#[test]
fn light_packet_tracking_border_matches_vanilla_pending_chunk_rule() {
    let view = PlayerChunkView::new(ChunkPos::new(0, 0), 2);
    let center = ChunkPos::new(0, 0);

    assert!(!World::chunk_is_on_packet_tracked_border(
        view,
        center,
        &|pos| view.contains(pos)
    ));
    assert!(World::chunk_is_on_packet_tracked_border(
        view,
        ChunkPos::new(3, 0),
        &|_| true
    ));
    assert!(World::chunk_is_on_packet_tracked_border(
        view,
        center,
        &|pos| pos != ChunkPos::new(1, 0)
    ));
    assert!(!World::chunk_is_on_packet_tracked_border(
        view,
        center,
        &|pos| pos != center
    ));
}

#[test]
fn navigating_mob_tracker_tracks_only_pathfinder_mobs() {
    init_vanilla_registry();

    let tracker = NavigatingMobTracker::new();
    let non_pathfinder = TrackerTestEntity::shared(1);
    let chicken: SharedEntity =
        ChickenEntity::new(&vanilla_entities::CHICKEN, 2, DVec3::ZERO, Weak::new());

    tracker.track(&non_pathfinder);
    assert_eq!(tracker.ids().len(), 0);

    tracker.track(&chicken);
    tracker.track(&chicken);
    assert_eq!(tracker.ids(), [2]);

    tracker.untrack(2);
    assert_eq!(tracker.ids().len(), 0);
}

#[test]
fn clip_shape_hits_closest_block_face() {
    let Some(hit) = World::clip_shape(
        BlockPos::ZERO,
        DVec3::new(-1.0, 0.5, 0.5),
        DVec3::new(1.0, 0.5, 0.5),
        OffsetVoxelShape::without_offset(VoxelShape::from_boxes(SPLIT_BLOCK)),
    ) else {
        panic!("expected shape hit");
    };

    assert!(!hit.inside);
    assert_eq!(hit.direction, Direction::West);
    assert_eq!(hit.block_pos, BlockPos::ZERO);
    assert_vec3_close(hit.location, DVec3::new(0.0, 0.5, 0.5));
}

#[test]
fn clip_shape_reports_inside_start_like_vanilla_voxel_shape() {
    let Some(hit) = World::clip_shape(
        BlockPos::ZERO,
        DVec3::new(0.5, 0.5, 0.5),
        DVec3::new(2.5, 0.5, 0.5),
        OffsetVoxelShape::without_offset(VoxelShape::FULL_BLOCK),
    ) else {
        panic!("expected inside shape hit");
    };

    assert!(hit.inside);
    assert_eq!(hit.direction, Direction::West);
    assert_vec3_close(hit.location, DVec3::new(0.502, 0.5, 0.5));
}

#[test]
fn clip_local_aabb_supports_runtime_fluid_heights() {
    let Some(hit) = World::clip_local_aabb(
        BlockPos::ZERO,
        DVec3::new(0.5, 2.0, 0.5),
        DVec3::new(0.5, 0.0, 0.5),
        BlockLocalAabb::new(0.0, 0.0, 0.0, 1.0, 0.5, 1.0),
    ) else {
        panic!("expected fluid shape hit");
    };

    assert_eq!(hit.direction, Direction::Up);
    assert_vec3_close(hit.location, DVec3::new(0.5, 0.5, 0.5));
}

#[test]
fn can_see_sky_requires_full_sky_light_like_vanilla_26_2() {
    init_vanilla_registry();
    init_behaviors();
    let world_fixture = fresh_loaded_test_world("can_see_sky_light");
    let world = &world_fixture.world;
    let pos = BlockPos::new(8, 65, 8);

    // Open sky has full sky light regardless of time of day.
    assert!(world.can_see_sky(pos));

    assert!(world.set_block(
        pos.above(),
        vanilla_blocks::STONE.default_state(),
        UpdateFlags::UPDATE_ALL,
    ));
    // The world tick loop drains queued light updates; tests must do so manually.
    world.chunk_map.broadcast_changed_chunks();
    assert!(!world.can_see_sky(pos));
}

#[test]
fn precipitation_sky_exposure_requires_light_and_heightmap_gates() {
    init_vanilla_registry();
    init_behaviors();
    let world_fixture = fresh_loaded_test_world("precipitation_sky_exposure");
    let world = &world_fixture.world;
    let pos = BlockPos::new(8, 65, 8);

    assert!(world.can_see_sky_for_precipitation(pos));

    assert!(world.set_block(
        pos.above(),
        vanilla_blocks::STONE.default_state(),
        UpdateFlags::UPDATE_ALL,
    ));
    world.chunk_map.broadcast_changed_chunks();
    assert!(!world.can_see_sky_for_precipitation(pos));

    // Glass passes the light gate but blocks the heightmap gate.
    assert!(world.set_block(
        pos.above(),
        vanilla_blocks::GLASS.default_state(),
        UpdateFlags::UPDATE_ALL,
    ));
    world.chunk_map.broadcast_changed_chunks();
    assert!(world.can_see_sky(pos));
    assert!(!world.can_see_sky_for_precipitation(pos));

    // Water fails the light gate despite an unobstructed heightmap.
    assert!(world.set_block(
        pos.above(),
        vanilla_blocks::AIR.default_state(),
        UpdateFlags::UPDATE_ALL,
    ));
    assert!(world.set_block(
        pos,
        vanilla_blocks::WATER.default_state(),
        UpdateFlags::UPDATE_ALL,
    ));
    world.chunk_map.broadcast_changed_chunks();
    assert!(!world.can_see_sky_for_precipitation(pos));
}

#[test]
fn fluid_clip_height_treats_source_and_flowing_variants_as_same_fluid_above() {
    init_vanilla_registry();
    init_behaviors();

    let height = World::fluid_clip_height_from_above(
        FluidState::source(&vanilla_fluids::WATER),
        FluidState::flowing(&vanilla_fluids::FLOWING_WATER, 4, false),
    );

    assert_eq!(height.to_bits(), 1.0_f64.to_bits());
}

#[test]
fn removed_dead_players_continue_ticking_stats() {
    init_vanilla_registry();
    init_behaviors();
    let world_fixture = fresh_test_world("removed_dead_player_ticking");
    let world = &world_fixture.world;
    insert_ready_full_chunk(world, ChunkPos::new(0, 0));
    let player = TestPlayerBuilder::new(Arc::clone(world), "Dead", next_entity_id()).build();
    assert!(world.add_player(Arc::clone(&player), ResetReason::InitialJoin));

    player.living().set_health(0.0);
    player
        .living()
        .die(&DamageSource::environment(&vanilla_damage_types::GENERIC));
    let death_duration = u64::try_from(DEATH_DURATION).expect("death duration is positive");
    for tick in 0..death_duration {
        tick_test_world(world, tick, true);
    }
    assert!(
        player.is_removed(),
        "the death animation should remove the player entity"
    );

    let time_since_rest = vanilla_stat_types::CUSTOM.get(&vanilla_custom_stats::TIME_SINCE_REST);
    let stat_count = |player: &Player| {
        player
            .stats()
            .into_iter()
            .find_map(|(stat, count)| (stat == time_since_rest).then_some(count))
            .unwrap_or(0)
    };
    let before = stat_count(&player);
    let tick_count_before = Entity::tick_count(player.as_ref());

    tick_test_world(world, death_duration, true);

    assert_eq!(
        stat_count(&player),
        before + 1,
        "removed players should keep accruing TIME_SINCE_REST like vanilla"
    );
    assert_eq!(
        Entity::tick_count(player.as_ref()),
        tick_count_before,
        "removed players skip commonTick, so tickCount stays frozen like vanilla"
    );
}
