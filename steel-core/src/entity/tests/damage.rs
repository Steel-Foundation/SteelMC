use text_components::content::Content;

use steel_registry::data_components::vanilla_components::CUSTOM_NAME;

use super::*;

#[test]
fn generic_living_hurt_applies_health_damage() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new_in_world(0.0, 0.0, true, test_world());
    let source = DamageSource::environment(&vanilla_damage_types::GENERIC);

    assert!(entity.hurt(test_world(), &source, 4.0));

    assert_f32_close(entity.get_health(), 16.0);
}

#[test]
fn generic_living_hurt_ignores_fire_damage_with_fire_resistance() {
    init_vanilla_registry();
    init_behaviors();
    let entity = LivingFluidTestEntity::new_in_world(0.0, 0.0, true, test_world());
    entity.set_mob_effect(vanilla_mob_effects::FIRE_RESISTANCE, 0);
    let source = DamageSource::environment(&vanilla_damage_types::LAVA);

    assert!(!entity.hurt(test_world(), &source, 4.0));

    assert_f32_close(entity.get_health(), 20.0);
}

#[test]
fn generic_living_hurt_processes_default_death_once() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new_in_world(0.0, 0.0, true, test_world()).with_health(3.0);
    let source = DamageSource::environment(&vanilla_damage_types::GENERIC);

    assert!(entity.hurt(test_world(), &source, 4.0));
    assert_f32_close(entity.get_health(), 0.0);
    assert_eq!(entity.pose(), EntityPose::Dying);
    assert!(!entity.hurt(test_world(), &source, 1.0));
}

#[test]
fn generic_living_hurt_applies_armor_and_absorption() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new_in_world(0.0, 0.0, true, test_world());
    {
        let mut attributes = entity.attributes().lock();
        attributes.set_base_value(vanilla_attributes::ARMOR, 20.0);
        attributes.set_base_value(vanilla_attributes::MAX_ABSORPTION, 3.0);
    }
    entity.set_absorption_amount(3.0);
    let source = DamageSource::environment(&vanilla_damage_types::FIREWORKS);

    assert!(entity.hurt(test_world(), &source, 10.0));

    assert_f32_close(entity.get_health(), 19.0);
    assert_f32_close(entity.get_absorption_amount(), 0.0);
}

#[test]
fn generic_living_hurt_applies_resistance() {
    init_vanilla_registry();
    init_behaviors();
    let entity = LivingFluidTestEntity::new_in_world(0.0, 0.0, true, test_world());
    entity.set_mob_effect(vanilla_mob_effects::RESISTANCE, 0);
    let source = DamageSource::environment(&vanilla_damage_types::FIREWORKS);

    assert!(entity.hurt(test_world(), &source, 10.0));

    assert_f32_close(entity.get_health(), 12.0);
}

#[test]
fn damage_reductions_use_the_retained_attacker_after_removal() {
    init_vanilla_registry();
    let attached_world = cross_world_damage_test_world();
    let explicit_world = test_world();
    assert!(!Arc::ptr_eq(attached_world, explicit_world));

    let attacker_id = 1_750_001;
    let attacker = Arc::new(PigEntity::new(
        &vanilla_entities::PIG,
        attacker_id,
        DVec3::ZERO,
        Arc::downgrade(attached_world),
    ));
    let mut mace = ItemStack::new(&vanilla_items::MACE);
    mace.set_enchantments(&[(Identifier::vanilla_static("breach"), 4)], false);
    attacker
        .living_base()
        .equipment()
        .lock()
        .set(EquipmentSlot::MainHand, mace);
    let attacker: SharedEntity = attacker;
    let registration = attached_world
        .entity_manager()
        .add_live_entity(Arc::clone(&attacker), EntityOwnership::External);
    assert!(registration.is_ok());

    let victim = LivingFluidTestEntity::new_in_world(0.0, 0.0, true, attached_world);
    victim
        .attributes()
        .lock()
        .set_base_value(vanilla_attributes::ARMOR, 20.0);
    let source = DamageSource::direct(&vanilla_damage_types::MOB_ATTACK, Arc::clone(&attacker));

    let removed = attached_world
        .entity_manager()
        .remove_live_entity(attacker_id, RemovalReason::Discarded);
    assert!(removed.is_some());
    attacker.set_removed(RemovalReason::Discarded);
    let damage_applied = victim.hurt(explicit_world, &source, 10.0);
    let health = victim.get_health();

    assert!(damage_applied);
    assert_f32_close(health, 10.0);
}

