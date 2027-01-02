use steel_math::DEGREE_90;
use steel_protocol::packets::game::to_angle_byte;
use steel_registry::blocks::properties::{BlockStateProperties, Tilt};
use steel_registry::vanilla_blocks;
use steel_registry::{entity_type::EntityTypeRef, init_vanilla_registry, vanilla_entities};
use steel_utils::types::UpdateFlags;
use steel_utils::{ChunkPos, Direction};

use super::*;
use crate::behavior::init_behaviors;
use crate::block_entity::init_block_entities;
use crate::entity::EntityProps;
use crate::entity::EntityTable;
use crate::entity::WeakSelf;
use crate::entity::entities::{ArrowEntity, FireworkRocketEntity, PigEntity, ThrownTridentEntity};
use crate::entity::projectile;
use crate::entity::projectile::arrow::AbstractArrow as _;
use crate::test_support::{
    TestPlayerBuilder, fresh_loaded_test_world, fresh_test_world, insert_ready_full_chunk,
    world_border_projectile_test_world,
};
use crate::{entity::EntityBase, test_support::test_world};

struct OwnerCollisionProjectile {
    base: EntityBase,
    projectile_base: ProjectileBase,
}

impl OwnerCollisionProjectile {
    fn new(id: i32, position: DVec3) -> Self {
        Self {
            base: EntityBase::new(
                id,
                position,
                vanilla_entities::ENDER_PEARL.dimensions,
                Arc::downgrade(test_world()),
                WeakSelf::detached(),
            ),
            projectile_base: ProjectileBase::new(),
        }
    }
}

impl ProjectileTable for OwnerCollisionProjectile {
    const PROJECTILE: ProjectileProps<Self> = ProjectileProps::new();
}

crate::entity::impl_test_downcast_type!(OwnerCollisionProjectile);

impl Has<ProjectileBase> for OwnerCollisionProjectile {
    fn component(&self) -> &ProjectileBase {
        &self.projectile_base
    }
}

impl Entity for OwnerCollisionProjectile {
    fn base(&self) -> &EntityBase {
        &self.base
    }

    fn entity_type(&self) -> EntityTypeRef {
        &vanilla_entities::ENDER_PEARL
    }
}

impl EntityTable for OwnerCollisionProjectile {
    type Layer = ProjectileLayer;
    const ENTITY: EntityProps<Self> = super::entity_props();
}

struct OwnerCollisionTestEntity {
    base: EntityBase,
    pickable: bool,
    entity_type: EntityTypeRef,
}

impl OwnerCollisionTestEntity {
    fn shared(id: i32, position: DVec3, pickable: bool) -> SharedEntity {
        Self::shared_with_type(id, position, pickable, &vanilla_entities::PIG)
    }

    fn shared_with_type(
        id: i32,
        position: DVec3,
        pickable: bool,
        entity_type: EntityTypeRef,
    ) -> SharedEntity {
        Arc::new(Self {
            base: EntityBase::new(
                id,
                position,
                entity_type.dimensions,
                Arc::downgrade(test_world()),
                WeakSelf::detached(),
            ),
            pickable,
            entity_type,
        })
    }
}

crate::entity::impl_test_downcast_type!(OwnerCollisionTestEntity);

impl EntityTable for OwnerCollisionTestEntity {
    type Layer = EntityLayer;
    const ENTITY: EntityProps<Self> = EntityProps {
        is_pickable: |entity| entity.pickable && !entity.is_removed(),
        ..EntityProps::new()
    };
}

impl Entity for OwnerCollisionTestEntity {
    fn base(&self) -> &EntityBase {
        &self.base
    }

    fn entity_type(&self) -> EntityTypeRef {
        self.entity_type
    }
}

#[test]
fn compute_margin_ramps_from_zero_to_cap() {
    assert!((compute_margin(2) - 0.0).abs() < 1.0e-9);
    assert!((compute_margin(7) - 0.25).abs() < 1.0e-9);
    assert!((compute_margin(100) - 0.3).abs() < 1.0e-6);
}

#[test]
fn compute_margin_matches_vanilla_float_widening() {
    assert_eq!(compute_margin(3), f64::from(0.05_f32));
    assert_eq!(compute_margin(100), f64::from(0.3_f32));
    assert_ne!(compute_margin(100), 0.3);
}

