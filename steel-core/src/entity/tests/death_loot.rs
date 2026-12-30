use std::pin::pin;
use std::task::{Context, Poll, Waker};

use super::*;
use crate::entity::entities::EndermanEntity;
use crate::entity::entities::ItemEntity;
use crate::entity::entities::PigEntity;
use crate::entity::next_entity_id;
use crate::player::{Player, ResetReason};
use crate::test_support::{
    TestEntity, TestPlayerBuilder, TestWorld, dropped_items, enchanted_item, with_enchantment,
};

const LOOT_POSITION: DVec3 = DVec3::new(8.5, 64.0, 8.5);

fn death_loot_world(key: &'static str) -> TestWorld {
    init_vanilla_registry();
    init_behaviors();
    let world_fixture = fresh_test_world(key);
    insert_ready_full_chunk(
        &world_fixture.world,
        ChunkPos::from_entity_pos(LOOT_POSITION),
    );
    world_fixture
}

fn player_holding(world: &Arc<World>, weapon: ItemStack) -> Arc<Player> {
    let player =
        TestPlayerBuilder::new(Arc::clone(world), "PigKiller".to_owned(), next_entity_id()).build();
    player
        .inventory
        .lock()
        .set_item_in_hand(InteractionHand::MainHand, weapon);
    assert!(world.add_player(Arc::clone(&player), ResetReason::InitialJoin));
    player
}

fn kill_pig(world: &Arc<World>, loot_seed: i64, source: &DamageSource) {
    let pig = PigEntity::new(
        &vanilla_entities::PIG,
        next_entity_id(),
        LOOT_POSITION,
        Arc::downgrade(world),
    );
    pig.mob().set_death_loot_table_seed(loot_seed);
    world
        .try_add_entity(Arc::clone(&pig) as SharedEntity)
        .expect("pig should attach to the loaded chunk");
    pig.living().die(source);
}

fn dropped_item_stacks(world: &World) -> Vec<ItemStack> {
    dropped_items(world, LOOT_POSITION)
        .iter()
        .filter_map(|entity| entity.downcast_ref::<ItemEntity>().map(ItemEntity::item))
        .collect()
}

#[test]
fn melee_kill_with_fire_aspect_drops_cooked_porkchop() {
    let world_fixture = death_loot_world("death_loot_melee_fire_aspect");
    let world = &world_fixture.world;
    let player = player_holding(
        world,
        enchanted_item(
            &vanilla_items::DIAMOND_SWORD,
            Identifier::vanilla_static("fire_aspect"),
            1,
        ),
    );
    let source = DamageSource::environment(&vanilla_damage_types::PLAYER_ATTACK)
        .with_causing_entity(Arc::clone(&player) as SharedEntity)
        .with_direct_entity(player as SharedEntity);

    kill_pig(world, 1, &source);

    let drops = dropped_item_stacks(world);
    assert_eq!(drops.len(), 1);
    assert!(drops[0].is(&vanilla_items::COOKED_PORKCHOP));
}

#[test]
fn arrow_kill_smelts_by_direct_attacker_and_loots_by_attacker() {
    const KILLS: i64 = 20;

    let world_fixture = death_loot_world("death_loot_arrow_attackers");
    let world = &world_fixture.world;
    let weapon = with_enchantment(
        enchanted_item(
            &vanilla_items::DIAMOND_SWORD,
            Identifier::vanilla_static("fire_aspect"),
            1,
        ),
        Identifier::vanilla_static("looting"),
        3,
    );
    let player = player_holding(world, weapon);
    let arrow = TestEntity::shared(
        next_entity_id(),
        LOOT_POSITION,
        Arc::downgrade(world),
        &vanilla_entities::ARROW,
    );
    world
        .try_add_entity(Arc::clone(&arrow))
        .expect("arrow should attach to the loaded chunk");
    let source = DamageSource::environment(&vanilla_damage_types::ARROW)
        .with_causing_entity(player as SharedEntity)
        .with_direct_entity(arrow);

    for loot_seed in 1..=KILLS {
        kill_pig(world, loot_seed, &source);
    }

    let drops = dropped_item_stacks(world);
    assert_eq!(drops.len(), KILLS as usize);
    assert!(drops.iter().all(|drop| drop.is(&vanilla_items::PORKCHOP)));
    assert!(drops.iter().any(|drop| drop.count > 3));
}

#[test]
fn enderman_drops_carried_grass_while_world_loot_random_is_reserved() {
    let world_fixture = death_loot_world("enderman_drop_with_reserved_world_random");
    let world = &world_fixture.world;
    let enderman = EndermanEntity::new(
        &vanilla_entities::ENDERMAN,
        next_entity_id(),
        LOOT_POSITION,
        Arc::downgrade(world),
    );
    enderman.set_carried_block(Some(vanilla_blocks::GRASS_BLOCK.default_state()));
    world
        .try_add_entity(Arc::clone(&enderman) as SharedEntity)
        .expect("enderman should attach to the loaded chunk");

    let mut request = pin!(world.request_loot_random(None, 0));
    let Poll::Ready(result) = request
        .as_mut()
        .poll(&mut Context::from_waker(Waker::noop()))
    else {
        panic!("the world loot stream should be available before the enderman dies");
    };
    let reservation = result.expect("world loot stream reservation");
    enderman
        .living()
        .die(&DamageSource::environment(&vanilla_damage_types::GENERIC));
    drop(reservation);

    let drops = dropped_item_stacks(world);
    assert!(
        drops
            .iter()
            .any(|drop| drop.is(&vanilla_items::GRASS_BLOCK))
    );
}
