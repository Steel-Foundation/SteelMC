use glam::DVec3;
use text_components::TextComponent;

use steel_registry::data_components::vanilla_components::CUSTOM_NAME;
use steel_registry::vanilla_game_rules::ENTITY_DROPS;
use steel_registry::{vanilla_damage_types, vanilla_entities, vanilla_items};
use steel_utils::{ChunkPos, Downcast as _, WorldAabb};

use super::VehicleEntity as _;
use crate::entity::entities::ItemEntity;
use crate::entity::entities::objects::vehicles::test_support;
use crate::entity::{DamageSource, Entity, EntityMethods as _, RemovalReason, SharedEntity};
use crate::test_support::TestWorld;
use crate::world::World;

fn test_world(key: &'static str) -> TestWorld {
    let fixture = test_support::test_world(key, ChunkPos::new(0, 0));
    assert!(fixture.world.set_game_rule(&ENTITY_DROPS, true));
    fixture
}

fn dropped_items(world: &World, position: DVec3) -> Vec<SharedEntity> {
    world.get_entities_in_aabb_matching(&WorldAabb::of_size(position, 4.0, 4.0, 4.0), |entity| {
        entity.entity_type() == &vanilla_entities::ITEM
    })
}

#[test]
fn damage_accumulates_and_destruction_requires_more_than_forty() {
    let fixture = test_world("vehicle_damage_threshold");
    let world = &fixture.world;
    let cart = test_support::spawned_minecart(world);
    let source = DamageSource::environment(&vanilla_damage_types::GENERIC);
    let initial_direction = cart.vehicle_entity().hurt_dir();

    assert!(cart.hurt(world, &source, 2.0));
    assert_eq!(cart.vehicle_entity().damage(), 20.0);
    assert_eq!(cart.vehicle_entity().hurt_dir(), -initial_direction);
    assert_eq!(cart.vehicle_entity().hurt_time(), 10);
    assert!(!cart.is_removed());

    assert!(cart.hurt(world, &source, 2.0));
    assert_eq!(cart.vehicle_entity().damage(), 40.0);
    assert_eq!(cart.vehicle_entity().hurt_dir(), initial_direction);
    assert!(!cart.is_removed());
    assert!(dropped_items(world, cart.position()).is_empty());

    assert!(cart.hurt(world, &source, 1.0));
    assert_eq!(cart.vehicle_entity().damage(), 50.0);
    assert_eq!(cart.removal_reason(), Some(RemovalReason::Killed));
    assert_eq!(dropped_items(world, cart.position()).len(), 1);

    let removed_state = (
        cart.vehicle_entity().hurt_time(),
        cart.vehicle_entity().hurt_dir(),
        cart.vehicle_entity().damage(),
    );

    assert!(cart.hurt(world, &source, 100.0));
    assert_eq!(
        (
            cart.vehicle_entity().hurt_time(),
            cart.vehicle_entity().hurt_dir(),
            cart.vehicle_entity().damage()
        ),
        removed_state,
    );
    assert_eq!(dropped_items(world, cart.position()).len(), 1);
}

#[test]
fn destruction_respects_entity_drops_and_preserves_the_custom_name() {
    for entity_drops in [false, true] {
        let fixture = test_world("vehicle_named_drop");
        let world = &fixture.world;
        assert!(world.set_game_rule(&ENTITY_DROPS, entity_drops));

        let cart = test_support::spawned_minecart(world);
        let name = TextComponent::plain("Rail Runner");
        cart.set_custom_name(Some(name.clone()));

        let source = DamageSource::environment(&vanilla_damage_types::GENERIC);

        assert!(cart.hurt(world, &source, 5.0));
        assert_eq!(cart.removal_reason(), Some(RemovalReason::Killed));

        let drops = dropped_items(world, cart.position());
        assert_eq!(drops.len(), usize::from(entity_drops));

        if !entity_drops {
            continue;
        }

        let item_entity = drops[0]
            .downcast_ref::<ItemEntity>()
            .expect("the vehicle drop should be an item entity");
        let stack = item_entity.item();

        assert!(stack.is(&vanilla_items::MINECART));
        assert_eq!(stack.count(), 1);
        assert_eq!(stack.get(CUSTOM_NAME), Some(&name));
    }
}
