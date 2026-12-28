use std::{sync::Arc, time::Duration};

use glam::DVec3;
use tokio::time::sleep;

use steel_registry::{
    item_stack::ItemStack, stat::vanilla_stat_types, vanilla_blocks, vanilla_custom_stats,
    vanilla_entities, vanilla_items,
};
use steel_utils::{BlockPos, ChunkPos, types::UpdateFlags};

use super::*;
use crate::chunk::status::ChunkStatus;
use crate::command::{
    PendingCommandExecutionQueue, execution::CommandSource, sender::CommandSender,
};
use crate::entity::{RemovalReason, entities::PigEntity, next_entity_id};
use crate::inventory::{container::Container as _, lock::ContainerLockGuard};
use crate::player::ResetReason;
use crate::test_support::insert_ready_full_chunk;

/// Chunk coordinate outside the offline server's spawn area, so the test owns its holder.
const UNLOADED_CHUNK_COORD: i32 = 32;

async fn run_console_command_to_completion(server: &Arc<Server>, command: &str) {
    let mut pending = PendingCommandExecutionQueue::<CommandSource>::new();
    server
        .submit_command(CommandSender::Console, command.to_owned(), None)
        .expect("console command should submit");
    server.tick_command_requests(&mut pending);
    tick_commands_until(server, &mut pending, |pending| pending.len() == 0).await;
}

/// Ticks commands until `done`, which is checked before anything else can run. A save may skip
/// ticks first, such as while startup still writes unloaded spawn chunks.
async fn tick_commands_until(
    server: &Arc<Server>,
    pending: &mut PendingCommandExecutionQueue<CommandSource>,
    done: impl Fn(&PendingCommandExecutionQueue<CommandSource>) -> bool,
) {
    for _ in 0..5_000 {
        if done(pending) {
            return;
        }
        sleep(Duration::from_millis(1)).await;
        server.tick_pending_command_executions(pending);
    }
    panic!("commands did not reach the expected state within the timeout");
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one end-to-end scenario drives both save-all variants against the same live state"
)]
fn save_all_and_flush_persist_live_state_and_keep_handles_open() {
    with_server_runtime(|runtime| {
        runtime.block_on(async {
            let save_root = test_storage_root("save-all-live");
            let server = Arc::new(
                offline_server(runtime, &save_root, UNROUTABLE_SERVICES)
                    .await
                    .expect("an offline server should start"),
            );

            let world = Arc::clone(
                server
                    .worlds
                    .server_default_world()
                    .expect("server should have a default world"),
            );
            let chunk_pos = ChunkPos::new(UNLOADED_CHUNK_COORD, UNLOADED_CHUNK_COORD);
            let block_x = chunk_pos.middle_block_x();
            let block_z = chunk_pos.middle_block_z();
            let holder = insert_ready_full_chunk(&world, chunk_pos);
            for _ in 0..5_000 {
                world.process_pending_entity_loads();
                if world.entity_manager().is_chunk_loaded(chunk_pos) {
                    break;
                }
                sleep(Duration::from_millis(1)).await;
            }

            // Mutate terrain, spawn an entity, add an online player with items, and dirty level data.
            assert!(world.set_block(
                BlockPos::new(block_x + 4, 64, block_z + 4),
                vanilla_blocks::STONE.default_state(),
                UpdateFlags::UPDATE_NONE,
            ));
            let pig: SharedEntity = PigEntity::new(
                &vanilla_entities::PIG,
                next_entity_id(),
                DVec3::new(f64::from(block_x) + 3.5, 64.0, f64::from(block_z) + 5.5),
                Arc::downgrade(&world),
            );
            let pig_uuid = pig.uuid();
            world
                .try_add_entity(Arc::clone(&pig))
                .expect("pig should register");

            let TestConnectionHandles { connection, .. } = test_connection();
            let player = test_player_with_connection(
                &server,
                Arc::clone(&world),
                "SaveAllTester",
                next_entity_id(),
                connection,
            );
            let player_uuid = player.gameprofile.id();
            player
                .inventory
                .lock()
                .set_item(0, ItemStack::with_count(&vanilla_items::DIAMOND, 5));
            assert!(server.online_players.insert(Arc::clone(&player)));
            assert!(world.add_player(Arc::clone(&player), ResetReason::InitialJoin));
            world.level_data.write().mark_dirty();

            // Run `/save-all` (no flush).
            run_console_command_to_completion(&server, "save-all").await;

            // Player stays online and does NOT receive LEAVE_GAME.
            assert!(server.online_players.get_by_uuid(&player_uuid).is_some());
            let leave_game = vanilla_stat_types::CUSTOM.get(&vanilla_custom_stats::LEAVE_GAME);
            assert!(
                player
                    .stats()
                    .into_iter()
                    .all(|(stat, count)| stat != leave_game || count == 0),
                "live /save-all must not award LEAVE_GAME"
            );

            // Player domain data, chunk, level data, and entity column are persisted.
            let loaded_player = server
                .player_data_storage
                .load_domain(world.domain(), player_uuid)
                .await
                .expect("player data load should succeed")
                .expect("player data should be saved by /save-all");
            assert_eq!(loaded_player.inventory.len(), 1);
            assert_eq!(loaded_player.inventory[0].item.count(), 5);
            assert!(
                !holder
                    .try_chunk(ChunkStatus::Full)
                    .expect("full chunk")
                    .is_dirty(),
                "dirty chunk should be cleared after /save-all"
            );

            // Mutate again and run `/save-all flush` to verify handles stayed open & durable.
            assert!(world.set_block(
                BlockPos::new(block_x + 5, 64, block_z + 4),
                vanilla_blocks::DIRT.default_state(),
                UpdateFlags::UPDATE_NONE,
            ));
            let moved_pig_pos =
                DVec3::new(f64::from(block_x) + 7.5, 64.0, f64::from(block_z) + 5.5);
            pig.try_set_position(moved_pig_pos)
                .expect("pig move should succeed");

            run_console_command_to_completion(&server, "save-all flush").await;

            assert!(
                !holder
                    .try_chunk(ChunkStatus::Full)
                    .expect("full chunk")
                    .is_dirty(),
                "second edit should be saved by /save-all flush"
            );
            let persisted_entities = world
                .entity_store
                .load_column(chunk_pos)
                .await
                .expect("entity column load should succeed");
            assert_eq!(persisted_entities.len(), 1);
            assert_eq!(persisted_entities[0].uuid, *pig_uuid.as_bytes());
            assert_eq!(persisted_entities[0].pos, moved_pig_pos.to_array());

            shutdown_server(&server, &save_root).await;
        });
    });
}

