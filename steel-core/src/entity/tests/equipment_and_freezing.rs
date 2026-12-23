use std::sync::Arc;

use super::*;
use crate::behavior::{MOB_EFFECT_BEHAVIORS, blocks::PowderSnowBlock};

#[test]
fn can_glide_using_matches_vanilla_component_gate() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new(0.0, 0.0, true);
    let mut elytra = ItemStack::new(&vanilla_items::ELYTRA);

    assert!(
        entity
            .living()
            .can_glide_using(&elytra, EquipmentSlot::Chest)
    );
    assert!(
        !entity
            .living()
            .can_glide_using(&elytra, EquipmentSlot::Head)
    );

    elytra.set_damage_value(elytra.get_max_damage() - 1);

    assert!(elytra.next_damage_will_break());
    assert!(
        !entity
            .living()
            .can_glide_using(&elytra, EquipmentSlot::Chest)
    );
    assert!(
        !entity
            .living()
            .can_glide_using(&ItemStack::new(&vanilla_items::STONE), EquipmentSlot::Chest)
    );
}

#[test]
fn living_armor_cover_counts_non_empty_humanoid_armor_slots() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new(0.0, 0.0, true);

    assert_f32_close(entity.living().armor_cover_percentage(), 0.0);

    entity.equip(EquipmentSlot::Head, ItemStack::new(&vanilla_items::STONE));
    entity.equip(EquipmentSlot::Feet, ItemStack::new(&vanilla_items::STONE));

    assert_f32_close(entity.living().armor_cover_percentage(), 0.5);
}

#[test]
fn living_visibility_percent_uses_discrete_and_invisible_scaling() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new(0.0, 0.0, true);

    assert_f64_close(entity.living().visibility_percent(None), 1.0);

    EntitySyncedData::set_base_invisible_flag(&entity.entity_data, true);

    let invisible_without_armor = 0.7 * f64::from(0.1_f32);
    assert_f64_close(
        entity.living().visibility_percent(None),
        invisible_without_armor,
    );

    entity.set_shared_shift_key_down(true);

    assert_f64_close(
        entity.living().visibility_percent(None),
        0.8 * invisible_without_armor,
    );
}

#[test]
fn living_visibility_percent_uses_matching_mob_head_disguise() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new(0.0, 0.0, true);
    let skeleton =
        LivingFluidTestEntity::new(0.0, 0.0, true).with_entity_type(&vanilla_entities::SKELETON);

    entity.equip(
        EquipmentSlot::Head,
        ItemStack::new(&vanilla_items::SKELETON_SKULL),
    );

    assert_f64_close(entity.living().visibility_percent(Some(&skeleton)), 0.5);
}

#[test]
fn living_freeze_immunity_uses_armor_equipment() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new(0.0, 0.0, true);

    assert!(entity.can_freeze());

    entity.equip(
        EquipmentSlot::Feet,
        ItemStack::new(&vanilla_items::LEATHER_BOOTS),
    );

    assert!(!entity.can_freeze());
}

#[test]
fn living_freeze_immunity_uses_body_armor_equipment() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new(0.0, 0.0, true);

    entity.equip(
        EquipmentSlot::Body,
        ItemStack::new(&vanilla_items::LEATHER_HORSE_ARMOR),
    );

    assert!(!entity.can_freeze());
}

#[test]
fn living_freeze_immunity_ignores_non_armor_equipment() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new(0.0, 0.0, true);
    entity.equip(
        EquipmentSlot::MainHand,
        ItemStack::new(&vanilla_items::LEATHER_BOOTS),
    );

    assert!(entity.can_freeze());
}

#[test]
fn living_freezing_decays_when_not_in_powder_snow() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new(0.0, 0.0, true);
    entity.set_ticks_frozen(10);

    entity.living().tick_freezing();

    assert_eq!(entity.ticks_frozen(), 8);
}

#[test]
fn living_freezing_keeps_ticks_while_in_powder_snow() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new(0.0, 0.0, true);
    entity.set_ticks_frozen(10);
    entity.apply_inside_block_effect(InsideBlockEffectType::Freeze);

    entity.living().tick_freezing();

    assert_eq!(entity.ticks_frozen(), 11);
}

