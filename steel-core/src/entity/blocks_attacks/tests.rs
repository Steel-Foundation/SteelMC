use std::sync::Arc;

use glam::DVec3;

use steel_registry::item_stack::ItemStack;
use steel_registry::{
    init_vanilla_registry, vanilla_damage_types, vanilla_entities, vanilla_items,
};
use steel_utils::ChunkPos;
use steel_utils::types::InteractionHand;

use crate::behavior::init_behaviors;
use crate::entity::SharedEntity;
use crate::entity::damage::DamageSource;
use crate::entity::entities::SnowballEntity;
use crate::entity::prelude::*;
use crate::player::Player;
use crate::test_support::{TestPlayerBuilder, fresh_test_world, insert_ready_full_chunk};
use crate::world::World;

/// Shield block delay is 0.25 seconds.
const SHIELD_BLOCK_DELAY_TICKS: usize = 5;

fn player_at(world: &Arc<World>, id: i32, position: DVec3, yaw: f32) -> Arc<Player> {
    let player = TestPlayerBuilder::new(Arc::clone(world), format!("Player{id}"), id).build();
    player.set_client_loaded(true);
    player.snap_to(position, yaw, 0.0);
    player.set_y_head_rot(yaw);
    player
}

/// Defender facing +Z at the origin, raising a shield in its off hand.
fn raise_shield(world: &Arc<World>) -> Arc<Player> {
    let defender = player_at(world, 1, DVec3::new(0.5, 64.0, 0.5), 0.0);
    defender
        .inventory
        .lock()
        .set_offhand_item(ItemStack::new(&vanilla_items::SHIELD));
    defender.living().start_using_item(InteractionHand::OffHand);
    defender
}

fn wait_for_block_delay(player: &Player) {
    for _ in 0..SHIELD_BLOCK_DELAY_TICKS {
        player.living().living_base().decrement_use_item_remaining();
    }
}

fn melee(attacker: &Arc<Player>) -> DamageSource {
    let attacker: SharedEntity = Arc::<Player>::clone(attacker);
    DamageSource::direct(&vanilla_damage_types::PLAYER_ATTACK, attacker)
}

fn offhand(player: &Player) -> ItemStack {
    player
        .inventory
        .lock()
        .get_item_in_hand(InteractionHand::OffHand)
        .clone()
}

#[test]
fn shield_blocks_frontal_hits_only_after_block_delay() {
    init_vanilla_registry();
    init_behaviors();
    let fixture = fresh_test_world("shield_blocks_frontal_hits_only_after_block_delay");
    let world = &fixture.world;
    insert_ready_full_chunk(world, ChunkPos::new(0, 0));
    let defender = raise_shield(world);
    let front = player_at(world, 2, DVec3::new(0.5, 64.0, 2.5), 180.0);

    defender
        .living()
        .living_base()
        .decrement_use_item_remaining();
    assert!(!defender.living().is_blocking());
    wait_for_block_delay(&defender);
    assert!(defender.living().is_blocking());

    assert!(!defender.hurt(world, &melee(&front), 4.0));
    assert_eq!(defender.living().health(), 20.0);
    // Item damage function: floor(1 + 1 * 4).
    assert_eq!(offhand(&defender).get_damage_value(), 5);
    assert!(defender.living().is_using_item());
}

#[test]
fn shield_that_breaks_cannot_block_a_second_hit_in_the_same_tick() {
    init_vanilla_registry();
    init_behaviors();
    let fixture = fresh_test_world("broken_shield_cannot_block_again");
    let world = &fixture.world;
    insert_ready_full_chunk(world, ChunkPos::new(0, 0));
    let defender = raise_shield(world);
    let front = player_at(world, 2, DVec3::new(0.5, 64.0, 2.5), 180.0);
    let mut shield = ItemStack::new(&vanilla_items::SHIELD);
    shield.set_damage_value(shield.get_max_damage() - 1);
    defender.inventory.lock().set_offhand_item(shield);
    defender.living().updating_using_item();
    wait_for_block_delay(&defender);

    assert!(!defender.hurt(world, &melee(&front), 4.0));
    assert!(offhand(&defender).is_empty());
    assert!(!defender.living().is_blocking());
    assert!(defender.hurt(world, &melee(&front), 4.0));
    assert_eq!(defender.living().health(), 16.0);
}

#[test]
fn shield_does_not_block_hits_from_behind() {
    init_vanilla_registry();
    init_behaviors();
    let fixture = fresh_test_world("shield_does_not_block_hits_from_behind");
    let world = &fixture.world;
    insert_ready_full_chunk(world, ChunkPos::new(0, 0));
    let defender = raise_shield(world);
    let behind = player_at(world, 2, DVec3::new(0.5, 64.0, -1.5), 0.0);
    wait_for_block_delay(&defender);

    assert!(defender.hurt(world, &melee(&behind), 4.0));
    assert_eq!(defender.living().health(), 16.0);
    assert_eq!(offhand(&defender).get_damage_value(), 0);
}

#[test]
fn axe_hit_disables_raised_shield() {
    init_vanilla_registry();
    init_behaviors();
    let fixture = fresh_test_world("axe_hit_disables_raised_shield");
    let world = &fixture.world;
    insert_ready_full_chunk(world, ChunkPos::new(0, 0));
    let defender = raise_shield(world);
    let front = player_at(world, 2, DVec3::new(0.5, 64.0, 2.5), 180.0);
    front
        .inventory
        .lock()
        .set_selected_item(ItemStack::new(&vanilla_items::IRON_AXE));
    wait_for_block_delay(&defender);

    assert!(!defender.hurt(world, &melee(&front), 4.0));

    assert!(!defender.living().is_using_item());
    assert!(defender.is_item_on_cooldown(&offhand(&defender)));
}

#[test]
fn harmless_snowball_pushes_a_player_unless_blocked() {
    init_vanilla_registry();
    init_behaviors();
    let fixture = fresh_test_world("harmless_snowball_pushes_a_player_unless_blocked");
    let world = &fixture.world;
    insert_ready_full_chunk(world, ChunkPos::new(0, 0));
    let defender = raise_shield(world);
    let snowball = SnowballEntity::new(
        &vanilla_entities::SNOWBALL,
        2,
        DVec3::new(0.5, 65.0, 2.5),
        Arc::downgrade(world),
    );
    snowball.set_velocity(DVec3::NEG_Z);
    let source = DamageSource::direct(&vanilla_damage_types::THROWN, snowball);

    wait_for_block_delay(&defender);
    assert!(!defender.hurt(world, &source, 0.0));
    assert_eq!(defender.velocity(), DVec3::ZERO);

    let unprotected = player_at(world, 3, DVec3::new(0.5, 64.0, 0.5), 0.0);
    assert!(unprotected.hurt(world, &source, 0.0));
    assert!(unprotected.velocity().z < 0.0);
    assert_eq!(unprotected.living().health(), 20.0);
}