#[test]
fn stale_live_player_save_cannot_overwrite_newer_disconnect_save() {
    let world_fixture = fresh_test_world_in_domain("survival", "save-all-seq");
    let world = &world_fixture.world;
    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime should build");
    runtime.block_on(async {
        let server = test_server(Arc::clone(world), PermissionSubjectIndex::new())
            .await
            .expect("test server should initialize");

        let TestConnectionHandles { connection, .. } = test_connection();
        let player = test_player_with_connection(
            &server,
            Arc::clone(world),
            "DupeCheck",
            next_entity_id(),
            connection,
        );
        let uuid = player.gameprofile.id();
        player
            .inventory
            .lock()
            .set_item(0, ItemStack::with_count(&vanilla_items::DIAMOND, 10));

        let live_data = PersistentPlayerData::from_player(&player);
        let live_ticket = server.player_data_storage.reserve_player_save(uuid);

        // Player drops diamonds and disconnects before the live save writes.
        player.inventory.lock().set_item(0, ItemStack::empty());
        let disconnect_data = PersistentPlayerData::from_player(&player);
        let disconnect_ticket = server.player_data_storage.reserve_player_save(uuid);

        assert!(
            server
                .player_data_storage
                .save_domain_and_global_if_current(
                    world.domain(),
                    disconnect_ticket,
                    &disconnect_data
                )
                .await
                .expect("disconnect save should succeed"),
            "newer disconnect save should write"
        );
        assert!(
            !server
                .player_data_storage
                .save_domain_and_global_if_current(world.domain(), live_ticket, &live_data)
                .await
                .expect("stale live save check should succeed"),
            "stale live snapshot must be skipped instead of overwriting disconnect save"
        );

        let stored = server
            .player_data_storage
            .load_domain(world.domain(), uuid)
            .await
            .expect("load should succeed")
            .expect("player data should exist");
        assert!(
            stored.inventory.is_empty(),
            "stored inventory must reflect the newer disconnect snapshot"
        );

        server.cancel_token.cancel();
    });
}

