use std::{
    future::{Future, pending, poll_fn},
    pin::pin,
    slice,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Context, Poll, Waker},
};

use tokio::task::JoinSet;
use tokio::{runtime::Builder, sync::oneshot};

use steel_registry::{
    data_components::vanilla_components::SeededContainerLoot, item_stack::ItemStack,
    vanilla_blocks, vanilla_items,
};
use steel_utils::{BlockPos, ChunkPos, types::UpdateFlags};

use super::{test_connection, test_player_with_connection, test_server};
use crate::{
    bootstrap::init_globals,
    loot::*,
    permission::PermissionSubjectIndex,
    test_support::{fresh_test_world, insert_ready_full_chunk},
};
use crate::{
    inventory::container::Container,
    player::{ResetReason, connection::NetworkConnection},
};

#[test]
fn save_waits_for_delivery_and_prevents_later_loot_from_crossing_the_snapshot() {
    let fixture = fresh_test_world("loot_save_barrier");
    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let world = &fixture.world;
        let server = test_server(Arc::clone(world), PermissionSubjectIndex::new())
            .await
            .expect("server");
        let delivered = Arc::new(AtomicUsize::new(0));
        let (release, wait) = oneshot::channel();
        let delivery = Arc::clone(&delivered);
        let first = world
            .run_loot(
                Box::pin(async move {
                    wait.await.map_err(|_| OperationError::Cancelled)?;
                    Ok(7)
                }),
                move |result| {
                    delivery.store(result?, Ordering::Release);
                    Ok(())
                },
            )
            .expect("first loot operation");
        assert!(first.poll_result().is_pending());

        let lifecycle = Arc::clone(&world.loot_lifecycle.read());
        let mut barrier = pin!(lifecycle.save_barrier());
        let mut task = Context::from_waker(Waker::noop());
        assert!(barrier.as_mut().poll(&mut task).is_pending());
        let delivery = Arc::clone(&delivered);
        let later = world
            .run_loot(Box::pin(async { Ok(11) }), move |result| {
                delivery.store(result?, Ordering::Release);
                Ok(())
            })
            .expect("later loot operation");
        assert!(later.poll_result().is_pending());
        release.send(()).expect("release pending work");
        server.tick_jobs(1, false);
        assert!(matches!(first.poll_result(), Poll::Ready(Ok(()))));
        let Poll::Ready(snapshot_guard) = barrier.as_mut().poll(&mut task) else {
            panic!("save should proceed after delivery");
        };
        assert_eq!(delivered.load(Ordering::Acquire), 7);
        server.tick_jobs(2, false);
        assert!(later.poll_result().is_pending());
        drop(snapshot_guard);
        server.tick_jobs(3, false);
        assert!(matches!(later.poll_result(), Poll::Ready(Ok(()))));
        assert_eq!(delivered.load(Ordering::Acquire), 11);
    });
}

#[test]
fn cancelling_a_queued_operation_releases_random_ownership_and_save_admission() {
    let fixture = fresh_test_world("loot_cancel_ownership");
    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let world = &fixture.world;
        let server = test_server(Arc::clone(world), PermissionSubjectIndex::new())
            .await
            .expect("server");
        let request_world = Arc::clone(world);
        let completion = world
            .run_loot(
                Box::pin(async move {
                    let _random = request_world.request_loot_random(None, 0).await?;
                    pending::<OperationResult<()>>().await
                }),
                |result| result,
            )
            .expect("retained operation");
        let mut next = pin!(world.request_loot_random(None, 0));
        let mut task = Context::from_waker(Waker::noop());
        assert!(next.as_mut().poll(&mut task).is_pending());
        server.jobs.cancel_all();
        assert!(matches!(
            completion.poll_result(),
            Poll::Ready(Err(OperationError::Cancelled))
        ));
        assert!(matches!(next.as_mut().poll(&mut task), Poll::Ready(Ok(_))));
        assert!(world.loot_lifecycle.read().try_save_barrier().is_some());
    });
}