#[test]
fn clip_segment_hits_box_in_path() {
    let aabb = WorldAabb::new(4.0, -0.5, -0.5, 5.0, 0.5, 0.5);
    let hit = World::clip_entity_box(aabb, DVec3::ZERO, DVec3::new(10.0, 0.0, 0.0))
        .expect("ray along +x should enter the box");
    assert!((hit.x - 4.0).abs() < 1.0e-6);
}

#[test]
fn clip_segment_misses_when_starting_inside() {
    let aabb = WorldAabb::new(-1.0, -1.0, -1.0, 1.0, 1.0, 1.0);
    assert_eq!(
        World::clip_entity_box(aabb, DVec3::ZERO, DVec3::new(0.0, 5.0, 0.0)),
        None
    );
}

#[test]
fn shooting_with_a_subthreshold_direction_keeps_the_projectile_still() {
    init_vanilla_registry();
    let projectile = OwnerCollisionProjectile::new(1, DVec3::ZERO);
    projectile.projectile().shoot(DVec3::X * 1.0e-6, 1.0, 0.0);
    assert_eq!(projectile.velocity(), DVec3::ZERO);
}

#[test]
fn arrow_yaw_matches_vanilla_when_shooting_along_x() {
    let fixture = fresh_loaded_test_world("arrow_yaw");
    init_behaviors();
    let arrow = ArrowEntity::new(
        &vanilla_entities::ARROW,
        1,
        DVec3::new(0.0, 64.0, 0.0),
        Arc::downgrade(&fixture.world),
    );

    arrow.projectile().shoot(DVec3::X, 1.0, 0.0);
    let yaw = arrow.rotation().0;
    assert_eq!(yaw.to_bits(), DEGREE_90.to_bits());
    assert_eq!(to_angle_byte(yaw), 0x40);

    arrow.set_rotation((0.0, 0.0));
    arrow.tick();
    assert_eq!(arrow.rotation().0.to_bits(), 18.0_f32.to_bits());
}

#[test]
fn owner_collision_range_checks_root_vehicle_passengers() {
    init_vanilla_registry();

    let projectile = OwnerCollisionProjectile::new(1, DVec3::ZERO);
    let owner = OwnerCollisionTestEntity::shared(2, DVec3::new(10.0, 0.0, 0.0), true);
    let vehicle = OwnerCollisionTestEntity::shared(3, DVec3::new(10.0, 0.0, 0.0), true);
    let passenger = OwnerCollisionTestEntity::shared(4, DVec3::ZERO, false);
    EntityBase::restore_passenger_relationship(&vehicle, &owner);
    EntityBase::restore_passenger_relationship(&vehicle, &passenger);

    projectile.projectile().set_owner(Some(&owner));

    assert!(!projectile.projectile().is_outside_owner_collision_range());
}

#[test]
fn may_break_requires_impact_projectile_tag() {
    init_vanilla_registry();

    let firework = FireworkRocketEntity::new(
        &vanilla_entities::FIREWORK_ROCKET,
        1,
        DVec3::ZERO,
        Weak::new(),
    );
    let ender_pearl = OwnerCollisionProjectile::new(2, DVec3::ZERO);

    assert!(
        firework
            .projectile()
            .may_break(test_world(), BlockPos::ZERO)
    );
    assert!(
        !ender_pearl
            .projectile()
            .may_break(test_world(), BlockPos::ZERO)
    );
}

#[test]
fn move_vector_synthesizes_world_border_block_hit() {
    init_vanilla_registry();
    init_behaviors();

    let world = Arc::clone(world_border_projectile_test_world());
    let firework = FireworkRocketEntity::new(
        &vanilla_entities::FIREWORK_ROCKET,
        3,
        DVec3::new(4.5, 64.0, 0.0),
        Arc::downgrade(&world),
    );
    firework.set_velocity(DVec3::X);

    let Some(ProjectileHit::Block { location, hit }) =
        firework.projectile().hit_result_on_move_vector()
    else {
        panic!("firework should hit the world border");
    };

    assert!(hit.world_border_hit);
    assert!(!hit.inside);
    assert_eq!(hit.direction, Direction::East);
    assert_eq!(hit.block_pos, BlockPos::new(4, 64, 0));
    assert_eq!(location, hit.location);
    assert!(location.x < 5.0 && location.x > 4.999);
}