#[test]
fn generic_living_hurt_applies_damage_protection_enchantments() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new_in_world(0.0, 0.0, true, test_world());
    let mut boots = ItemStack::new(&vanilla_items::DIAMOND_BOOTS);
    boots.set_enchantments(&[(Identifier::vanilla_static("protection"), 4)], false);
    entity.equip(EquipmentSlot::Feet, boots);
    let source = DamageSource::environment(&vanilla_damage_types::FIREWORKS);

    assert!(entity.hurt(test_world(), &source, 10.0));

    let expected_health = 20.0_f32 - 10.0_f32 * (1.0 - 4.0_f32 / 25.0);
    assert_eq!(entity.get_health().to_bits(), expected_health.to_bits());
}

#[test]
fn generic_living_default_does_not_damage_armor_equipment() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new_in_world(0.0, 0.0, true, test_world());
    entity.equip(
        EquipmentSlot::Chest,
        ItemStack::new(&vanilla_items::DIAMOND_CHESTPLATE),
    );
    let source = DamageSource::environment(&vanilla_damage_types::FIREWORKS);

    assert!(entity.hurt(test_world(), &source, 10.0));

    entity.with_equipment_slot(EquipmentSlot::Chest, &mut |item| {
        assert_eq!(item.get_damage_value(), 0);
    });
}

#[test]
fn generic_living_hurt_applies_source_position_knockback() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new_in_world(0.0, 0.0, true, test_world());
    entity.set_on_ground(true);
    let source = DamageSource::environment(&vanilla_damage_types::PLAYER_ATTACK)
        .with_source_position(DVec3::new(1.0, 0.0, 0.0));

    assert!(entity.hurt(test_world(), &source, 4.0));

    assert_vec3_close(
        entity.velocity(),
        DVec3::new(-DAMAGE_KNOCKBACK_POWER, 0.4, 0.0),
    );
    assert!(entity.needs_velocity_sync());
}

#[test]
fn try_as_dyn_exposes_living_entity_behavior() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new(0.0, 0.0, true);
    let entity_ref: &dyn Entity = &entity;
    let Some(living) = entity_ref.as_living_entity() else {
        panic!("living test entity did not expose LivingEntity behavior");
    };

    assert_f32_close(living.get_health(), 20.0);

    let non_living = PushableTestEntity::shared(2, DVec3::ZERO);
    assert!(non_living.as_living_entity().is_none());
}

#[test]
fn head_yaw_uses_living_head_rotation_only() {
    init_vanilla_registry();
    let living = LivingFluidTestEntity::new(0.0, 0.0, true);
    living.set_rotation((35.0, 0.0));
    living.set_y_head_rot(120.0);

    assert_f32_close(Entity::head_yaw(&living), 120.0);

    let non_living = PushableTestEntity::shared(2, DVec3::ZERO);
    non_living.set_rotation((35.0, 0.0));
    assert_f32_close(non_living.head_yaw(), 0.0);
}

#[test]
fn enchantment_attribute_modifiers_stack_per_matching_slot() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new(0.0, 0.0, true);
    let resistance = |entity: &LivingFluidTestEntity| {
        entity
            .attributes()
            .lock()
            .required_value(vanilla_attributes::EXPLOSION_KNOCKBACK_RESISTANCE)
    };
    let base = resistance(&entity);
    let blast_protection = |item, level| {
        let mut stack = ItemStack::new(item);
        stack.set_enchantments(
            &[(Identifier::vanilla_static("blast_protection"), level)],
            false,
        );
        stack
    };

    entity.equip(
        EquipmentSlot::Head,
        blast_protection(&vanilla_items::DIAMOND_HELMET, 2),
    );
    entity.equip(
        EquipmentSlot::Chest,
        blast_protection(&vanilla_items::DIAMOND_CHESTPLATE, 1),
    );
    // Blast Protection only applies in armor slots.
    entity.equip(
        EquipmentSlot::MainHand,
        blast_protection(&vanilla_items::DIAMOND_SWORD, 4),
    );
    for slot in [
        EquipmentSlot::Head,
        EquipmentSlot::Chest,
        EquipmentSlot::MainHand,
    ] {
        LivingEntity::refresh_equipment_attribute_modifiers(&entity, slot);
    }

    let level_one = f64::from(0.15_f32);
    let level_two = f64::from(0.3_f32);
    assert!((resistance(&entity) - (base + level_two + level_one)).abs() < 1.0e-9);

    entity.equip(EquipmentSlot::Head, ItemStack::empty());
    LivingEntity::refresh_equipment_attribute_modifiers(&entity, EquipmentSlot::Head);

    assert!((resistance(&entity) - (base + level_one)).abs() < 1.0e-9);
}