#[test]
fn disconnect_saves_player_while_container_loot_is_pending() {
    init_globals();
    let fixture = fresh_test_world("loot_disconnect_snapshot");
    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let world = &fixture.world;
        let server = test_server(Arc::clone(world), PermissionSubjectIndex::new())
            .await
            .expect("server");
        let player = test_player_with_connection(
            &server,
            Arc::clone(world),
            "LootPlayer",
            1,
            test_connection().connection,
        );
        assert!(server.online_players.insert(Arc::clone(&player)));
        assert!(world.add_player(Arc::clone(&player), ResetReason::InitialJoin));
        player
            .inventory
            .lock()
            .set_item(0, ItemStack::with_count(&vanilla_items::DIAMOND, 7));

        let pos = BlockPos::new(8, 64, 8);
        insert_ready_full_chunk(world, ChunkPos::from_block_pos(pos));
        assert!(world.set_block(
            pos,
            vanilla_blocks::BARREL.default_state(),
            UpdateFlags::UPDATE_NONE,
        ));
        let owner = world.get_block_entity(pos).expect("barrel");
        let loot = owner.as_randomizable_container().expect("loot capability");
        let table = &vanilla_loot_tables::CHESTS_SPAWN_BONUS_CHEST;
        let reservation = world
            .request_loot_random(Some(table), 0)
            .await
            .expect("reserve loot stream");
        loot.set_loot_table(Some(SeededContainerLoot::new(table.key.clone(), 0)));
        let Err(OperationError::Pending(completion)) = loot.unpack_loot_table(Some(&player)) else {
            panic!("container loot should wait for the stream");
        };

        player.connection.close();
        let mut disconnect_tasks = JoinSet::new();
        server.start_player_disconnect_saves(&mut disconnect_tasks);
        assert!(!world.contains_player(&player));
        while let Some(result) = disconnect_tasks.join_next().await {
            result.expect("player save");
        }
        let saved = server
            .player_data_storage
            .load_domain(world.domain(), player.gameprofile.id())
            .await
            .expect("load data")
            .expect("saved player");
        let item = saved
            .inventory
            .iter()
            .find(|slot| slot.slot == 0)
            .expect("saved inventory slot");
        assert!(item.item.is(&vanilla_items::DIAMOND));
        assert_eq!(item.item.count(), 7);
        assert!(completion.poll_result().is_pending());

        drop(reservation);
        server.tick_jobs(1, false);
        assert!(matches!(completion.poll_result(), Poll::Ready(Ok(()))));
        assert!(loot.loot_table().is_none());
    });
}