#[test]
fn firework_deflects_without_exploding_on_deflecting_entity() {
    init_vanilla_registry();

    let world = Arc::clone(test_world());
    let owner = OwnerCollisionTestEntity::shared(6, DVec3::ZERO, true);
    let replacement: SharedEntity = TestPlayerBuilder::new(Arc::clone(&world), "Replacement", 7)
        .uuid(owner.uuid())
        .build();
    for cached in [false, true] {
        let firework = FireworkRocketEntity::new(
            &vanilla_entities::FIREWORK_ROCKET,
            4,
            DVec3::ZERO,
            Arc::downgrade(&world),
        );
        if cached {
            firework.projectile().set_owner(Some(&owner));
        } else {
            firework.projectile().set_owner_uuid(Some(owner.uuid()));
        }
        let reference = firework
            .get::<ProjectileBase>()
            .state
            .lock()
            .owner
            .clone()
            .expect("stored owner reference");
        firework.set_velocity(DVec3::X);
        let deflector = OwnerCollisionTestEntity::shared_with_type(
            5,
            DVec3::X,
            true,
            &vanilla_entities::BREEZE,
        );

        let deflection = firework
            .projectile()
            .hit_target_or_deflect_self(&ProjectileHit::Entity(EntityHitResult {
                entity: deflector,
                location: DVec3::X,
            }));

        assert_eq!(deflection, ProjectileDeflection::Reverse);
        assert_eq!(firework.velocity(), DVec3::new(-0.5, 0.0, 0.0));
        assert!(firework.needs_velocity_sync());
        assert!(!firework.is_removed());
        assert_eq!(firework.projectile().owner_uuid(), Some(owner.uuid()));
        if cached {
            assert!(Arc::ptr_eq(
                &firework.projectile().owner().expect("cached owner"),
                &owner
            ));
        } else {
            assert!(firework.projectile().owner().is_none());
        }
        reference.cache_entity(&replacement);
        assert!(Arc::ptr_eq(
            &firework
                .projectile()
                .owner()
                .expect("shared owner resolution"),
            &replacement
        ));
    }
}

#[test]
fn base_block_hit_dispatches_vanilla_block_callbacks() {
    init_vanilla_registry();
    init_block_entities();
    init_behaviors();

    let world = Arc::clone(test_world());
    let chunk_map = Arc::clone(&world.chunk_map);
    let pos = BlockPos::new(1_136, 64, 1_136);
    let block_callback_test =
        chunk_map.with_full_chunks_in_radius(ChunkPos::from_block_pos(pos), 0, || {
            let unlit = vanilla_blocks::CANDLE
                .default_state()
                .set_value(&BlockStateProperties::LIT, false);
            assert!(world.set_block(pos, unlit, UpdateFlags::UPDATE_ALL));

            let firework = FireworkRocketEntity::new(
                &vanilla_entities::FIREWORK_ROCKET,
                3,
                DVec3::new(1_136.5, 64.5, 1_136.5),
                Arc::downgrade(&world),
            );
            let hit_block = |block_pos| {
                projectile::on_hit_block(
                    &*firework,
                    &ClipHitResult {
                        location: firework.position(),
                        direction: Direction::Up,
                        block_pos,
                        miss: false,
                        inside: false,
                        world_border_hit: false,
                    },
                );
            };
            firework.set_remaining_fire_ticks(1);
            hit_block(pos);

            assert!(
                world
                    .get_block_state(pos)
                    .get_value(&BlockStateProperties::LIT)
            );

            let campfire_pos = pos.offset(1, 0, 0);
            let unlit_campfire = vanilla_blocks::CAMPFIRE
                .default_state()
                .set_value(&BlockStateProperties::LIT, false)
                .set_value(&BlockStateProperties::WATERLOGGED, false);
            assert!(world.set_block(campfire_pos, unlit_campfire, UpdateFlags::UPDATE_CLIENTS,));
            hit_block(campfire_pos);
            assert!(
                world
                    .get_block_state(campfire_pos)
                    .get_value(&BlockStateProperties::LIT)
            );

            let dripleaf_pos = pos.offset(2, 0, 0);
            assert!(world.set_block(
                dripleaf_pos,
                vanilla_blocks::BIG_DRIPLEAF.default_state(),
                UpdateFlags::UPDATE_CLIENTS,
            ));
            hit_block(dripleaf_pos);
            assert_eq!(
                world
                    .get_block_state(dripleaf_pos)
                    .get_value(&BlockStateProperties::TILT),
                Tilt::Full
            );

            let chorus_pos = pos.offset(3, 0, 0);
            assert!(world.set_block(
                chorus_pos,
                vanilla_blocks::CHORUS_FLOWER.default_state(),
                UpdateFlags::UPDATE_CLIENTS,
            ));
            hit_block(chorus_pos);
            assert!(world.get_block_state(chorus_pos).is_air());
        });
    let result = chunk_map.chunk_runtime.block_on(block_callback_test);

    assert_eq!(result, Some(()));
}

