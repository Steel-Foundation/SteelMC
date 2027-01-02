use std::sync::{Arc, Weak};

use glam::DVec3;

use steel_registry::{init_vanilla_registry, vanilla_entities};

use super::Ageable;
use crate::entity::entities::ChickenEntity;
use crate::entity::{Entity, FromEntityBase as _};

fn chicken() -> Arc<ChickenEntity> {
    init_vanilla_registry();
    ChickenEntity::new(&vanilla_entities::CHICKEN, 1, DVec3::ZERO, Weak::new())
}

fn ageable(chicken: &ChickenEntity) -> Ageable<'_> {
    Ageable::new(chicken)
}

#[test]
fn age_boundary_updates_synced_baby_flag() {
    let chicken = chicken();
    let ageable = ageable(&chicken);

    ageable.set_age(-1);
    assert!(ageable.is_baby());
    assert!(
        chicken
            .synced_data()
            .and_then(|data| data.lock_data().ageable_mob_layer().map(|l| *l.baby.get()))
            .expect("chickens have ageable synced data")
    );

    ageable.set_age(0);
    assert!(!ageable.is_baby());
}

#[test]
fn age_tick_grows_babies_and_reduces_positive_age() {
    let chicken = chicken();
    let ageable = ageable(&chicken);

    ageable.set_age(-2);
    ageable.tick_age();
    assert_eq!(ageable.age(), -1);

    ageable.set_age(2);
    ageable.tick_age();
    assert_eq!(ageable.age(), 1);
}

#[test]
fn age_lock_blocks_baby_growth() {
    let chicken = chicken();
    let ageable = ageable(&chicken);

    ageable.set_age(-2);
    ageable.set_age_locked(true);
    ageable.tick_age();

    assert_eq!(ageable.age(), -2);
}

#[test]
fn age_up_adds_forced_age_and_timer() {
    let chicken = chicken();
    let ageable = ageable(&chicken);

    ageable.set_age(-100);
    ageable.age_up(1, true);

    assert_eq!(ageable.age(), -80);
    assert_eq!(ageable.forced_age(), 20);
    assert_eq!(ageable.forced_age_timer(), 40);
}

#[test]
fn age_up_applies_forced_age_when_reaching_adulthood() {
    let chicken = chicken();
    let ageable = ageable(&chicken);

    ageable.set_age(-10);
    ageable.age_up(1, true);

    assert_eq!(ageable.age(), 10);
    assert_eq!(ageable.forced_age(), 10);
}

#[test]
fn feeding_speed_up_seconds_matches_vanilla_integer_order() {
    assert_eq!(Ageable::speed_up_seconds_when_feeding(24_000), 120);
    assert_eq!(Ageable::speed_up_seconds_when_feeding(199), 0);
}

#[test]
fn dynamic_lookup_finds_the_age_component() {
    let chicken = chicken();
    let entity: &dyn Entity = &*chicken;
    assert!(Ageable::of(entity).is_some());
}
