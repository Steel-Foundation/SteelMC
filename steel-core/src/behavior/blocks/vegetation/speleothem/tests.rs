use std::sync::Weak;

use glam::DVec3;

use steel_registry::{entity_type::EntityTypeRef, init_vanilla_registry, vanilla_blocks};

use super::*;
use crate::entity::component::Has;
use crate::entity::projectile::{self, ProjectileBase, ProjectileProps, ProjectileTable};
use crate::entity::{EntityBase, EntityProps, EntityTable, WeakSelf};
use crate::test_support::test_world;

struct TestProjectile {
    base: EntityBase,
    projectile_base: ProjectileBase,
    entity_type: EntityTypeRef,
}
 
impl TestProjectile {
    fn new(entity_type: EntityTypeRef, velocity: DVec3) -> Self {
        let projectile = Self {
            base: EntityBase::new(
                1,
                DVec3::ZERO,
                entity_type.dimensions,
                Weak::new(),
                WeakSelf::detached(),
            ),
            projectile_base: ProjectileBase::new(),
            entity_type,
        };
        projectile.set_velocity(velocity);
        projectile
    }
}

impl ProjectileTable for TestProjectile {
    const PROJECTILE: ProjectileProps<Self> = ProjectileProps::new();
}

crate::entity::impl_test_downcast_type!(TestProjectile);

impl Entity for TestProjectile {
    fn base(&self) -> &EntityBase {
        &self.base
    }

    fn entity_type(&self) -> EntityTypeRef {
        self.entity_type
    }
}

impl EntityTable for TestProjectile {
    type Layer = ProjectileLayer;
    const ENTITY: EntityProps<Self> = projectile::entity_props();
}

impl Has<ProjectileBase> for TestProjectile {
    fn component(&self) -> &ProjectileBase {
        &self.projectile_base
    }
}

#[test]
fn only_upward_tips_use_stalagmite_fall_damage() {
    init_vanilla_registry();
    let tip = vanilla_blocks::POINTED_DRIPSTONE
        .default_state()
        .set_value(VERTICAL_DIRECTION, Direction::Up)
        .set_value(SPELEOTHEM_THICKNESS, SpeleothemThickness::Tip);
    let damage = SpeleothemBlockBehavior::fall_on_damage(tip, 4.0)
        .expect("upward tip should request stalagmite damage");
    assert!((damage.fall_distance - 6.5).abs() < f64::EPSILON);
    assert!((damage.damage_modifier - 2.0).abs() < f32::EPSILON);
    assert_eq!(
        &damage.source.damage_type.key,
        &vanilla_damage_types::STALAGMITE.key
    );

    let frustum = tip.set_value(SPELEOTHEM_THICKNESS, SpeleothemThickness::Frustum);
    let downward_tip = tip.set_value(VERTICAL_DIRECTION, Direction::Down);
    for state in [frustum, downward_tip] {
        assert!(SpeleothemBlockBehavior::fall_on_damage(state, 4.0).is_none());
    }
}

#[test]
fn only_fast_tridents_break_speleothems() {
    init_vanilla_registry();
    for (entity_type, speed, breaks) in [
        (&vanilla_entities::TRIDENT, 0.61, true),
        (&vanilla_entities::TRIDENT, 0.6, false),
        (&vanilla_entities::FIREWORK_ROCKET, 1.0, false),
    ] {
        let projectile = TestProjectile::new(entity_type, DVec3::X * speed);
        assert_eq!(
            SpeleothemBlockBehavior::projectile_can_break(
                &Projectile::new(&projectile),
                test_world(),
                BlockPos::ZERO,
            ),
            breaks,
        );
    }
}
