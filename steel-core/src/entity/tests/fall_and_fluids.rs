use std::sync::Arc;

use steel_utils::types::UpdateFlags;

use super::*;
use crate::entity::entities::PigEntity;

#[test]
fn fall_damage_sound_selects_vanilla_small_and_big_sounds() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new(0.0, 0.0, true);

    assert_eq!(
        entity.living().fall_damage_sound(4),
        &sound_events::ENTITY_GENERIC_SMALL_FALL
    );
    assert_eq!(
        entity.living().fall_damage_sound(5),
        &sound_events::ENTITY_GENERIC_BIG_FALL
    );
}

#[test]
fn living_fall_damage_uses_shared_damage_path_from_entity_dispatch() {
    init_vanilla_registry();
    let entity = Arc::new(
        LivingFluidTestEntity::new_in_world(0.0, 0.0, true, test_world())
            .with_entity_type(&vanilla_entities::PIG),
    );

    assert!(Arc::clone(&entity).cause_fall_damage(
        8.0,
        1.0,
        &DamageSource::environment(&vanilla_damage_types::FALL),
    ));

    assert_f32_close(entity.living().health(), 15.0);
}

#[test]
fn living_fall_damage_caps_distance_from_current_impulse() {
    init_vanilla_registry();
    let entity = Arc::new(LivingFluidTestEntity::new_in_world(
        0.0,
        0.0,
        true,
        test_world(),
    ));

    entity
        .living()
        .set_ignore_fall_damage_from_current_impulse(true, DVec3::new(0.0, 4.0, 0.0));

    assert!(Arc::clone(&entity).cause_fall_damage(
        8.0,
        1.0,
        &DamageSource::environment(&vanilla_damage_types::FALL),
    ));

    assert_f32_close(entity.living().health(), 19.0);
    assert!(
        !entity
            .living()
            .is_ignoring_fall_damage_from_current_impulse()
    );
}

#[test]
fn living_fall_damage_resets_current_impulse_when_landing_above_impact() {
    init_vanilla_registry();
    let entity = Arc::new(LivingFluidTestEntity::new(0.0, 0.0, true));

    entity
        .living()
        .set_ignore_fall_damage_from_current_impulse(true, DVec3::new(0.0, -1.0, 0.0));

    assert!(!Arc::clone(&entity).cause_fall_damage(
        8.0,
        1.0,
        &DamageSource::environment(&vanilla_damage_types::FALL),
    ));

    assert_f32_close(entity.living().health(), 20.0);
    assert!(
        !entity
            .living()
            .is_ignoring_fall_damage_from_current_impulse()
    );
}

#[test]
fn stop_fall_flying_toggles_shared_state_back_to_false() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new(0.0, 0.0, true);
    entity.living().set_fall_flying(true);

    entity.living().stop_fall_flying();

    assert!(!entity.living().is_fall_flying());
}

#[test]
fn pig_records_a_climbable_block_through_entity_dispatch() {
    init_vanilla_registry();
    init_behaviors();
    let fixture = fresh_loaded_test_world("pig_climbable");
    let pos = BlockPos::new(8, 80, 8);
    let pig = PigEntity::new(
        &vanilla_entities::PIG,
        1,
        DVec3::new(8.5, 80.0, 8.5),
        Arc::downgrade(&fixture.world),
    );

    assert!(fixture.world.set_block(
        pos,
        vanilla_blocks::LADDER.default_state(),
        UpdateFlags::UPDATE_NONE
    ));
    assert!(pig.on_climbable());
    assert_eq!(pig.living().last_climbable_pos(), Some(pos));
}

#[test]
fn lava_contact_is_ignored_until_after_first_tick() {
    init_vanilla_registry();
    init_behaviors();

    let world_fixture = fresh_loaded_test_world("first_tick_lava_contact");
    let world = &world_fixture.world;

    let block_pos = BlockPos::new(8, 80, 8);
    assert!(world.set_block(
        block_pos,
        vanilla_blocks::LAVA.default_state(),
        UpdateFlags::UPDATE_NONE,
    ));

    let entity = Arc::new(LivingFluidTestEntity::new_in_world(0.0, 0.0, true, world));
    entity.base().set_position_local(DVec3::new(8.5, 80.0, 8.5));

    let contact = entity.refresh_fluid_contact();

    assert!(contact.lava_height() > 0.0);
    assert!(entity.is_first_tick());
    assert!(!entity.is_in_lava());

    entity.tick();

    assert!(!entity.is_first_tick());
    assert!(entity.is_in_lava());
}