#[test]
fn living_freezing_adds_powder_snow_speed_modifier() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new(0.0, 0.0, true);
    entity.set_ticks_frozen(DEFAULT_TICKS_REQUIRED_TO_FREEZE / 2);
    entity.apply_inside_block_effect(InsideBlockEffectType::Freeze);
    let base_speed = entity
        .living()
        .attributes()
        .lock()
        .required_value(vanilla_attributes::MOVEMENT_SPEED);

    entity.living().tick_freezing();

    let attributes = entity.living().attributes().lock();
    assert!(attributes.has_modifier(
        vanilla_attributes::MOVEMENT_SPEED,
        &SPEED_MODIFIER_POWDER_SNOW_ID,
    ));
    assert_f64_close(
        attributes.required_value(vanilla_attributes::MOVEMENT_SPEED),
        base_speed - f64::from(0.05_f32 * entity.percent_frozen()),
    );
}

#[test]
fn living_freezing_removes_stale_powder_snow_speed_modifier() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new(0.0, 0.0, true);
    entity.living().attributes().lock().add_modifier(
        vanilla_attributes::MOVEMENT_SPEED,
        AttributeModifier {
            id: SPEED_MODIFIER_POWDER_SNOW_ID,
            amount: -0.05,
            operation: AttributeModifierOperation::AddValue,
        },
        false,
    );

    entity.living().tick_freezing();

    assert!(!entity.living().attributes().lock().has_modifier(
        vanilla_attributes::MOVEMENT_SPEED,
        &SPEED_MODIFIER_POWDER_SNOW_ID,
    ));
}

#[test]
fn living_freezing_damages_fully_frozen_entities_on_frequency() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new_in_world(0.0, 0.0, true, test_world());
    entity.set_ticks_frozen(DEFAULT_TICKS_REQUIRED_TO_FREEZE);
    entity.apply_inside_block_effect(InsideBlockEffectType::Freeze);
    for _ in 0..40 {
        entity.advance_tick_count();
    }

    entity.living().tick_freezing();

    assert_f32_close(entity.living().health(), 19.0);
}

#[test]
fn freezing_effect_freezes_without_powder_snow_and_hurts_more() {
    init_vanilla_registry();
    init_behaviors();
    let world = test_world();
    let entity = LivingFluidTestEntity::new_in_world(0.0, 0.0, true, world);
    entity.set_ticks_frozen(DEFAULT_TICKS_REQUIRED_TO_FREEZE - 1);
    entity
        .living()
        .add_mob_effect(MobEffectInstance::new(vanilla_mob_effects::FREEZING, 0));
    for _ in 0..40 {
        entity.advance_tick_count();
    }

    MOB_EFFECT_BEHAVIORS
        .get_behavior(vanilla_mob_effects::FREEZING)
        .apply_effect_tick(world, &entity.living(), 0);
    entity.living().tick_freezing();

    assert_eq!(entity.ticks_frozen(), DEFAULT_TICKS_REQUIRED_TO_FREEZE);
    assert_f32_close(entity.living().health(), 18.5);
}

#[test]
fn default_ai_step_ticks_freezing_after_travel() {
    init_vanilla_registry();
    init_behaviors();
    let entity = Arc::new(LivingFluidTestEntity::new_in_world(
        0.0,
        0.0,
        true,
        test_world(),
    ));
    entity.set_ticks_frozen(DEFAULT_TICKS_REQUIRED_TO_FREEZE);
    entity.apply_inside_block_effect(InsideBlockEffectType::Freeze);
    for _ in 0..40 {
        entity.advance_tick_count();
    }

    let _ = living_entity::ai_step(&*entity);

    assert_eq!(
        entity.damage_type_keys(),
        vec![vanilla_damage_types::FREEZE.key.clone()]
    );
    assert_f32_close(entity.living().health(), 19.0);
}

#[test]
fn entity_cramming_damage_threshold_matches_vanilla_push_entities() {
    assert!(!should_apply_entity_cramming_damage(0, 100, 100, 0));
    assert!(!should_apply_entity_cramming_damage(24, 23, 23, 0));
    assert!(!should_apply_entity_cramming_damage(24, 24, 23, 0));
    assert!(!should_apply_entity_cramming_damage(24, 24, 24, 1));
    assert!(should_apply_entity_cramming_damage(24, 24, 24, 0));
}

#[test]
fn freezing_damage_hurts_extra_tagged_entity_types() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new_in_world(0.0, 0.0, true, test_world())
        .with_entity_type(&vanilla_entities::BLAZE);

    assert!(entity.hurt(
        test_world(),
        &DamageSource::environment(&vanilla_damage_types::FREEZE),
        1.0,
    ));

    assert_f32_close(entity.living().health(), 15.0);
}