#[test]
fn deflected_arrow_leaves_an_invulnerable_creative_player() {
    init_vanilla_registry();
    init_behaviors();

    let world_fixture = fresh_test_world("deflected_arrow_creative_player");
    let world = &world_fixture.world;
    insert_ready_full_chunk(world, ChunkPos::new(0, 0));

    let player = TestPlayerBuilder::new(Arc::clone(world), "Target", 1).build();
    player.base().set_position_local(DVec3::new(0.0, 64.0, 0.0));
    player.set_client_loaded(true);
    player.restore_game_modes(GameType::Creative, None);
    player
        .abilities
        .lock()
        .update_for_game_mode(GameType::Creative);
    world
        .try_add_entity(Arc::clone(&player) as SharedEntity)
        .expect("player should attach to the loaded chunk");

    // Flying along -z toward the player's +z face at z = 0.3.
    let arrow = ArrowEntity::new(
        &vanilla_entities::ARROW,
        2,
        DVec3::new(0.0, 64.9, 0.5),
        Arc::downgrade(world),
    );
    arrow.set_velocity(DVec3::new(0.0, 0.0, -0.5));
    world
        .try_add_entity(Arc::clone(&arrow) as SharedEntity)
        .expect("arrow should attach to the loaded chunk");

    let health_before = player.living().health();

    arrow.tick();
    assert!(
        arrow.velocity().z > 0.0,
        "the creative player must deflect the arrow instead of taking the hit"
    );
    let surface_z = arrow.position().z;
    assert!(
        (0.29..=0.31).contains(&surface_z),
        "arrow should stop on the player's surface, got {surface_z}"
    );

    // A deflected arrow resting on the surface must keep moving away. If
    // clipping treats the surface as a new entry hit, it is snapped back
    // every tick and hovers on the player.
    for _ in 0..5 {
        arrow.tick();
    }

    assert!(
        arrow.position().z > surface_z + 0.05,
        "arrow stayed on the player's surface at z={}",
        arrow.position().z
    );
    assert!(!arrow.is_removed());
    assert_eq!(player.living().health(), health_before);
}

#[test]
fn trident_hit_location_is_on_the_margin_inflated_box() {
    init_vanilla_registry();
    init_behaviors();

    let world_fixture = fresh_test_world("trident_margin_hit");
    let world = &world_fixture.world;
    insert_ready_full_chunk(world, ChunkPos::new(0, 0));

    let pig = PigEntity::new(
        &vanilla_entities::PIG,
        1,
        DVec3::new(4.0, 64.0, 4.0),
        Arc::downgrade(world),
    );
    let pig_box = pig.bounding_box();
    world
        .try_add_entity(pig as SharedEntity)
        .expect("pig should attach to the loaded chunk");

    let from = DVec3::new(2.0, 64.4, 4.0);
    let trident =
        ThrownTridentEntity::new(&vanilla_entities::TRIDENT, 2, from, Arc::downgrade(world));
    trident.set_velocity(DVec3::X * 3.0);
    trident.base().set_tick_count(100);

    let hit = trident
        .find_hit_entity(from, from + trident.velocity())
        .expect("trident should hit the pig");

    let expected_x = pig_box.min_x() - compute_margin(100);
    assert!((hit.location.x - expected_x).abs() < 1.0e-6);
}
