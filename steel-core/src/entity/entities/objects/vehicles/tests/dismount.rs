//! Vanilla `AbstractMinecart.getDismountLocationForPassenger` and
//! `LivingEntity.dismountVehicle` parity.

use std::sync::Arc;

use glam::DVec3;
use steel_registry::{vanilla_blocks, vanilla_entities};
use steel_utils::types::UpdateFlags;
use steel_utils::{BlockPos, ChunkPos};

use crate::entity::dismount_helper::offsets_for_direction;
use crate::entity::entities::PigEntity;
use crate::entity::entities::objects::vehicles::test_support::{
    assert_vec_close, spawned_minecart, test_world,
};
use crate::entity::start_riding_entities;
use crate::entity::{EntityEventSource as _, SharedEntity, next_entity_id};
use crate::physics::{CollisionWorld as _, WorldCollisionProvider};
use crate::world::World;

/// Block the test cart from `spawned_minecart` occupies.
const CART_BLOCK: BlockPos = BlockPos::new(8, 64, 8);

fn set_stone(world: &Arc<World>, pos: BlockPos) {
    assert!(world.set_block(
        pos,
        vanilla_blocks::STONE.default_state(),
        UpdateFlags::UPDATE_NONE,
    ));
}

/// A stone floor under the cart and every block around it.
fn place_floor(world: &Arc<World>) {
    for x in -2..=2 {
        for z in -2..=2 {
            set_stone(world, CART_BLOCK.offset(x, -1, z));
        }
    }
}

/// A pig riding a fresh cart in `world`.
fn pig_riding_cart(world: &Arc<World>) -> (SharedEntity, SharedEntity) {
    let cart = spawned_minecart(world).into_shared_entity();
    let pig: SharedEntity = Arc::new(PigEntity::new(
        &vanilla_entities::PIG,
        next_entity_id(),
        cart.position(),
        Arc::downgrade(world),
    ));
    world
        .try_add_entity(Arc::clone(&pig))
        .expect("test pig should enter the loaded chunk");
    assert!(start_riding_entities(&pig, &cart));
    (pig, cart)
}

fn collides_with_blocks(world: &Arc<World>, entity: &SharedEntity) -> bool {
    WorldCollisionProvider::new(world).has_block_collision(&entity.bounding_box().deflate(1.0e-7))
}

#[test]
fn passenger_dismounts_onto_the_floor_beside_the_cart() {
    let fixture = test_world("minecart_dismount_beside", ChunkPos::new(0, 0));
    let world = &fixture.world;
    place_floor(world);
    let (pig, cart) = pig_riding_cart(world);

    pig.stop_riding();

    // Every neighbor is free, so vanilla picks the first offset: the cart's right.
    let (right_x, right_z) = offsets_for_direction(cart.motion_direction())[0];
    let expected = DVec3::new(
        f64::from(CART_BLOCK.x() + right_x) + 0.5,
        f64::from(CART_BLOCK.y()),
        f64::from(CART_BLOCK.z() + right_z) + 0.5,
    );
    assert!(!pig.is_passenger());
    assert_vec_close(pig.position(), expected);
    assert!(!collides_with_blocks(world, &pig));
}

#[test]
fn walled_in_passenger_dismounts_on_top_of_the_cart() {
    let fixture = test_world("minecart_dismount_walled_in", ChunkPos::new(0, 0));
    let world = &fixture.world;
    place_floor(world);
    for (x, z) in offsets_for_direction(steel_utils::Direction::North) {
        set_stone(world, CART_BLOCK.offset(x, 0, z));
        set_stone(world, CART_BLOCK.offset(x, 1, z));
    }
    let (pig, cart) = pig_riding_cart(world);

    pig.stop_riding();

    let cart_position = cart.position();
    assert_vec_close(
        pig.position(),
        DVec3::new(
            cart_position.x,
            cart.bounding_box().max_y(),
            cart_position.z,
        ),
    );
}

#[test]
fn destroying_the_cart_moves_its_passenger_out_of_blocks() {
    let fixture = test_world("minecart_dismount_destroyed", ChunkPos::new(0, 0));
    let world = &fixture.world;
    place_floor(world);
    let (pig, cart) = pig_riding_cart(world);
    // A riding position inside the floor, like a passenger that clipped down.
    pig.teleport_to(DVec3::new(8.5, 63.5, 8.5))
        .expect("test pig should move");

    cart.kill(world);

    assert!(cart.is_removed());
    assert!(!pig.is_passenger());
    assert!(pig.position().y >= cart.position().y);
    assert!(!collides_with_blocks(world, &pig));
}