/// A save that first has to load an entity column must not capture anything before the load
/// finishes, or an item picked up in between is saved both on the ground and in the inventory.
#[test]
fn item_picked_up_while_save_all_loads_columns_is_saved_once() {
    const ITEM_COUNT: i32 = 5;
    with_server_runtime(|runtime| {
        runtime.block_on(async {
            let save_root = test_storage_root("save-all-pickup");
            let server = Arc::new(
                offline_server(runtime, &save_root, UNROUTABLE_SERVICES)
                    .await
                    .expect("an offline server should start"),
            );
            let world = Arc::clone(
                server
                    .worlds
                    .server_default_world()
                    .expect("server should have a default world"),
            );
            let item_chunk = ChunkPos::new(UNLOADED_CHUNK_COORD, UNLOADED_CHUNK_COORD);
            let _holder = insert_ready_full_chunk(&world, item_chunk);
            for _ in 0..5_000 {
                world.process_pending_entity_loads();
                if world.entity_manager().is_chunk_loaded(item_chunk) {
                    break;
                }
                sleep(Duration::from_millis(1)).await;
            }
            assert!(world.entity_manager().is_chunk_loaded(item_chunk));

            let column_center = |pos: ChunkPos| {
                DVec3::new(
                    f64::from(pos.middle_block_x()),
                    64.0,
                    f64::from(pos.middle_block_z()),
                )
            };
            let diamonds = ItemStack::with_count(&vanilla_items::DIAMOND, ITEM_COUNT);
            let item = world
                .spawn_item(column_center(item_chunk), diamonds.clone())
                .expect("item should spawn");
            // This column was never loaded, so the save must read it before it can capture.
            let unread_chunk = ChunkPos::new(UNLOADED_CHUNK_COORD + 4, UNLOADED_CHUNK_COORD);
            let pig: SharedEntity = PigEntity::new(
                &vanilla_entities::PIG,
                next_entity_id(),
                column_center(unread_chunk),
                Arc::downgrade(&world),
            );
            world.try_add_entity(pig).expect("pig should register");

            let TestConnectionHandles { connection, .. } = test_connection();
            let player = test_player_with_connection(
                &server,
                Arc::clone(&world),
                "PickupTester",
                next_entity_id(),
                connection,
            );
            assert!(server.online_players.insert(Arc::clone(&player)));
            assert!(world.add_player(Arc::clone(&player), ResetReason::InitialJoin));

            let mut pending = PendingCommandExecutionQueue::<CommandSource>::new();
            server
                .submit_command(CommandSender::Console, "save-all".to_owned(), None)
                .expect("console command should submit");
            server.tick_command_requests(&mut pending);
            // Wait until the save is loading the unread column.
            tick_commands_until(&server, &mut pending, |_| {
                world.entity_manager().is_chunk_pending(unread_chunk)
            })
            .await;

            item.set_removed(RemovalReason::Discarded);
            player.inventory.lock().set_item(0, diamonds);

            tick_commands_until(&server, &mut pending, |pending| pending.len() == 0).await;

            let saved_player = server
                .player_data_storage
                .load_domain(world.domain(), player.gameprofile.id())
                .await
                .expect("player data load should succeed")
                .expect("player data should be saved");
            assert_eq!(saved_player.inventory.len(), 1);
            let ground = world
                .entity_store
                .load_column(item_chunk)
                .await
                .expect("item column should load");
            assert!(
                ground.is_empty(),
                "the picked up item must not be saved twice"
            );
            let unread = world
                .entity_store
                .load_column(unread_chunk)
                .await
                .expect("pig column should load");
            assert_eq!(unread.len(), 1);

            shutdown_server(&server, &save_root).await;
        });
    });
}