#[test]
fn living_equipment_attribute_modifiers_refresh_for_slot() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new(0.0, 0.0, true);
    let (base_armor, base_toughness) = {
        let attributes = entity.attributes().lock();
        (
            attributes.required_value(vanilla_attributes::ARMOR),
            attributes.required_value(vanilla_attributes::ARMOR_TOUGHNESS),
        )
    };

    entity.equip(
        EquipmentSlot::Head,
        ItemStack::new(&vanilla_items::DIAMOND_HELMET),
    );
    LivingEntity::refresh_equipment_attribute_modifiers(&entity, EquipmentSlot::Head);

    {
        let attributes = entity.attributes().lock();
        assert_eq!(
            attributes
                .required_value(vanilla_attributes::ARMOR)
                .to_bits(),
            (base_armor + 3.0).to_bits()
        );
        assert_eq!(
            attributes
                .required_value(vanilla_attributes::ARMOR_TOUGHNESS)
                .to_bits(),
            (base_toughness + 2.0).to_bits()
        );
    }

    entity.equip(EquipmentSlot::Head, ItemStack::empty());
    LivingEntity::refresh_equipment_attribute_modifiers(&entity, EquipmentSlot::Head);

    let attributes = entity.attributes().lock();
    assert_eq!(
        attributes
            .required_value(vanilla_attributes::ARMOR)
            .to_bits(),
        base_armor.to_bits()
    );
    assert_eq!(
        attributes
            .required_value(vanilla_attributes::ARMOR_TOUGHNESS)
            .to_bits(),
        base_toughness.to_bits()
    );
}

#[test]
fn generic_living_hurt_respects_no_knockback_damage_tag() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new_in_world(0.0, 0.0, true, test_world());
    entity.set_on_ground(true);
    entity.set_velocity(DVec3::new(0.2, 0.3, -0.1));
    let initial_velocity = entity.velocity();
    let source = DamageSource::environment(&vanilla_damage_types::DROWN)
        .with_source_position(DVec3::new(1.0, 0.0, 0.0));

    assert!(entity.hurt(test_world(), &source, 4.0));

    assert_vec3_close(entity.velocity(), initial_velocity);
    assert!(!entity.needs_velocity_sync());
}

#[test]
fn generic_living_hurt_scales_knockback_by_resistance() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new_in_world(0.0, 0.0, true, test_world());
    entity.set_on_ground(true);
    entity
        .attributes()
        .lock()
        .set_base_value(vanilla_attributes::KNOCKBACK_RESISTANCE, 0.5);
    let source = DamageSource::environment(&vanilla_damage_types::PLAYER_ATTACK)
        .with_source_position(DVec3::new(1.0, 0.0, 0.0));

    assert!(entity.hurt(test_world(), &source, 4.0));

    assert_vec3_close(
        entity.velocity(),
        DVec3::new(
            -DAMAGE_KNOCKBACK_POWER * 0.5,
            DAMAGE_KNOCKBACK_POWER * 0.5,
            0.0,
        ),
    );
}

#[test]
fn full_damage_starts_the_vanilla_hurt_animation_timer() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new_in_world(0.0, 0.0, true, test_world());
    let source = DamageSource::environment(&vanilla_damage_types::GENERIC);
    assert_eq!(entity.hurt_time(), 0);

    assert!(entity.hurt(test_world(), &source, 4.0));

    // Vanilla `LivingEntity.hurtServer` sets `hurtTime = hurtDuration = 10` only on
    // the branch that applies the full damage amount.
    assert_eq!(entity.hurt_time(), HURT_DURATION_TICKS);
    assert_eq!(entity.living_base().hurt_duration(), HURT_DURATION_TICKS);
}

#[test]
fn hurt_time_counts_down_in_the_living_base_tick() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new_in_world(0.0, 0.0, true, test_world());
    let source = DamageSource::environment(&vanilla_damage_types::GENERIC);
    assert!(entity.hurt(test_world(), &source, 4.0));

    // Players override `tick_living_entity` but still run the living base tick,
    // like vanilla `LivingEntity.baseTick`.
    for _ in 0..HURT_DURATION_TICKS {
        entity.base_tick_living_entity();
    }

    assert_eq!(entity.hurt_time(), 0);
    entity.base_tick_living_entity();
    assert_eq!(entity.hurt_time(), 0, "the counter must not go negative");
}

