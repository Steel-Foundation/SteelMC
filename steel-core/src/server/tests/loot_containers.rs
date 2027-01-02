use std::sync::Arc;

use tokio::runtime::Builder;

use steel_registry::{
    blocks::block_state_ext::BlockStateExt,
    data_components::vanilla_components::SeededContainerLoot, vanilla_blocks, vanilla_items,
};
use steel_utils::{BlockPos, ChunkPos, Downcast as _, Identifier, WorldAabb, types::UpdateFlags};

use super::{
    CommandSender, CommandSource, run_command, test_connection, test_player_with_connection,
    test_server,
};
use crate::{
    bootstrap::init_globals,
    entity::{EntityMethods as _, entities::ItemEntity},
    inventory::lock::ContainerLockGuard,
    permission::PermissionSubjectIndex,
    player::ResetReason,
    test_support::{fresh_test_world, insert_ready_full_chunk, use_block},
};

const POS: BlockPos = BlockPos::new(8, 64, 8);

#[test]
fn setblock_destroy_preserves_chest_name_and_drops_contents_separately() {
    use text_components::TextComponent;

    use steel_registry::data_components::vanilla_components::{CONTAINER, CUSTOM_NAME};

    init_globals();
    let fixture = fresh_test_world("setblock_destroy_named_chest");
    Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(async {
            let world = &fixture.world;
            let server = test_server(Arc::clone(world), PermissionSubjectIndex::new())
                .await
                .expect("server");
            insert_ready_full_chunk(world, ChunkPos::from_block_pos(POS));
            let source = CommandSource::new(CommandSender::Console, Arc::clone(&server));
            run_command(
                &server,
                source.clone(),
                r#"setblock 8 64 8 minecraft:chest{CustomName:"Treasure",Items:[{Slot:0b,id:"minecraft:diamond",count:2}]}"#,
            );
            run_command(&server, source, "setblock 8 64 8 minecraft:stone destroy");
            assert_eq!(world.get_block_state(POS).get_block(), &vanilla_blocks::STONE);
            assert!(world.get_block_entity(POS).is_none());

            let bounds = WorldAabb::new(0.0, 60.0, 0.0, 16.0, 70.0, 16.0);
            let drops = world.get_entities_in_aabb_matching(&bounds, |entity| {
                entity.downcast_ref::<ItemEntity>().is_some()
            });
            let mut chests = 0;
            let mut diamonds = 0;
            for drop in drops {
                let item = drop.downcast_ref::<ItemEntity>().expect("item drop").item();
                if item.is(&vanilla_items::CHEST) {
                    assert_eq!(item.get(CUSTOM_NAME), Some(&TextComponent::plain("Treasure")));
                    assert!(item.get(CONTAINER).is_none_or(|contents| contents.items().is_empty()));
                    chests += item.count();
                } else if item.is(&vanilla_items::DIAMOND) {
                    diamonds += item.count();
                }
            }
            assert_eq!((chests, diamonds), (1, 2));
        });
}

#[test]
fn setblock_destroy_drops_the_contents_of_an_unopened_container() {
    init_globals();
    let fixture = fresh_test_world("loot_container_removal");
    Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(async {
            let world = &fixture.world;
            let server = test_server(Arc::clone(world), PermissionSubjectIndex::new())
                .await
                .expect("server");
            insert_ready_full_chunk(world, ChunkPos::from_block_pos(POS));
            assert!(world.set_block(
                POS,
                vanilla_blocks::BARREL.default_state(),
                UpdateFlags::UPDATE_NONE
            ));
            let owner = world.get_block_entity(POS).expect("barrel");
            owner
                .as_randomizable_container()
                .expect("loot")
                .set_loot_table(Some(SeededContainerLoot::new(
                    Identifier::vanilla_static("chests/spawn_bonus_chest"),
                    0,
                )));
            let source = CommandSource::new(CommandSender::Console, Arc::clone(&server));
            run_command(&server, source, "setblock 8 64 8 minecraft:stone destroy");

            let bounds = WorldAabb::new(0.0, 60.0, 0.0, 16.0, 70.0, 16.0);
            let contents = world.get_entities_in_aabb_matching(&bounds, |entity| {
                entity
                    .downcast_ref::<ItemEntity>()
                    .is_some_and(|item| !item.item().is(&vanilla_items::BARREL))
            });
            assert!(!contents.is_empty());
        });
}

#[test]
fn opening_a_loot_barrel_shows_its_generated_contents() {
    init_globals();
    let fixture = fresh_test_world("loot_container_open");
    Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(async {
            let world = &fixture.world;
            let server = test_server(Arc::clone(world), PermissionSubjectIndex::new())
                .await
                .expect("server");
            insert_ready_full_chunk(world, ChunkPos::from_block_pos(POS));
            assert!(world.set_block(
                POS,
                vanilla_blocks::BARREL.default_state(),
                UpdateFlags::UPDATE_NONE
            ));
            let player = test_player_with_connection(
                &server,
                Arc::clone(world),
                "LootOpener",
                1,
                test_connection().connection,
            );
            player.set_client_loaded(true);
            player
                .try_set_position(POS.get_center())
                .expect("player position");
            assert!(world.add_player(Arc::clone(&player), ResetReason::InitialJoin));
            let owner = world.get_block_entity(POS).expect("barrel");
            let loot = owner.as_randomizable_container().expect("loot");
            loot.set_loot_table(Some(SeededContainerLoot::new(
                Identifier::vanilla_static("chests/spawn_bonus_chest"),
                0,
            )));
            use_block(world, POS, &player);
            assert!(player.has_container_open());
            assert!(loot.loot_table().is_none());
            let container = owner.container_ref().expect("inventory");
            let guard = ContainerLockGuard::lock_all(&[&container]).expect("ready inventory");
            assert!(
                !guard
                    .get(container.container_id())
                    .expect("container")
                    .is_empty()
            );
        });
}