#[test]
fn fluid_falling_adjustment_matches_vanilla_special_falling_case() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new(0.0, 0.0, true);

    let movement =
        entity
            .living()
            .fluid_falling_adjusted_movement(0.16, true, DVec3::new(1.0, 0.01, 1.0));

    assert_vec3_close(movement, DVec3::new(1.0, -0.003, 1.0));
}

#[test]
fn fluid_falling_adjustment_is_skipped_while_sprinting() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new(0.0, 0.0, true);
    entity.living().set_sprinting(true);

    let movement =
        entity
            .living()
            .fluid_falling_adjusted_movement(0.16, true, DVec3::new(1.0, 0.01, 1.0));

    assert_vec3_close(movement, DVec3::new(1.0, 0.01, 1.0));
}

#[test]
fn water_float_while_ridden_uses_vanilla_entity_type_tag_and_threshold() {
    init_vanilla_registry();
    let entity = Arc::new(
        LivingFluidTestEntity::new(0.5, 0.0, true).with_entity_type(&vanilla_entities::HORSE),
    );
    let vehicle: SharedEntity = Arc::<LivingFluidTestEntity>::clone(&entity);
    let passenger: SharedEntity = Arc::new(LivingFluidTestEntity::new(0.0, 0.0, true));
    EntityBase::restore_passenger_relationship(&vehicle, &passenger);

    entity.living().float_in_water_while_ridden();

    assert_vec3_close(entity.velocity(), DVec3::new(0.0, f64::from(0.04_f32), 0.0));
}

#[test]
fn water_float_while_ridden_ignores_non_vehicle_tagged_entity() {
    init_vanilla_registry();
    let entity =
        LivingFluidTestEntity::new(0.5, 0.0, true).with_entity_type(&vanilla_entities::HORSE);

    entity.living().float_in_water_while_ridden();

    assert_vec3_close(entity.velocity(), DVec3::ZERO);
}

#[test]
fn inside_bubble_column_pushes_up_and_resets_fall_distance() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new(0.0, 0.0, true);
    entity.set_velocity(DVec3::new(0.1, 0.68, 0.2));
    entity.set_fall_distance(4.0);

    entity.on_inside_bubble_column(false);

    assert_vec3_close(entity.velocity(), DVec3::new(0.1, 0.7, 0.2));
    assert_f64_close(entity.fall_distance(), 0.0);
}

#[test]
fn inside_bubble_column_drags_down_and_resets_fall_distance() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new(0.0, 0.0, true);
    entity.set_velocity(DVec3::new(0.1, -0.28, 0.2));
    entity.set_fall_distance(4.0);

    entity.on_inside_bubble_column(true);

    assert_vec3_close(entity.velocity(), DVec3::new(0.1, -0.3, 0.2));
    assert_f64_close(entity.fall_distance(), 0.0);
}

#[test]
fn above_bubble_column_uses_vanilla_stronger_velocity_limits() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new(0.0, 0.0, true);
    entity.set_velocity(DVec3::new(0.1, 1.75, 0.2));
    entity.set_fall_distance(4.0);

    entity.on_above_bubble_column(false, BlockPos::ZERO);

    assert_vec3_close(entity.velocity(), DVec3::new(0.1, 1.8, 0.2));
    assert_f64_close(entity.fall_distance(), 4.0);
}

#[test]
fn above_bubble_column_drag_down_uses_vanilla_stronger_velocity_limit() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new(0.0, 0.0, true);
    entity.set_velocity(DVec3::new(0.1, -0.88, 0.2));

    entity.on_above_bubble_column(true, BlockPos::ZERO);

    assert_vec3_close(entity.velocity(), DVec3::new(0.1, -0.9, 0.2));
}