#[test]
fn partial_damage_within_the_cooldown_leaves_hurt_time_alone() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new_in_world(0.0, 0.0, true, test_world());
    let source = DamageSource::environment(&vanilla_damage_types::GENERIC);
    assert!(entity.hurt(test_world(), &source, 4.0));
    for _ in 0..4 {
        entity.living_base().decrement_hurt_time();
    }
    let remaining = entity.hurt_time();

    // A larger hit inside the invulnerability window takes the partial-damage
    // branch, which vanilla does not re-animate.
    assert!(entity.hurt(test_world(), &source, 6.0));

    assert_eq!(entity.hurt_time(), remaining);
}

#[test]
fn death_side_effects_run_only_once() {
    init_vanilla_registry();
    let entity = LivingFluidTestEntity::new_in_world(0.0, 0.0, true, test_world()).with_health(3.0);
    let source = DamageSource::environment(&vanilla_damage_types::GENERIC);
    assert!(!entity.living_base().is_death_processed());

    assert!(entity.hurt(test_world(), &source, 4.0));

    assert!(entity.living_base().is_death_processed());
    assert_eq!(entity.pose(), EntityPose::Dying);

    // `die` claims the death atomically, so a second call cannot re-run the side
    // effects. Whether a subclass hook keeps the entity alive for an animation is
    // that subclass's own contract, tested with it.
    entity.set_pose(EntityPose::Standing);
    entity.die(&source);
    assert_eq!(entity.pose(), EntityPose::Standing);
}

#[test]
fn lethal_hurts_consume_main_hand_totem_then_off_hand_totem() {
    init_vanilla_registry();
    init_behaviors();
    let entity = LivingFluidTestEntity::new_in_world(0.0, 0.0, true, test_world()).with_health(3.0);
    for slot in [EquipmentSlot::MainHand, EquipmentSlot::OffHand] {
        entity.with_equipment_slot_mut(slot, &mut |stack| {
            *stack = ItemStack::new(&vanilla_items::TOTEM_OF_UNDYING);
        });
    }
    let source = DamageSource::environment(&vanilla_damage_types::GENERIC);

    assert!(entity.hurt(test_world(), &source, 4.0));
    assert_f32_close(entity.get_health(), 1.0);
    assert!(!entity.has_item_in_slot(EquipmentSlot::MainHand));
    assert!(entity.has_item_in_slot(EquipmentSlot::OffHand));
    assert!(entity.has_mob_effect(vanilla_mob_effects::REGENERATION));

    for _ in 0..10 {
        entity.living_base().decrement_invulnerable_time();
    }
    let absorbed_and_lethal = entity.get_absorption_amount() + 4.0;
    assert!(entity.hurt(test_world(), &source, absorbed_and_lethal));
    assert_f32_close(entity.get_health(), 1.0);
    assert!(!entity.has_item_in_slot(EquipmentSlot::OffHand));
    assert_ne!(entity.pose(), EntityPose::Dying);
}

#[test]
fn localized_death_message_matches_vanilla_argument_shapes() {
    init_vanilla_registry();
    init_behaviors();
    let world = test_world();
    let attacker = Arc::new(LivingFluidTestEntity::new_in_world(0.0, 0.0, true, world));
    let victim = Arc::new(LivingFluidTestEntity::new_in_world(0.0, 0.0, true, world));
    let attacker_ref: SharedEntity = Arc::<LivingFluidTestEntity>::clone(&attacker);

    victim.set_last_hurt_by_mob(Some(&attacker_ref));
    let message = DamageSource::environment(&vanilla_damage_types::GENERIC)
        .get_localized_death_message(victim.as_ref());
    assert_translated_death_message(&message, "death.attack.generic.player", 2);

    let source = DamageSource::direct(&vanilla_damage_types::MOB_ATTACK, Arc::clone(&attacker_ref));
    let message = source.get_localized_death_message(victim.as_ref());
    assert_translated_death_message(&message, "death.attack.mob", 2);

    let mut named_weapon = ItemStack::new(&vanilla_items::DIAMOND_SWORD);
    named_weapon.set(CUSTOM_NAME, TextComponent::plain("Doom".to_owned()));
    attacker.equip(EquipmentSlot::MainHand, named_weapon);

    let message = source.get_localized_death_message(victim.as_ref());
    assert_translated_death_message(&message, "death.attack.mob.item", 3);
}

fn assert_translated_death_message(
    message: &TextComponent,
    expected_key: &str,
    expected_args: usize,
) {
    let Content::Translate(translated) = &message.content else {
        panic!("expected a translated death message");
    };
    assert_eq!(translated.key.as_ref(), expected_key);
    assert_eq!(
        translated.args.as_ref().map_or(0, |args| args.len()),
        expected_args
    );
}