/// Chunks must be captured with the players, or an item put into a container while the save is
/// still writing is saved both in the inventory and in the container.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one end-to-end scenario from setup to reading back both saved copies"
)]
fn item_put_in_container_while_save_all_writes_is_saved_once() {
    const ITEM_COUNT: i32 = 5;
    with_server_runtime(|runtime| {
        runtime.block_on(async {
            let save_root = test_storage_root("save-all-container");
            let server = Arc::new(
                offline_server(runtime, &save_root, UNROUTABLE_SERVICES)
                    .await
                    .expect("an offline server should start"),
            );
            let world = Arc::clone(
                server
                    .worlds
                    .server_default_world()
                    .expect("server should have a default world"),
            );
            let chunk_pos = ChunkPos::new(UNLOADED_CHUNK_COORD, UNLOADED_CHUNK_COORD);
            let holder = insert_ready_full_chunk(&world, chunk_pos);
            for _ in 0..5_000 {
                world.process_pending_entity_loads();
                if world.entity_manager().is_chunk_loaded(chunk_pos) {
                    break;
                }
                sleep(Duration::from_millis(1)).await;
            }
            assert!(world.entity_manager().is_chunk_loaded(chunk_pos));
            let barrel_pos =
                BlockPos::new(chunk_pos.middle_block_x(), 64, chunk_pos.middle_block_z());
            assert!(world.set_block(
                barrel_pos,
                vanilla_blocks::BARREL.default_state(),
                UpdateFlags::UPDATE_NONE,
            ));

            let TestConnectionHandles { connection, .. } = test_connection();
            let player = test_player_with_connection(
                &server,
                Arc::clone(&world),
                "ContainerTester",
                next_entity_id(),
                connection,
            );
            let diamonds = ItemStack::with_count(&vanilla_items::DIAMOND, ITEM_COUNT);
            player.inventory.lock().set_item(0, diamonds.clone());
            assert!(server.online_players.insert(Arc::clone(&player)));
            assert!(world.add_player(Arc::clone(&player), ResetReason::InitialJoin));

            let mut pending = PendingCommandExecutionQueue::<CommandSource>::new();
            server
                .submit_command(CommandSender::Console, "save-all".to_owned(), None)
                .expect("console command should submit");
            server.tick_command_requests(&mut pending);
            // The save holds the save lock from capture until everything is written.
            tick_commands_until(&server, &mut pending, |_| {
                server.try_begin_live_save().is_none()
            })
            .await;

            player.inventory.lock().set_item(0, ItemStack::empty());
            let barrel = world.get_block_entity(barrel_pos).expect("barrel");
            let container = barrel.container_ref().expect("barrel inventory");
            assert!(
                ContainerLockGuard::lock_all(&[&container])
                    .expect("ready inventory")
                    .set_item(container.container_id(), 0, diamonds)
            );
            barrel.set_changed();

            tick_commands_until(&server, &mut pending, |pending| pending.len() == 0).await;

            let saved_player = server
                .player_data_storage
                .load_domain(world.domain(), player.gameprofile.id())
                .await
                .expect("player data load should succeed")
                .expect("player data should be saved");
            assert_eq!(saved_player.inventory.len(), 1);
            let storage = &world.chunk_map.storage;
            assert!(
                storage
                    .acquire_chunk_sync(chunk_pos)
                    .expect("region should open"),
                "chunk should be saved"
            );
            let loaded = storage
                .load_chunk_sync(
                    chunk_pos,
                    world.get_min_y(),
                    world.get_height(),
                    Arc::downgrade(&world),
                )
                .expect("chunk should load")
                .expect("saved chunk should be readable");
            let saved_container = loaded
                .chunk
                .get_block_entity(barrel_pos)
                .expect("saved barrel")
                .container_ref()
                .expect("saved barrel inventory");
            assert!(
                ContainerLockGuard::lock_all(&[&saved_container])
                    .expect("ready inventory")
                    .get(saved_container.container_id())
                    .expect("saved barrel container")
                    .is_empty(),
                "the item must not be saved twice"
            );
            assert!(
                holder
                    .try_chunk(ChunkStatus::Full)
                    .expect("full chunk")
                    .is_dirty(),
                "the later change must wait for the next save"
            );

            shutdown_server(&server, &save_root).await;
        });
    });
}