#[test]
fn dolphins_grace_water_travel_hook_uses_active_mob_effect_state() {
    init_vanilla_registry();
    init_behaviors();
    let entity = LivingFluidTestEntity::new(0.5, 0.0, true);

    assert!(!entity.living().has_dolphins_grace());
    entity
        .living()
        .set_mob_effect_active(vanilla_mob_effects::DOLPHINS_GRACE, true);
    assert!(entity.living().has_dolphins_grace());
}

#[test]
fn living_air_supply_decrements_while_eye_in_water() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new(0.5, 0.0, true).with_eye_in_water();

    entity.set_air_supply(entity.max_air_supply());
    entity.living().tick_living_air_supply();

    assert_eq!(entity.air_supply(), entity.max_air_supply() - 1);
}

#[test]
fn living_air_supply_drowning_damage_resets_air() {
    init_vanilla_registry();
    let entity =
        LivingFluidTestEntity::new_in_world(0.5, 0.0, true, test_world()).with_eye_in_water();

    entity.set_air_supply(-19);
    entity.living().tick_living_air_supply();

    assert_eq!(entity.air_supply(), 0);
    assert_f32_close(entity.living().health(), 18.0);
}

#[test]
fn water_breathing_refills_air_underwater() {
    init_vanilla_registry();
    init_behaviors();
    let entity = LivingFluidTestEntity::new(0.5, 0.0, true).with_eye_in_water();

    entity.set_air_supply(entity.max_air_supply() - 8);
    entity
        .living()
        .set_mob_effect_active(vanilla_mob_effects::WATER_BREATHING, true);
    entity.living().tick_living_air_supply();

    assert_eq!(entity.air_supply(), entity.max_air_supply() - 4);
}

#[test]
fn breath_of_the_nautilus_prevents_drowning_without_refilling_air() {
    init_vanilla_registry();
    init_behaviors();
    let entity = LivingFluidTestEntity::new(0.5, 0.0, true).with_eye_in_water();

    entity.set_air_supply(entity.max_air_supply() - 8);
    entity
        .living()
        .set_mob_effect_active(vanilla_mob_effects::BREATH_OF_THE_NAUTILUS, true);
    entity.living().tick_living_air_supply();

    assert_eq!(entity.air_supply(), entity.max_air_supply() - 8);
    assert_f32_close(entity.living().health(), 20.0);
}

#[test]
fn entity_type_can_breathe_underwater_refills_air() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new(0.5, 0.0, true)
        .with_eye_in_water()
        .with_entity_type(&vanilla_entities::ZOMBIE);

    entity.set_air_supply(entity.max_air_supply() - 8);
    entity.living().tick_living_air_supply();

    assert_eq!(entity.air_supply(), entity.max_air_supply() - 4);
}

#[test]
fn living_air_supply_refills_out_of_water() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new(0.0, 0.0, true);

    entity.set_air_supply(entity.max_air_supply() - 8);
    entity.living().tick_living_air_supply();

    assert_eq!(entity.air_supply(), entity.max_air_supply() - 4);
}

#[test]
fn living_base_tick_damages_entities_in_wall() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new_in_world(0.0, 0.0, true, test_world())
        .with_in_wall_for_base_tick();

    entity.base_tick();

    assert_f32_close(entity.living().health(), 19.0);
}

#[test]
fn living_environmental_damage_applies_in_wall_before_drowning() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new_in_world(0.5, 0.0, true, test_world())
        .with_eye_in_water()
        .with_in_wall_for_base_tick();

    entity.set_air_supply(-19);
    entity.living().tick_living_environmental_damage();

    assert_eq!(
        entity.damage_type_keys(),
        vec![
            vanilla_damage_types::IN_WALL.key.clone(),
            vanilla_damage_types::DROWN.key.clone(),
        ]
    );
}

#[test]
fn living_base_tick_skips_in_wall_damage_while_sleeping() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new(0.0, 0.0, true).with_in_wall_for_base_tick();
    entity.living().set_sleeping_pos(BlockPos::ZERO);

    entity.base_tick();

    assert_f32_close(entity.living().health(), 20.0);
}