#[test]
fn living_powder_snow_walkability_uses_feet_equipment() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new(0.0, 0.0, true);

    assert!(!PowderSnowBlock::can_entity_walk_on_powder_snow(&entity));

    entity.equip(
        EquipmentSlot::Feet,
        ItemStack::new(&vanilla_items::LEATHER_BOOTS),
    );

    assert!(PowderSnowBlock::can_entity_walk_on_powder_snow(&entity));
}

#[test]
fn living_powder_snow_walkability_ignores_non_feet_equipment() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new(0.0, 0.0, true);
    entity.equip(
        EquipmentSlot::MainHand,
        ItemStack::new(&vanilla_items::LEATHER_BOOTS),
    );

    assert!(!PowderSnowBlock::can_entity_walk_on_powder_snow(&entity));
}

#[test]
fn default_can_glide_uses_living_equipment() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new(0.0, 0.0, true);
    entity.set_on_ground(false);

    assert!(!entity.living().can_glide());

    entity.equip(EquipmentSlot::Chest, ItemStack::new(&vanilla_items::ELYTRA));

    assert!(entity.living().can_glide());
}

#[test]
fn try_to_start_fall_flying_uses_vanilla_glider_gate() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new(0.0, 0.0, true);
    entity.equip(EquipmentSlot::Chest, ItemStack::new(&vanilla_items::ELYTRA));
    entity.set_on_ground(false);

    assert!(entity.living().try_to_start_fall_flying());
    assert!(entity.living().is_fall_flying());
}

#[test]
fn gliding_non_player_living_entity_forces_velocity_sync() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new(0.0, 0.0, true);
    let entity_ref: &dyn Entity = &entity;

    assert!(!entity_ref.forces_fall_flying_velocity_sync());

    entity.equip(EquipmentSlot::Chest, ItemStack::new(&vanilla_items::ELYTRA));
    entity.set_on_ground(false);
    assert!(entity.living().try_to_start_fall_flying());

    assert!(
        entity_ref.forces_fall_flying_velocity_sync(),
        "a gliding mob should keep its velocity synced, the same as a gliding player"
    );
}

#[test]
fn try_to_start_fall_flying_rejects_levitation() {
    init_vanilla_registry();
    init_behaviors();
    let entity = LivingFluidTestEntity::new(0.0, 0.0, true);
    entity.equip(EquipmentSlot::Chest, ItemStack::new(&vanilla_items::ELYTRA));
    entity.set_on_ground(false);
    entity
        .living()
        .set_mob_effect_active(vanilla_mob_effects::LEVITATION, true);

    assert!(!entity.living().try_to_start_fall_flying());
    assert!(!entity.living().is_fall_flying());
}

#[test]
fn update_fall_flying_damages_glider_every_second_event_interval() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new(0.0, 0.0, true);
    entity.equip(EquipmentSlot::Chest, ItemStack::new(&vanilla_items::ELYTRA));
    entity.set_on_ground(false);
    for _ in 0..19 {
        entity.living_base.tick_fall_flying_state(true);
    }

    entity.living().update_fall_flying();

    assert_eq!(
        entity
            .living_base
            .equipment()
            .lock()
            .get_ref(EquipmentSlot::Chest)
            .get_damage_value(),
        1
    );
}

#[test]
fn update_fall_flying_stops_when_glider_gate_fails() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new(0.0, 0.0, true);
    entity.living().set_fall_flying(true);

    entity.living().update_fall_flying();

    assert!(!entity.living().is_fall_flying());
}

#[test]
fn fire_protection_shortens_lava_ignite_duration() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new(0.0, 0.0, true);
    let mut boots = ItemStack::new(&vanilla_items::DIAMOND_BOOTS);
    boots.set_enchantments(&[(Identifier::vanilla_static("fire_protection"), 2)], false);
    entity.equip(EquipmentSlot::Feet, boots);
    entity
        .living()
        .refresh_equipment_attribute_modifiers(EquipmentSlot::Feet);

    entity.apply_inside_block_effect(InsideBlockEffectType::LavaIgnite);

    // Vanilla: ceil(15s lava ignite * BURNING_TIME), with Fire Protection II's
    // -0.3F `add_multiplied_base` widened from float.
    assert_eq!(entity.remaining_fire_ticks(), 210);
}