#[test]
fn pending_loot_menu_stays_closed_after_dimension_round_trip() {
    use glam::DVec3;

    use steel_protocol::packets::game::RelativeMovement;
    use steel_registry::vanilla_dimension_types;
    use steel_utils::{Identifier, types::Difficulty};

    use super::{ResolvedDomainConfig, test_player, test_server_with_worlds};
    use crate::{
        entity::Entity,
        level_data::GameTimeSource,
        portal::{TeleportPostTransition, TeleportTransition},
        test_support::{create_test_world_with_time_source, fresh_test_world_in_domain, use_block},
    };

    init_globals();
    let overworld_fixture = fresh_test_world_in_domain("loot_menu", "overworld");
    let overworld = &overworld_fixture.world;
    let nether_fixture = create_test_world_with_time_source(
        Identifier::new_static("loot_menu", "the_nether"),
        Difficulty::Normal,
        &vanilla_dimension_types::THE_NETHER,
        GameTimeSource::Derived(Arc::clone(&overworld.game_time)),
    );
    let nether = &nether_fixture.world;
    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let domain = ResolvedDomainConfig {
            name: overworld.domain().to_owned(),
            default_world: overworld.key.clone(),
            worlds: vec![overworld.key.clone(), nether.key.clone()],
        };
        let server = test_server_with_worlds(
            domain.name.clone(),
            slice::from_ref(&domain),
            &[Arc::clone(overworld), Arc::clone(nether)],
            PermissionSubjectIndex::new(),
        )
        .await
        .expect("server");
        let pos = BlockPos::new(8, 64, 8);
        let position = pos.above().get_bottom_center();
        let player = test_player(&server, Arc::clone(overworld));
        player.base().set_position_local(position);
        insert_ready_full_chunk(overworld, ChunkPos::from_block_pos(pos));
        assert!(server.online_players.insert(Arc::clone(&player)));
        assert!(overworld.add_player(Arc::clone(&player), ResetReason::InitialJoin));
        player.set_client_loaded(true);
        assert!(overworld.set_block(
            pos,
            vanilla_blocks::CHEST.default_state(),
            UpdateFlags::UPDATE_NONE,
        ));
        let owner = overworld.get_block_entity(pos).expect("chest");
        let loot = owner.as_randomizable_container().expect("loot capability");
        let table = &vanilla_loot_tables::CHESTS_SPAWN_BONUS_CHEST;
        let reservation = overworld
            .request_loot_random(Some(table), 0)
            .await
            .expect("reserve loot stream");
        loot.set_loot_table(Some(SeededContainerLoot::new(table.key.clone(), 0)));
        use_block(overworld, pos, &player);
        let Err(OperationError::Pending(completion)) = loot.unpack_loot_table(Some(&player)) else {
            panic!("chest loot should wait for the stream");
        };
        assert!(!player.has_container_open());

        for target in [nether, overworld] {
            assert!(player.change_world_within_domain(&TeleportTransition {
                target_world: Arc::clone(target),
                position,
                rotation: (0.0, 0.0),
                velocity: DVec3::ZERO,
                relatives: RelativeMovement::NONE,
                portal_cooldown: 0,
                as_passenger: false,
                post_transition: TeleportPostTransition::do_nothing(),
            }));
        }
        player.set_client_loaded(true);
        drop(reservation);
        server.tick_jobs(1, false);

        assert!(matches!(completion.poll_result(), Poll::Ready(Ok(()))));
        assert!(
            !player.has_container_open(),
            "the old chest request reopened"
        );
        use_block(overworld, pos, &player);
        assert!(player.has_container_open());
    });
}

#[test]
fn shutdown_finishes_required_loot_before_saving_player_inventory() {
    let fixture = fresh_test_world("loot_shutdown_snapshot");
    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let world = &fixture.world;
        let server = test_server(Arc::clone(world), PermissionSubjectIndex::new())
            .await
            .expect("server");
        let player = test_player_with_connection(
            &server,
            Arc::clone(world),
            "LootPlayer",
            1,
            test_connection().connection,
        );
        assert!(server.online_players.insert(Arc::clone(&player)));
        assert!(world.add_player(Arc::clone(&player), ResetReason::InitialJoin));
        let recipient = Arc::clone(&player);
        let mut first = true;
        let completion = world
            .run_loot(
                Box::pin(poll_fn(move |_| {
                    if first {
                        first = false;
                        return Poll::Pending;
                    }
                    Poll::Ready(Ok(ItemStack::with_count(&vanilla_items::DIAMOND, 9)))
                })),
                move |result| {
                    recipient.inventory.lock().set_item(0, result?);
                    Ok(())
                },
            )
            .expect("pending delivery");
        assert!(completion.poll_result().is_pending());
        server.save_and_shutdown().await;
        assert!(matches!(completion.poll_result(), Poll::Ready(Ok(()))));
        let saved = server
            .player_data_storage
            .load_domain(world.domain(), player.gameprofile.id())
            .await
            .expect("load data")
            .expect("saved player");
        let item = saved
            .inventory
            .iter()
            .find(|slot| slot.slot == 0)
            .expect("delivered slot");
        assert!(item.item.is(&vanilla_items::DIAMOND));
        assert_eq!(item.item.count(), 9);
    });
}
