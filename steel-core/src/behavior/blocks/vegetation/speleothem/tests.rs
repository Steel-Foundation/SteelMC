use std::sync::Weak;

use glam::DVec3;

use steel_registry::{entity_type::EntityTypeRef, init_vanilla_registry, vanilla_blocks};
use steel_utils::types::UpdateFlags;

use super::*;
use crate::bootstrap::init_globals;
use crate::entity::component::Has;
use crate::entity::projectile::{self, ProjectileBase, ProjectileProps, ProjectileTable};
use crate::entity::{EntityBase, EntityProps, EntityTable, WeakSelf};
use crate::test_support::{fresh_loaded_test_world, test_world};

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

#[test]
fn natural_sulfur_spike_growth_stops_at_three_segments() {
    init_globals();
    let fixture = fresh_loaded_test_world("sulfur_spike_growth");
    let world = &fixture.world;
    let block = &vanilla_blocks::SULFUR_SPIKE;
    let sulfur = vanilla_blocks::SULFUR.default_state();
    let spike = block
        .default_state()
        .set_value(VERTICAL_DIRECTION, Direction::Down);
    let behavior = SpeleothemBlockBehavior {
        block,
        kind: SpeleothemKind::Sulfur,
    };
    let mut random = rand::rng();

    for (root, tip_offset, grows) in [
        (BlockPos::new(6, 71, 8), 1, true),
        (BlockPos::new(10, 71, 8), 2, false),
    ] {
        let growth_pos = root.below_n(tip_offset + 1);
        assert!(world.set_block(root.above(), sulfur, UpdateFlags::UPDATE_NONE));
        // The floor makes either randomly selected growth direction fill the gap.
        assert!(world.set_block(growth_pos.below(), sulfur, UpdateFlags::UPDATE_NONE));
        for offset in 0..=tip_offset {
            let thickness = match tip_offset - offset {
                0 => SpeleothemThickness::Tip,
                1 => SpeleothemThickness::Frustum,
                _ => SpeleothemThickness::Base,
            };
            let state = spike.set_value(SPELEOTHEM_THICKNESS, thickness);
            assert!(world.set_block(root.below_n(offset), state, UpdateFlags::UPDATE_NONE));
        }

        behavior.grow_stalactite_or_stalagmite_if_possible(
            world.get_block_state(root),
            world,
            root,
            &mut random,
        );

        let expected = if grows { block } else { &vanilla_blocks::AIR };
        assert_eq!(world.get_block_state(growth_pos).get_block(), expected);
    }
}
