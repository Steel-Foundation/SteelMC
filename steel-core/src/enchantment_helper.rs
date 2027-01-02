mod item_in_use;

use std::sync::Arc;

use steel_math::round_f32;
use steel_protocol::packets::game::ExplosionParticlePalette;
use steel_registry::attribute::AttributeRef;
use steel_registry::enchantment::Enchantment;
use steel_registry::enchantment_effect::{
    CrossbowChargingSounds, DamageSourcePredicate, EnchantmentAttributeEffect,
    EnchantmentEffectComponent, EnchantmentEffectRequirements, EnchantmentEntityEffect,
    EnchantmentEntityTarget, EnchantmentExplodeEffect, EnchantmentTarget, EntityPredicate,
    EntityTypePredicate, EntityTypeSpecificPredicate, EntityVehiclePredicate, MobEffectSelection,
};
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::item_stack::ItemStack;
use steel_registry::items::ItemRef;
use steel_registry::particle_type::ParticleData;
use steel_registry::sound_event::{SoundEventHolder, SoundEventRef};
use steel_registry::{
    REGISTRY, RegistryExt, TagRef, TaggedRegistryExt, vanilla_entities, vanilla_items,
};
use steel_utils::random::xoroshiro::Xoroshiro;
use steel_utils::{Identifier, TICKS_PER_SECOND};

use crate::entity::attribute::AttributeModifier;
use crate::entity::damage::DamageSource;
use crate::entity::prelude::*;
use crate::entity::{Entity, Living, MobEffectInstance, SharedEntity};
use crate::inventory::equipment::EquipmentSlot;
use crate::player::Player;
use crate::world::{
    ExplosionInteraction, ExplosionOptions, SimpleExplosionDamageCalculator, World,
};
use item_in_use::EnchantedItemInUse;

mod selection;

#[cfg(test)]
mod explode_tests;

pub(crate) use selection::{EnchantmentInstance, get_enchantment_cost, select_enchantment};

#[derive(Debug, Clone, Copy)]
pub(crate) struct EnchantmentDamageContext<'a> {
    this_entity_type: EntityTypeRef,
    attacker_entity_type: Option<EntityTypeRef>,
    direct_attacker_entity_type: Option<EntityTypeRef>,
    damage_source: &'a DamageSource,
}

impl<'a> EnchantmentDamageContext<'a> {
    #[must_use]
    pub(crate) const fn new(
        this_entity_type: EntityTypeRef,
        attacker_entity_type: Option<EntityTypeRef>,
        direct_attacker_entity_type: Option<EntityTypeRef>,
        damage_source: &'a DamageSource,
    ) -> Self {
        Self {
            this_entity_type,
            attacker_entity_type,
            direct_attacker_entity_type,
            damage_source,
        }
    }

    #[must_use]
    pub(crate) fn from_damage_source(
        this_entity_type: EntityTypeRef,
        damage_source: &'a DamageSource,
    ) -> Self {
        let attacker_entity_type = damage_source
            .causing_entity()
            .map(|entity| entity.entity_type());
        let direct_attacker_entity_type = damage_source
            .direct_entity()
            .map(|entity| entity.entity_type());
        Self::new(
            this_entity_type,
            attacker_entity_type,
            direct_attacker_entity_type,
            damage_source,
        )
    }

    const fn entity_type(self, target: EnchantmentEntityTarget) -> Option<EntityTypeRef> {
        match target {
            EnchantmentEntityTarget::This => Some(self.this_entity_type),
            EnchantmentEntityTarget::Attacker => self.attacker_entity_type,
            EnchantmentEntityTarget::DirectAttacker => self.direct_attacker_entity_type,
        }
    }
}

pub(crate) struct EnchantmentPostAttackContext<'a> {
    victim: &'a SharedEntity,
    attacker: Option<&'a SharedEntity>,
    direct_attacker: Option<&'a SharedEntity>,
    damage_source: &'a DamageSource,
}

impl<'a> EnchantmentPostAttackContext<'a> {
    #[must_use]
    pub(crate) const fn new(victim: &'a SharedEntity, damage_source: &'a DamageSource) -> Self {
        Self {
            victim,
            attacker: damage_source.causing_entity(),
            direct_attacker: damage_source.direct_entity(),
            damage_source,
        }
    }

    /// Resolves vanilla's `ENCHANTED_DAMAGE` loot context entities.
    const fn entity(&self, target: EnchantmentEntityTarget) -> Option<&'a SharedEntity> {
        match target {
            EnchantmentEntityTarget::This => Some(self.victim),
            EnchantmentEntityTarget::Attacker => self.attacker,
            EnchantmentEntityTarget::DirectAttacker => self.direct_attacker,
        }
    }

    fn affected_entity(&self, target: EnchantmentTarget) -> Option<&'a SharedEntity> {
        match target {
            EnchantmentTarget::Attacker => self.attacker,
            EnchantmentTarget::DamagingEntity => self.direct_attacker,
            EnchantmentTarget::Victim => Some(self.victim),
        }
    }
}

/// Whether any of the item's enchantments is in `tag`.
///
/// Vanilla parity: `EnchantmentHelper.hasTag`.
pub(crate) fn has_tag(item: &ItemStack, tag: TagRef<Enchantment>) -> bool {
    item.get_enchantments().is_some_and(|enchantments| {
        enchantments.iter().any(|(key, _)| {
            REGISTRY
                .enchantments
                .by_key(key)
                .is_some_and(|enchantment| REGISTRY.enchantments.is_in_tag(enchantment, tag))
        })
    })
}

pub(crate) fn modify_damage(
    item: &ItemStack,
    context: &EnchantmentDamageContext<'_>,
    damage: f32,
) -> f32 {
    apply_value_effects(item, EnchantmentEffectComponent::Damage, context, damage)
}

pub(crate) fn modify_knockback(
    item: &ItemStack,
    context: &EnchantmentDamageContext<'_>,
    knockback: f32,
) -> f32 {
    apply_value_effects(
        item,
        EnchantmentEffectComponent::Knockback,
        context,
        knockback,
    )
}

pub(crate) fn modify_armor_effectiveness(
    item: &ItemStack,
    context: &EnchantmentDamageContext<'_>,
    armor_fraction: f32,
) -> f32 {
    apply_value_effects(
        item,
        EnchantmentEffectComponent::ArmorEffectiveness,
        context,
        armor_fraction,
    )
}

pub(crate) fn modify_smash_damage_per_fallen_block(
    item: &ItemStack,
    context: &EnchantmentDamageContext<'_>,
    damage: f32,
) -> f32 {
    apply_value_effects(
        item,
        EnchantmentEffectComponent::SmashDamagePerFallenBlock,
        context,
        damage,
    )
}

pub(crate) fn is_immune_to_damage(victim: &Living<'_>, damage_source: &DamageSource) -> bool {
    let context = EnchantmentDamageContext::from_damage_source(victim.entity_type(), damage_source);

    for slot in EquipmentSlot::ALL {
        let mut slot_matches = false;
        victim.with_equipment_slot(slot, &mut |item| {
            slot_matches = item_damage_immunity_matches(item, slot, &context);
        });
        if slot_matches {
            return true;
        }
    }

    false
}

pub(crate) fn get_damage_protection(victim: &Living<'_>, damage_source: &DamageSource) -> f32 {
    let context = EnchantmentDamageContext::from_damage_source(victim.entity_type(), damage_source);
    let mut protection = 0.0;

    for slot in EquipmentSlot::ALL {
        victim.with_equipment_slot(slot, &mut |item| {
            protection = apply_value_effects_for_slot(
                item,
                Some(slot),
                EnchantmentEffectComponent::DamageProtection,
                &context,
                protection,
            );
        });
    }

    protection
}

pub(crate) fn do_post_attack_effects_from_item(
    world: &World,
    item: &ItemStack,
    context: &EnchantmentPostAttackContext<'_>,
) {
    let mut item = item.copy_with_count(item.count());
    let _ = apply_post_attack_effects(
        world,
        &mut EnchantedItemInUse::Stack(&mut item),
        Some(EquipmentSlot::MainHand),
        EnchantmentTarget::Attacker,
        context,
    );
}

/// Runs post-attack enchantment effects, crediting the living attacker's weapon;
/// without a living attacker only the victim's equipment reacts.
pub(crate) fn do_post_attack_effects(
    world: &World,
    victim: &(impl Entity + ?Sized),
    context: &EnchantmentPostAttackContext<'_>,
) {
    let mut weapon = None;
    if let Some(attacker) = context
        .attacker
        .filter(|attacker| attacker.is_type::<Living<'_>>())
    {
        attacker.with_weapon_item(&mut |item| {
            weapon = item.map(|stack| stack.copy_with_count(stack.count()));
        });
    }
    do_post_attack_effects_with_item_source(world, victim, weapon, context);
}

pub(crate) fn do_post_attack_effects_with_item_source(
    world: &World,
    victim: &(impl Entity + ?Sized),
    source: Option<ItemStack>,
    context: &EnchantmentPostAttackContext<'_>,
) {
    do_post_attack_effects_with_item_source_on_break(world, victim, source, context, None);
}

pub(crate) fn do_post_attack_effects_with_item_source_on_break(
    world: &World,
    victim: &(impl Entity + ?Sized),
    source: Option<ItemStack>,
    context: &EnchantmentPostAttackContext<'_>,
    attackerless_on_break: Option<&dyn Fn(&ItemStack)>,
) {
    if let Some(living_victim) = victim.cast::<Living<'_>>() {
        for slot in EquipmentSlot::ALL {
            let mut item = EnchantedItemInUse::Equipped {
                owner: &living_victim,
                slot,
            };
            let mut item_ref = &*vanilla_items::AIR;
            item.with_item(&mut |stack| item_ref = stack.item);
            let item_broke = apply_post_attack_effects(
                world,
                &mut item,
                Some(slot),
                EnchantmentTarget::Victim,
                context,
            );
            if item_broke {
                living_victim.on_equipped_item_broken(item_ref, slot);
            }
        }
    }
    let Some(mut source) = source else {
        return;
    };
    let attacker = context
        .attacker
        .and_then(|entity| entity.cast::<Living<'_>>());
    if attacker.is_none() && attackerless_on_break.is_none() {
        return;
    }

    let source_item = source.item;
    let source_broke = apply_post_attack_effects(
        world,
        &mut EnchantedItemInUse::Stack(&mut source),
        attacker.is_some().then_some(EquipmentSlot::MainHand),
        EnchantmentTarget::Attacker,
        context,
    );
    if !source_broke {
        return;
    }

    if let Some(attacker) = attacker {
        attacker.on_equipped_item_broken(source_item, EquipmentSlot::MainHand);
    } else if let Some(on_break) = attackerless_on_break {
        on_break(&source);
    }
}

fn for_each_enchantment(item: &ItemStack, mut visitor: impl FnMut(&'static Enchantment, i32)) {
    let Some(enchantments) = item.get_enchantments() else {
        return;
    };
    for (key, level) in enchantments.iter() {
        let Some(enchantment) = REGISTRY.enchantments.by_key(key) else {
            continue;
        };
        visitor(enchantment, *level as i32);
    }
}

pub(crate) fn get_trident_return_to_owner_acceleration(
    weapon: &ItemStack,
    trident: &dyn Entity,
) -> i32 {
    let value = process_value_effects(
        weapon,
        EnchantmentEffectComponent::TridentReturnAcceleration,
        0.0,
        |requirements, level| entity_requirements_match(Some(requirements), trident, level),
    );
    // Java truncates with MutableFloat.intValue().
    (value as i32).max(0)
}

pub(crate) fn get_trident_spin_attack_strength(trident: &ItemStack) -> f32 {
    let mut random = Xoroshiro::from_entropy();
    trident.apply_unconditional_enchantment_value_effects_with_random(
        EnchantmentEffectComponent::TridentSpinAttackStrength,
        0.0,
        &mut random,
    )
}

pub(crate) fn get_trident_sound(trident: &ItemStack) -> Option<SoundEventRef> {
    pick_highest_level(trident, |enchantment| enchantment.effects.trident_sound).copied()
}

/// Picks the effect list of the highest-level enchantment and indexes it by level.
fn pick_highest_level<T>(
    item: &ItemStack,
    effects: impl Fn(&'static Enchantment) -> &'static [T],
) -> Option<&'static T> {
    let mut picked: Option<(&'static [T], i32)> = None;
    for_each_enchantment(item, |enchantment, level| {
        if level == 0 {
            return;
        }
        let candidates = effects(enchantment);
        if candidates.is_empty() {
            return;
        }
        if picked.is_none_or(|(_, best)| best < level) {
            picked = Some((candidates, level));
        }
    });

    let (candidates, level) = picked?;
    candidates.get(((level - 1) as usize).min(candidates.len() - 1))
}

pub(crate) fn modify_crossbow_charging_time(crossbow: &ItemStack, time: f32) -> f32 {
    crossbow
        .apply_unconditional_enchantment_value_effects(
            EnchantmentEffectComponent::CrossbowChargeTime,
            time,
        )
        .max(0.0)
}

pub(crate) fn get_crossbow_charging_sounds(
    crossbow: &ItemStack,
) -> Option<&'static CrossbowChargingSounds> {
    pick_highest_level(crossbow, |enchantment| {
        enchantment.effects.crossbow_charging_sounds
    })
}

pub(crate) fn process_ammo_use(weapon: &ItemStack, ammo: &ItemStack, amount: i32) -> i32 {
    process_value_effects(
        weapon,
        EnchantmentEffectComponent::AmmoUse,
        amount as f32,
        |requirements, _| requirements.matches_item_context(ammo.item) == Some(true),
    ) as i32
}

pub(crate) fn process_projectile_count(
    weapon: &ItemStack,
    shooter: &dyn Entity,
    count: i32,
) -> i32 {
    let value = process_value_effects(
        weapon,
        EnchantmentEffectComponent::ProjectileCount,
        count as f32,
        |requirements, level| entity_requirements_match(Some(requirements), shooter, level),
    );
    (value as i32).max(0)
}

pub(crate) fn process_projectile_spread(
    weapon: &ItemStack,
    shooter: &dyn Entity,
    angle: f32,
) -> f32 {
    process_value_effects(
        weapon,
        EnchantmentEffectComponent::ProjectileSpread,
        angle,
        |requirements, level| entity_requirements_match(Some(requirements), shooter, level),
    )
    .max(0.0)
}

pub(crate) fn get_piercing_count(weapon: &ItemStack, ammo: &ItemStack) -> i32 {
    let value = process_value_effects(
        weapon,
        EnchantmentEffectComponent::ProjectilePiercing,
        0.0,
        |requirements, _| requirements.matches_item_context(ammo.item) == Some(true),
    );
    (value as i32).max(0)
}

/// Applies matching value effects in enchantment order.
fn process_value_effects(
    item: &ItemStack,
    component: EnchantmentEffectComponent,
    input: f32,
    mut requirements_match: impl FnMut(&'static EnchantmentEffectRequirements, i32) -> bool,
) -> f32 {
    let mut random = None;
    let mut value = input;

    for_each_enchantment(item, |enchantment, level| {
        if level == 0 {
            return;
        }
        for effect in enchantment.effects.value_effects(component) {
            if let Some(requirements) = effect.requirements
                && !requirements_match(requirements, level)
            {
                continue;
            }

            let effect = &effect.effect;

            value = effect
                .process_without_random(level, value)
                .unwrap_or_else(|| {
                    let random = random.get_or_insert_with(Xoroshiro::from_entropy);
                    effect.process_with_random(level, random, value)
                });
        }
    });

    value
}

/// Visits the `minecraft:attributes` modifiers an item's enchantments grant in `slot`.
pub(crate) fn for_each_modifier(
    item: &ItemStack,
    slot: EquipmentSlot,
    consumer: &mut dyn FnMut(AttributeRef, AttributeModifier),
) {
    for_each_enchantment(item, |enchantment, level| {
        if !enchantment.matching_slot(slot) {
            return;
        }
        for effect in enchantment.effects.attributes {
            consumer(effect.attribute, effect.get_modifier(level, slot));
        }
    });
}

/// Steel-core methods for registry attribute effects; `AttributeModifier` lives
/// in `steel-core`, so `getModifier` cannot be an inherent registry method.
trait EnchantmentAttributeEffectExt {
    /// Suffixes the id with the slot name so the same enchantment on several
    /// equipment pieces stacks.
    fn get_modifier(&self, level: i32, slot: EquipmentSlot) -> AttributeModifier;
}

impl EnchantmentAttributeEffectExt for EnchantmentAttributeEffect {
    fn get_modifier(&self, level: i32, slot: EquipmentSlot) -> AttributeModifier {
        AttributeModifier {
            id: Identifier::new(
                self.id.namespace.clone(),
                format!("{}/{}", self.id.path, slot.name()),
            ),
            amount: f64::from(self.amount.calculate(level)),
            operation: self.operation,
        }
    }
}

fn apply_value_effects(
    item: &ItemStack,
    component: EnchantmentEffectComponent,
    context: &EnchantmentDamageContext<'_>,
    input: f32,
) -> f32 {
    apply_value_effects_for_slot(item, None, component, context, input)
}

fn apply_value_effects_for_slot(
    item: &ItemStack,
    slot: Option<EquipmentSlot>,
    component: EnchantmentEffectComponent,
    context: &EnchantmentDamageContext<'_>,
    input: f32,
) -> f32 {
    if slot.is_some() && item.is_empty() {
        return input;
    }

    let mut value = input;
    for_each_enchantment(item, |enchantment, level| {
        if slot.is_some_and(|slot| !enchantment.matching_slot(slot)) {
            return;
        }
        for effect in enchantment.effects.value_effects(component) {
            if !requirements_match(effect.requirements, context) {
                continue;
            }
            if let Some(updated) = effect.effect.process_without_random(level, value) {
                value = updated;
            }
        }

        let Some(effect) = enchantment.effects.single_value_effect(component) else {
            return;
        };
        if let Some(updated) = effect.process_without_random(level, value) {
            value = updated;
        }
    });

    value
}

fn item_damage_immunity_matches(
    item: &ItemStack,
    slot: EquipmentSlot,
    context: &EnchantmentDamageContext<'_>,
) -> bool {
    if item.is_empty() {
        return false;
    }

    let mut matches = false;
    for_each_enchantment(item, |enchantment, _level| {
        if matches || !enchantment.matching_slot(slot) {
            return;
        }
        matches = enchantment
            .effects
            .damage_immunity
            .iter()
            .any(|effect| requirements_match(effect.requirements, context));
    });

    matches
}

fn apply_post_attack_effects(
    world: &World,
    item: &mut EnchantedItemInUse<'_>,
    slot: Option<EquipmentSlot>,
    enchanted_target: EnchantmentTarget,
    context: &EnchantmentPostAttackContext<'_>,
) -> bool {
    let mut enchantments = None;
    item.with_item(&mut |stack| {
        if slot.is_none() || !stack.is_empty() {
            enchantments = stack.get_enchantments().cloned();
        }
    });
    let Some(enchantments) = enchantments else {
        return false;
    };
    let mut enchanted_item_broke = false;

    for (key, level) in enchantments.iter() {
        let Some(enchantment) = REGISTRY.enchantments.by_key(key) else {
            continue;
        };
        if slot.is_some_and(|slot| !enchantment.matching_slot(slot)) {
            continue;
        }
        let level = *level as i32;

        for effect in enchantment.effects.post_attack {
            if effect.enchanted != enchanted_target {
                continue;
            }
            let Some(enchanted_entity) = context.affected_entity(enchanted_target) else {
                continue;
            };
            if !post_attack_requirements_match(effect.requirements, context, level) {
                continue;
            }
            let Some(affected_entity) = context.affected_entity(effect.affected) else {
                continue;
            };
            enchanted_item_broke |= apply_entity_effect(
                world,
                &effect.effect,
                level,
                affected_entity.as_ref(),
                Some(enchanted_entity),
                item,
            );
        }
    }

    enchanted_item_broke
}

/// Applies projectile-spawned effects after the projectile has been handed to the
/// world. Returns whether an effect broke the item.
pub(crate) fn on_projectile_spawned(
    world: &World,
    weapon: &mut ItemStack,
    projectile: &dyn Entity,
    owner: Option<&SharedEntity>,
) -> bool {
    let Some(enchantments) = weapon.get_enchantments() else {
        return false;
    };
    let enchantments = enchantments
        .iter()
        .filter_map(|(key, level)| {
            REGISTRY
                .enchantments
                .by_key(key)
                .map(|enchantment| (enchantment, *level))
        })
        .collect::<Vec<_>>();

    let mut broke = false;
    for (enchantment, level) in enchantments {
        let level = level as i32;
        for effect in enchantment.effects.projectile_spawned {
            if entity_requirements_match(effect.requirements, projectile, level) {
                broke |= apply_entity_effect(
                    world,
                    &effect.effect,
                    level,
                    projectile,
                    owner,
                    &mut EnchantedItemInUse::Stack(weapon),
                );
            }
        }
    }

    broke
}

pub(crate) fn do_post_piercing_attack_effects(world: &World, user: &Living<'_>) {
    let mut weapon = None;
    user.with_weapon_item(&mut |item| {
        weapon = item.map(|stack| stack.copy_with_count(stack.count()));
    });

    let Some(weapon) = weapon else {
        return;
    };

    let weapon_slot = if user.is_auto_spin_attack() {
        user.living_base()
            .auto_spin_attack_hand()
            .map_or(EquipmentSlot::MainHand, EquipmentSlot::from)
    } else {
        EquipmentSlot::MainHand
    };

    let item_ref = weapon.item();

    for_each_enchantment(&weapon, |enchantment, level| {
        if !enchantment.matching_slot(EquipmentSlot::MainHand) {
            return;
        }

        for effect in enchantment.effects.post_piercing_attack {
            if !entity_requirements_match(effect.requirements, user.entity(), level) {
                continue;
            }

            if apply_post_piercing_entity_effect(
                world,
                &effect.effect,
                level,
                user,
                weapon_slot,
                item_ref,
            ) {
                user.on_equipped_item_broken(item_ref, EquipmentSlot::MainHand);
            }
        }
    });
}

fn apply_entity_effect(
    world: &World,
    effect: &EnchantmentEntityEffect,
    level: i32,
    entity: &dyn Entity,
    enchanted_entity: Option<&SharedEntity>,
    enchanted_item: &mut EnchantedItemInUse<'_>,
) -> bool {
    if !entity_effect_is_supported(effect) {
        return false;
    }

    apply_supported_entity_effect(
        world,
        effect,
        level,
        entity,
        enchanted_entity,
        enchanted_item,
    )
}

fn entity_effect_is_supported(effect: &EnchantmentEntityEffect) -> bool {
    match effect {
        EnchantmentEntityEffect::AllOf(effects) => effects
            .iter()
            .all(|effect| entity_effect_is_supported(effect)),
        EnchantmentEntityEffect::ApplyExhaustion { .. }
        | EnchantmentEntityEffect::ApplyImpulse { .. }
        | EnchantmentEntityEffect::PlaySound { .. }
        | EnchantmentEntityEffect::Unsupported { .. } => false,
        EnchantmentEntityEffect::ChangeItemDamage { .. }
        | EnchantmentEntityEffect::DamageEntity { .. }
        | EnchantmentEntityEffect::Ignite { .. }
        | EnchantmentEntityEffect::Explode(_) => true,
        EnchantmentEntityEffect::ApplyMobEffect { to_apply, .. } => {
            matches!(to_apply, MobEffectSelection::Single(_))
        }
    }
}

fn apply_supported_entity_effect(
    world: &World,
    effect: &EnchantmentEntityEffect,
    level: i32,
    entity: &dyn Entity,
    enchanted_entity: Option<&SharedEntity>,
    enchanted_item: &mut EnchantedItemInUse<'_>,
) -> bool {
    match effect {
        EnchantmentEntityEffect::AllOf(effects) => {
            let mut enchanted_item_broke = false;
            for effect in *effects {
                enchanted_item_broke |= apply_supported_entity_effect(
                    world,
                    effect,
                    level,
                    entity,
                    enchanted_entity,
                    enchanted_item,
                );
            }
            enchanted_item_broke
        }
        EnchantmentEntityEffect::ChangeItemDamage { amount } => {
            let amount = amount.calculate(level) as i32;
            let has_infinite_materials = enchanted_entity
                .and_then(|entity| entity.cast::<Living<'_>>())
                .is_some_and(|living| living.has_infinite_materials());
            enchanted_item.hurt_and_break(amount, has_infinite_materials)
        }
        EnchantmentEntityEffect::DamageEntity {
            min_damage,
            max_damage,
            damage_type,
        } => {
            let min_damage = min_damage.calculate(level);
            let max_damage = max_damage.calculate(level);
            let damage = random_between(min_damage, max_damage);
            let source = match enchanted_entity {
                Some(entity) => DamageSource::direct(damage_type, Arc::clone(entity)),
                None => DamageSource::environment(damage_type),
            };
            entity.hurt(world, &source, damage);
            false
        }
        EnchantmentEntityEffect::Ignite { duration } => {
            let ticks = (duration.calculate(level) * TICKS_PER_SECOND as f32).floor() as i32;
            entity.ignite_for_ticks(ticks);
            false
        }
        EnchantmentEntityEffect::ApplyMobEffect {
            to_apply: MobEffectSelection::Single(effect),
            min_duration,
            max_duration,
            min_amplifier,
            max_amplifier,
        } => {
            let Some(living) = entity.cast::<Living<'_>>() else {
                return false;
            };
            let min_duration = min_duration.calculate(level);
            let max_duration = max_duration.calculate(level);
            let min_amplifier = min_amplifier.calculate(level);
            let max_amplifier = max_amplifier.calculate(level);
            let duration_seconds = random_between(min_duration, max_duration);
            let amplifier = random_between(min_amplifier, max_amplifier);
            let duration_ticks = round_f32(duration_seconds * TICKS_PER_SECOND as f32);
            let amplifier = round_f32(amplifier).max(0);
            living.add_mob_effect(MobEffectInstance::with_duration(
                effect,
                duration_ticks,
                amplifier,
            ));
            false
        }
        EnchantmentEntityEffect::Explode(explode) => {
            explode_at(explode, level, entity);
            false
        }
        EnchantmentEntityEffect::ApplyMobEffect { .. }
        | EnchantmentEntityEffect::ApplyExhaustion { .. }
        | EnchantmentEntityEffect::ApplyImpulse { .. }
        | EnchantmentEntityEffect::PlaySound { .. }
        | EnchantmentEntityEffect::Unsupported { .. } => false,
    }
}

fn apply_post_piercing_entity_effect(
    world: &World,
    effect: &EnchantmentEntityEffect,
    level: i32,
    user: &Living<'_>,
    weapon_slot: EquipmentSlot,
    weapon_item: ItemRef,
) -> bool {
    if !post_piercing_entity_effect_is_supported(effect) {
        return false;
    }

    apply_supported_post_piercing_entity_effect(
        world,
        effect,
        level,
        user,
        weapon_slot,
        weapon_item,
    )
}

fn post_piercing_entity_effect_is_supported(effect: &EnchantmentEntityEffect) -> bool {
    match effect {
        EnchantmentEntityEffect::AllOf(effects) => effects
            .iter()
            .all(|effect| post_piercing_entity_effect_is_supported(effect)),
        EnchantmentEntityEffect::ChangeItemDamage { .. }
        | EnchantmentEntityEffect::ApplyExhaustion { .. }
        | EnchantmentEntityEffect::Ignite { .. } => true,
        EnchantmentEntityEffect::PlaySound { sounds, .. } => !sounds.is_empty(),
        EnchantmentEntityEffect::ApplyImpulse { direction, .. } => {
            direction.x == 0.0 && direction.y == 0.0
        }
        EnchantmentEntityEffect::ApplyMobEffect { to_apply, .. } => {
            matches!(to_apply, MobEffectSelection::Single(_))
        }
        EnchantmentEntityEffect::DamageEntity { .. }
        | EnchantmentEntityEffect::Explode(_)
        | EnchantmentEntityEffect::Unsupported { .. } => false,
    }
}

fn apply_supported_post_piercing_entity_effect(
    world: &World,
    effect: &EnchantmentEntityEffect,
    level: i32,
    user: &Living<'_>,
    weapon_slot: EquipmentSlot,
    weapon_item: ItemRef,
) -> bool {
    match effect {
        EnchantmentEntityEffect::AllOf(effects) => {
            let mut enchanted_item_broke = false;

            for effect in *effects {
                enchanted_item_broke |= apply_supported_post_piercing_entity_effect(
                    world,
                    effect,
                    level,
                    user,
                    weapon_slot,
                    weapon_item,
                );
            }

            enchanted_item_broke
        }
        EnchantmentEntityEffect::ChangeItemDamage { amount } => {
            let amount = amount.calculate(level) as i32;
            let has_infinite_materials = user.has_infinite_materials();
            let mut item_broke = false;

            user.with_equipment_slot_mut(weapon_slot, &mut |stack| {
                if stack.item() == weapon_item {
                    item_broke = stack.hurt_and_break(amount, has_infinite_materials);
                }
            });

            item_broke
        }
        EnchantmentEntityEffect::ApplyExhaustion { amount } => {
            if let Some(player) = user.cast::<Player>() {
                player.cause_food_exhaustion(amount.calculate(level));
            }
            false
        }
        EnchantmentEntityEffect::ApplyImpulse {
            direction,
            coordinate_scale,
            magnitude,
        } => {
            let impulse = (user.look_angle() * direction.z)
                * *coordinate_scale
                * f64::from(magnitude.calculate(level));
            user.push_impulse(impulse);
            user.apply_post_impulse_grace_time(10);
            false
        }
        EnchantmentEntityEffect::PlaySound {
            sounds,
            volume,
            pitch,
        } => {
            let index = (level - 1).clamp(0, sounds.len() as i32 - 1) as usize;
            user.play_sound(sounds[index], *volume, *pitch);
            false
        }
        EnchantmentEntityEffect::Ignite { .. } | EnchantmentEntityEffect::ApplyMobEffect { .. } => {
            let mut ignored_item = ItemStack::empty();
            apply_supported_entity_effect(
                world,
                effect,
                level,
                user.entity(),
                None,
                &mut EnchantedItemInUse::Stack(&mut ignored_item),
            )
        }
        EnchantmentEntityEffect::DamageEntity { .. }
        | EnchantmentEntityEffect::Explode(_)
        | EnchantmentEntityEffect::Unsupported { .. } => false,
    }
}

fn explode_at(effect: &EnchantmentExplodeEffect, level: i32, entity: &dyn Entity) {
    let Some(world) = entity.level() else {
        return;
    };
    let source = if effect.attribute_to_user {
        let Some(source) = entity.shared() else {
            return;
        };
        Some(source)
    } else {
        None
    };
    let position = entity.position() + effect.offset;
    let damage_source = effect.damage_type.map(|damage_type| match &source {
        Some(source) => DamageSource::direct(damage_type, Arc::clone(source)),
        None => DamageSource::environment(damage_type).with_source_position(position),
    });
    let calculator = SimpleExplosionDamageCalculator::new(
        effect.block_interaction != ExplosionInteraction::None,
        effect.damage_type.is_some(),
        effect
            .knockback_multiplier
            .map(|multiplier| multiplier.calculate(level)),
        effect.immune_blocks,
    );

    let mut options = ExplosionOptions::new(
        position,
        effect.radius.calculate(level).max(0.0),
        effect.block_interaction,
    );
    options.source = source;
    options.damage_source = damage_source;
    options.damage_calculator = Some(&calculator);
    options.immutable_block_calculator = Some(&calculator);
    options.fire = effect.create_fire;
    options.small_explosion_particle = Some(ParticleData::simple(effect.small_particle));
    options.large_explosion_particle = Some(ParticleData::simple(effect.large_particle));
    options.block_particles = ExplosionParticlePalette::empty();
    options.explosion_sound = Some(SoundEventHolder::registry(effect.sound));
    world.explode(options);
}

fn random_between(min: f32, max: f32) -> f32 {
    min + rand::random::<f32>() * (max - min)
}

fn requirements_match(
    requirements: Option<&'static EnchantmentEffectRequirements>,
    context: &EnchantmentDamageContext<'_>,
) -> bool {
    let Some(requirements) = requirements else {
        return true;
    };

    matches!(requirements_state(requirements, context), Some(true))
}

fn post_attack_requirements_match(
    requirements: Option<&'static EnchantmentEffectRequirements>,
    context: &EnchantmentPostAttackContext<'_>,
    level: i32,
) -> bool {
    let Some(requirements) = requirements else {
        return true;
    };

    matches!(
        post_attack_requirements_state(requirements, context, level),
        Some(true)
    )
}

fn requirements_state(
    requirements: &'static EnchantmentEffectRequirements,
    context: &EnchantmentDamageContext<'_>,
) -> Option<bool> {
    match requirements {
        EnchantmentEffectRequirements::AllOf(terms) => {
            let mut has_unknown = false;
            for term in *terms {
                match requirements_state(term, context) {
                    Some(true) => {}
                    Some(false) => return Some(false),
                    None => has_unknown = true,
                }
            }
            if has_unknown { None } else { Some(true) }
        }
        EnchantmentEffectRequirements::AnyOf(terms) => {
            let mut has_unknown = false;
            for term in *terms {
                match requirements_state(term, context) {
                    Some(true) => return Some(true),
                    Some(false) => {}
                    None => has_unknown = true,
                }
            }
            if has_unknown { None } else { Some(false) }
        }
        EnchantmentEffectRequirements::Inverted(term) => {
            requirements_state(term, context).map(|matched| !matched)
        }
        EnchantmentEffectRequirements::EntityProperties { entity, predicate } => context
            .entity_type(*entity)
            .and_then(|entity_type| entity_predicate_matches_type(predicate, entity_type)),
        EnchantmentEffectRequirements::DamageSourceProperties(predicate) => Some(
            damage_source_predicate_matches(predicate, context.damage_source),
        ),
        EnchantmentEffectRequirements::RandomChance { .. }
        | EnchantmentEffectRequirements::MatchTool { .. }
        | EnchantmentEffectRequirements::Unsupported { .. } => None,
    }
}

fn post_attack_requirements_state(
    requirements: &'static EnchantmentEffectRequirements,
    context: &EnchantmentPostAttackContext<'_>,
    level: i32,
) -> Option<bool> {
    match requirements {
        EnchantmentEffectRequirements::AllOf(terms) => {
            let mut has_unknown = false;
            for term in *terms {
                match post_attack_requirements_state(term, context, level) {
                    Some(true) => {}
                    Some(false) => return Some(false),
                    None => has_unknown = true,
                }
            }
            if has_unknown { None } else { Some(true) }
        }
        EnchantmentEffectRequirements::AnyOf(terms) => {
            let mut has_unknown = false;
            for term in *terms {
                match post_attack_requirements_state(term, context, level) {
                    Some(true) => return Some(true),
                    Some(false) => {}
                    None => has_unknown = true,
                }
            }
            if has_unknown { None } else { Some(false) }
        }
        EnchantmentEffectRequirements::Inverted(term) => {
            post_attack_requirements_state(term, context, level).map(|matched| !matched)
        }
        EnchantmentEffectRequirements::EntityProperties { entity, predicate } => {
            let Some(entity) = context.entity(*entity) else {
                return Some(false);
            };
            entity_predicate_matches_entity(predicate, entity.as_ref())
        }
        EnchantmentEffectRequirements::DamageSourceProperties(predicate) => Some(
            damage_source_predicate_matches(predicate, context.damage_source),
        ),
        EnchantmentEffectRequirements::RandomChance { chance } => {
            Some(rand::random::<f32>() < chance.calculate(level))
        }
        EnchantmentEffectRequirements::MatchTool { .. }
        | EnchantmentEffectRequirements::Unsupported { .. } => None,
    }
}

fn entity_requirements_match(
    requirements: Option<&'static EnchantmentEffectRequirements>,
    entity: &dyn Entity,
    level: i32,
) -> bool {
    let Some(requirements) = requirements else {
        return true;
    };

    matches!(
        entity_requirements_state(requirements, entity, level),
        Some(true)
    )
}

fn entity_requirements_state(
    requirements: &'static EnchantmentEffectRequirements,
    entity: &dyn Entity,
    level: i32,
) -> Option<bool> {
    match requirements {
        EnchantmentEffectRequirements::AllOf(terms) => {
            let mut has_unknown = false;
            for term in *terms {
                match entity_requirements_state(term, entity, level) {
                    Some(true) => {}
                    Some(false) => return Some(false),
                    None => has_unknown = true,
                }
            }
            if has_unknown { None } else { Some(true) }
        }
        EnchantmentEffectRequirements::AnyOf(terms) => {
            let mut has_unknown = false;
            for term in *terms {
                match entity_requirements_state(term, entity, level) {
                    Some(true) => return Some(true),
                    Some(false) => {}
                    None => has_unknown = true,
                }
            }
            if has_unknown { None } else { Some(false) }
        }
        EnchantmentEffectRequirements::Inverted(term) => {
            entity_requirements_state(term, entity, level).map(|matched| !matched)
        }
        EnchantmentEffectRequirements::EntityProperties {
            entity: EnchantmentEntityTarget::This,
            predicate,
        } => entity_predicate_matches_entity(predicate, entity),
        EnchantmentEffectRequirements::RandomChance { chance } => {
            Some(rand::random::<f32>() < chance.calculate(level))
        }
        EnchantmentEffectRequirements::EntityProperties { .. }
        | EnchantmentEffectRequirements::DamageSourceProperties(_)
        | EnchantmentEffectRequirements::MatchTool { .. }
        | EnchantmentEffectRequirements::Unsupported { .. } => None,
    }
}

fn entity_predicate_matches_type(
    predicate: &EntityPredicate,
    entity_type: EntityTypeRef,
) -> Option<bool> {
    if predicate.unsupported
        || !matches!(predicate.vehicle, EntityVehiclePredicate::Any)
        || predicate.flags.has_constraints()
        || predicate.movement.is_some()
    {
        return None;
    }

    let type_matches = entity_type_predicate_matches(&predicate.entity_type, entity_type)?;
    if !type_matches {
        return Some(false);
    }

    match &predicate.type_specific {
        EntityTypeSpecificPredicate::Any => Some(true),
        EntityTypeSpecificPredicate::Unsupported => None,
        EntityTypeSpecificPredicate::Player(player_predicate) => {
            if entity_type != &vanilla_entities::PLAYER {
                return Some(false);
            }
            if player_predicate.unsupported
                || !player_predicate.game_modes.is_empty()
                || player_predicate.food_level_min.is_some()
            {
                None
            } else {
                Some(true)
            }
        }
    }
}

fn entity_predicate_matches_entity(
    predicate: &EntityPredicate,
    entity: &dyn Entity,
) -> Option<bool> {
    if predicate.unsupported {
        return None;
    }

    if !entity_type_predicate_matches(&predicate.entity_type, entity.entity_type())? {
        return Some(false);
    }

    match predicate.vehicle {
        EntityVehiclePredicate::Any => {}
        EntityVehiclePredicate::Present => {
            if entity.vehicle().is_none() {
                return Some(false);
            }
        }
        EntityVehiclePredicate::Unsupported => return None,
    }

    if predicate.flags.unsupported {
        return None;
    }
    let is_fall_flying = entity
        .cast::<Living<'_>>()
        .map(|living| living.is_fall_flying());
    if let Some(expected) = predicate.flags.is_flying
        && (is_fall_flying == Some(true) || entity.cast::<Player>().is_some_and(Player::is_flying))
            != expected
    {
        return Some(false);
    }
    // Non-living entities pass `is_fall_flying` regardless of the expected value.
    if let Some(expected) = predicate.flags.is_fall_flying
        && is_fall_flying.is_some_and(|is_fall_flying| is_fall_flying != expected)
    {
        return Some(false);
    }
    if let Some(expected) = predicate.flags.is_in_water
        && entity.is_in_water() != expected
    {
        return Some(false);
    }
    if let Some(movement) = &predicate.movement {
        let velocity = entity.known_movement() * f64::from(TICKS_PER_SECOND);
        if !movement.matches(velocity, entity.fall_distance()) {
            return Some(false);
        }
    }

    match &predicate.type_specific {
        EntityTypeSpecificPredicate::Any => Some(true),
        EntityTypeSpecificPredicate::Unsupported => None,
        EntityTypeSpecificPredicate::Player(player_predicate) => {
            let Some(player) = entity.cast::<Player>() else {
                return Some(false);
            };
            if player_predicate.unsupported {
                return None;
            }
            if !player_predicate.game_modes.is_empty()
                && !player_predicate
                    .game_modes
                    .iter()
                    .any(|game_mode| *game_mode == player.game_mode())
            {
                return Some(false);
            }
            if let Some(min_food_level) = player_predicate.food_level_min
                && player.food_data.lock().food_level < min_food_level
            {
                return Some(false);
            }
            Some(true)
        }
    }
}

fn entity_type_predicate_matches(
    predicate: &EntityTypePredicate,
    entity_type: EntityTypeRef,
) -> Option<bool> {
    match predicate {
        EntityTypePredicate::Any => Some(true),
        EntityTypePredicate::Type(expected) => Some(entity_type.key == *expected),
        EntityTypePredicate::Tag(tag) => Some(REGISTRY.entity_types.is_in_tag(entity_type, *tag)),
        EntityTypePredicate::Unsupported => None,
    }
}

fn damage_source_predicate_matches(
    predicate: &DamageSourcePredicate,
    damage_source: &DamageSource,
) -> bool {
    if let Some(is_direct) = predicate.is_direct
        && damage_source.is_direct() != is_direct
    {
        return false;
    }

    predicate
        .tags
        .iter()
        .all(|tag| damage_source.is(tag.tag) == tag.expected)
}

#[cfg(test)]
mod tests {

    use std::sync::{Arc, Weak};

    use glam::DVec3;

    use steel_registry::entity_type::EntityTypeRef;
    use steel_registry::items::ItemRef;
    use steel_registry::vanilla_entity_data::LivingEntityData;
    use steel_registry::{
        init_vanilla_registry, vanilla_damage_types, vanilla_enchantments, vanilla_entities,
        vanilla_items, vanilla_mob_effects,
    };
    use steel_utils::Identifier;
    use steel_utils::locks::SyncMutex;

    use super::*;
    use crate::behavior::init_behaviors;
    use crate::entity::EntitySyncedData;
    use crate::entity::EntityTable;
    use crate::entity::LivingProps;
    use crate::entity::LivingTable;
    use crate::entity::WeakSelf;
    use crate::entity::component::Component;
    use crate::entity::component::Has;
    use crate::entity::entities::FireworkRocketEntity;
    use crate::entity::{EntityBase, LivingEntityBase};
    use crate::entity::{EntityProps, living_entity};
    use crate::test_support::synced_with_health;
    use crate::test_support::{enchanted_item, test_world};

    struct TestLivingEntity {
        base: EntityBase,
        living_base: LivingEntityBase,
        entity_data: SyncMutex<LivingEntityData>,
        broken_slots: SyncMutex<Vec<EquipmentSlot>>,
        entity_type: EntityTypeRef,
    }

    impl TestLivingEntity {
        fn new(id: i32, entity_type: EntityTypeRef) -> Self {
            Self {
                base: EntityBase::new(
                    id,
                    DVec3::ZERO,
                    entity_type.dimensions,
                    Arc::downgrade(test_world()),
                    WeakSelf::detached(),
                ),
                living_base: LivingEntityBase::without_synced_data(entity_type),
                entity_data: SyncMutex::new(synced_with_health(LivingEntityData::new(), 20.0)),
                broken_slots: SyncMutex::new(Vec::new()),
                entity_type,
            }
        }

        fn equip(&self, slot: EquipmentSlot, stack: ItemStack) {
            self.living_base.equipment().lock().set(slot, stack);
        }

        fn broken_slots(&self) -> Vec<EquipmentSlot> {
            self.broken_slots.lock().clone()
        }
    }

    crate::entity::impl_test_downcast_type!(TestLivingEntity);

    impl EntityTable for TestLivingEntity {
        type Layer = LivingLayer;
        const ENTITY: EntityProps<Self> = EntityProps {
            with_weapon_item: Self::entity_with_weapon_item,
            ..living_entity::entity_props()
        };
    }

    impl TestLivingEntity {
        fn entity_with_weapon_item(&self, visitor: &mut dyn FnMut(Option<&ItemStack>)) {
            let equipment = self.living_base.equipment().try_lock().expect(
                "entity effects must release equipment locks before inspecting source weapons",
            );
            visitor(Some(equipment.get_ref(EquipmentSlot::MainHand)));
        }
    }

    impl Entity for TestLivingEntity {
        fn synced_data(&self) -> Option<&dyn EntitySyncedData> {
            Some(&self.entity_data)
        }

        fn for_each_component<'a>(&'a self, visit: &mut dyn FnMut(&'a dyn Component)) {
            visit(&self.living_base);
        }

        fn base(&self) -> &EntityBase {
            &self.base
        }

        fn entity_type(&self) -> EntityTypeRef {
            self.entity_type
        }
    }

    impl TestLivingEntity {
        #[expect(
            clippy::unused_self,
            reason = "kept as a method of the view for callers; the body does not need the entity"
        )]
        fn living_get_absorption_amount(&self) -> f32 {
            0.0
        }

        #[expect(
            clippy::unused_self,
            reason = "kept as a method of the view for callers; the body does not need the entity"
        )]
        fn living_set_absorption_amount(&self, _amount: f32) {}

        fn living_on_equipped_item_broken(&self, _item: ItemRef, slot: EquipmentSlot) {
            self.broken_slots.lock().push(slot);
        }
    }

    impl LivingTable for TestLivingEntity {
        const LIVING: LivingProps<Self> = LivingProps {
            absorption_amount: Self::living_get_absorption_amount,
            set_absorption_amount: Self::living_set_absorption_amount,
            on_equipped_item_broken: Self::living_on_equipped_item_broken,
            ..LivingProps::new()
        };
    }

    impl Has<LivingEntityBase> for TestLivingEntity {
        fn component(&self) -> &LivingEntityBase {
            &self.living_base
        }
    }

    fn assert_f32_eq(actual: f32, expected: f32) {
        assert_eq!(
            actual.to_bits(),
            expected.to_bits(),
            "actual: {actual}, expected: {expected}"
        );
    }

    #[test]
    fn unsupported_requirement_does_not_match_through_inversion() {
        static UNSUPPORTED: EnchantmentEffectRequirements =
            EnchantmentEffectRequirements::Unsupported {
                condition: Identifier::vanilla_static("match_tool"),
            };
        static INVERTED: EnchantmentEffectRequirements =
            EnchantmentEffectRequirements::Inverted(&UNSUPPORTED);

        let damage_source = DamageSource::environment(&vanilla_damage_types::PLAYER_ATTACK);
        let context = EnchantmentDamageContext::new(
            &vanilla_entities::PLAYER,
            Some(&vanilla_entities::PLAYER),
            Some(&vanilla_entities::PLAYER),
            &damage_source,
        );

        assert!(!requirements_match(Some(&UNSUPPORTED), &context));
        assert!(!requirements_match(Some(&INVERTED), &context));
    }

    #[test]
    fn damage_enchantments_match_target_entity_tags() {
        init_vanilla_registry();

        let stack = enchanted_item(
            &vanilla_items::DIAMOND_SWORD,
            Identifier::vanilla_static("smite"),
            5,
        );
        let damage_source = DamageSource::environment(&vanilla_damage_types::PLAYER_ATTACK);
        let zombie_context = EnchantmentDamageContext::new(
            &vanilla_entities::ZOMBIE,
            Some(&vanilla_entities::PLAYER),
            Some(&vanilla_entities::PLAYER),
            &damage_source,
        );
        let spider_context = EnchantmentDamageContext::new(
            &vanilla_entities::SPIDER,
            Some(&vanilla_entities::PLAYER),
            Some(&vanilla_entities::PLAYER),
            &damage_source,
        );

        assert_f32_eq(modify_damage(&stack, &zombie_context, 7.0), 19.5);
        assert_f32_eq(modify_damage(&stack, &spider_context, 7.0), 7.0);
    }

    #[test]
    fn breach_modifies_armor_effectiveness() {
        init_vanilla_registry();

        let stack = enchanted_item(
            &vanilla_items::MACE,
            Identifier::vanilla_static("breach"),
            2,
        );
        let damage_source = DamageSource::environment(&vanilla_damage_types::PLAYER_ATTACK);
        let context = EnchantmentDamageContext::new(
            &vanilla_entities::PLAYER,
            Some(&vanilla_entities::PLAYER),
            Some(&vanilla_entities::PLAYER),
            &damage_source,
        );

        assert_f32_eq(
            modify_armor_effectiveness(&stack, &context, 0.4),
            0.4_f32 - 0.15_f32 * 2.0,
        );
    }

    #[test]
    fn projectile_knockback_checks_direct_attacker_entity_tag() {
        init_vanilla_registry();

        let stack = enchanted_item(&vanilla_items::BOW, Identifier::vanilla_static("punch"), 2);
        let damage_source = DamageSource::environment(&vanilla_damage_types::ARROW);
        let melee_context = EnchantmentDamageContext::new(
            &vanilla_entities::ZOMBIE,
            Some(&vanilla_entities::PLAYER),
            Some(&vanilla_entities::PLAYER),
            &damage_source,
        );
        let arrow_context = EnchantmentDamageContext::new(
            &vanilla_entities::ZOMBIE,
            Some(&vanilla_entities::PLAYER),
            Some(&vanilla_entities::ARROW),
            &damage_source,
        );

        assert_f32_eq(modify_knockback(&stack, &melee_context, 0.0), 0.0);
        assert_f32_eq(modify_knockback(&stack, &arrow_context, 0.0), 2.0);
    }

    #[test]
    fn damage_source_properties_match_damage_type_tags() {
        init_vanilla_registry();

        let stack = enchanted_item(
            &vanilla_items::DIAMOND_SWORD,
            Identifier::vanilla_static("fire_protection"),
            4,
        );
        let fire_source = DamageSource::environment(&vanilla_damage_types::IN_FIRE);
        let fall_source = DamageSource::environment(&vanilla_damage_types::FALL);
        let fire_context =
            EnchantmentDamageContext::new(&vanilla_entities::PLAYER, None, None, &fire_source);
        let fall_context =
            EnchantmentDamageContext::new(&vanilla_entities::PLAYER, None, None, &fall_source);

        assert_f32_eq(
            apply_value_effects(
                &stack,
                EnchantmentEffectComponent::DamageProtection,
                &fire_context,
                0.0,
            ),
            8.0,
        );
        assert_f32_eq(
            apply_value_effects(
                &stack,
                EnchantmentEffectComponent::DamageProtection,
                &fall_context,
                0.0,
            ),
            0.0,
        );
    }

    #[test]
    fn damage_protection_accumulates_across_equipment() {
        init_vanilla_registry();

        let victim = TestLivingEntity::new(1, &vanilla_entities::PLAYER);
        victim.equip(
            EquipmentSlot::Feet,
            enchanted_item(
                &vanilla_items::DIAMOND_BOOTS,
                Identifier::vanilla_static("protection"),
                2,
            ),
        );
        victim.equip(
            EquipmentSlot::Chest,
            enchanted_item(
                &vanilla_items::DIAMOND_CHESTPLATE,
                Identifier::vanilla_static("blast_protection"),
                3,
            ),
        );
        let source = DamageSource::environment(&vanilla_damage_types::FIREWORKS);

        assert_f32_eq(get_damage_protection(&victim.living(), &source), 8.0);
    }

    #[test]
    fn damage_protection_ignores_enchantment_in_non_matching_slot() {
        init_vanilla_registry();

        let victim = TestLivingEntity::new(1, &vanilla_entities::PLAYER);
        victim.equip(
            EquipmentSlot::MainHand,
            enchanted_item(
                &vanilla_items::DIAMOND_BOOTS,
                Identifier::vanilla_static("protection"),
                4,
            ),
        );
        let source = DamageSource::environment(&vanilla_damage_types::GENERIC);

        assert_f32_eq(get_damage_protection(&victim.living(), &source), 0.0);
    }

    #[test]
    fn damage_protection_ignores_broken_equipment() {
        init_vanilla_registry();

        let mut broken_chestplate = enchanted_item(
            &vanilla_items::DIAMOND_CHESTPLATE,
            Identifier::vanilla_static("protection"),
            4,
        );
        broken_chestplate.set_count(0);
        let victim = TestLivingEntity::new(1, &vanilla_entities::PLAYER);
        victim.equip(EquipmentSlot::Chest, broken_chestplate);
        let source = DamageSource::environment(&vanilla_damage_types::GENERIC);

        assert_f32_eq(get_damage_protection(&victim.living(), &source), 0.0);
    }

    #[test]
    fn damage_immunity_matches_equipment_slot_and_requirements() {
        init_vanilla_registry();

        let boots = enchanted_item(
            &vanilla_items::LEATHER_BOOTS,
            Identifier::vanilla_static("frost_walker"),
            1,
        );
        let victim = TestLivingEntity::new(1, &vanilla_entities::PLAYER);
        victim.equip(EquipmentSlot::Feet, boots);

        assert!(is_immune_to_damage(
            &victim.living(),
            &DamageSource::environment(&vanilla_damage_types::HOT_FLOOR)
        ));
        assert!(!is_immune_to_damage(
            &victim.living(),
            &DamageSource::environment(&vanilla_damage_types::IN_FIRE)
        ));

        let helmet = enchanted_item(
            &vanilla_items::LEATHER_HELMET,
            Identifier::vanilla_static("frost_walker"),
            1,
        );
        let wrong_slot_victim = TestLivingEntity::new(2, &vanilla_entities::PLAYER);
        wrong_slot_victim.equip(EquipmentSlot::Head, helmet);

        assert!(!is_immune_to_damage(
            &wrong_slot_victim.living(),
            &DamageSource::environment(&vanilla_damage_types::HOT_FLOOR)
        ));
    }

    #[test]
    fn post_attack_ignite_applies_to_direct_melee_victim() {
        init_vanilla_registry();

        let attacker = Arc::new(TestLivingEntity::new(1, &vanilla_entities::PLAYER));
        let victim = Arc::new(TestLivingEntity::new(2, &vanilla_entities::ZOMBIE));
        let stack = enchanted_item(
            &vanilla_items::DIAMOND_SWORD,
            Identifier::vanilla_static("fire_aspect"),
            2,
        );
        let damage_source = DamageSource::direct(
            &vanilla_damage_types::PLAYER_ATTACK,
            Arc::<TestLivingEntity>::clone(&attacker),
        );
        let victim_entity: SharedEntity = Arc::<TestLivingEntity>::clone(&victim);
        let context = EnchantmentPostAttackContext::new(&victim_entity, &damage_source);

        do_post_attack_effects_from_item(test_world(), &stack, &context);

        assert_eq!(victim.remaining_fire_ticks(), 160);
    }

    #[test]
    fn post_attack_effects_match_enchantment_slot() {
        init_vanilla_registry();

        let attacker = Arc::new(TestLivingEntity::new(1, &vanilla_entities::PLAYER));
        let victim = Arc::new(TestLivingEntity::new(2, &vanilla_entities::ZOMBIE));
        let mut stack = enchanted_item(
            &vanilla_items::DIAMOND_SWORD,
            Identifier::vanilla_static("fire_aspect"),
            1,
        );
        let damage_source = DamageSource::direct(
            &vanilla_damage_types::PLAYER_ATTACK,
            Arc::<TestLivingEntity>::clone(&attacker),
        );
        let victim_entity: SharedEntity = Arc::<TestLivingEntity>::clone(&victim);
        let context = EnchantmentPostAttackContext::new(&victim_entity, &damage_source);

        apply_post_attack_effects(
            test_world(),
            &mut EnchantedItemInUse::Stack(&mut stack),
            Some(EquipmentSlot::Head),
            EnchantmentTarget::Attacker,
            &context,
        );
        assert_eq!(victim.remaining_fire_ticks(), 0);

        apply_post_attack_effects(
            test_world(),
            &mut EnchantedItemInUse::Stack(&mut stack),
            Some(EquipmentSlot::MainHand),
            EnchantmentTarget::Attacker,
            &context,
        );
        assert_eq!(victim.remaining_fire_ticks(), 80);
    }

    #[test]
    fn post_attack_change_item_damage_calls_equipped_break_hook() {
        init_vanilla_registry();

        let attacker = Arc::new(TestLivingEntity::new(1, &vanilla_entities::ZOMBIE));
        let victim = Arc::new(TestLivingEntity::new(2, &vanilla_entities::PLAYER));
        let mut chestplate = enchanted_item(
            &vanilla_items::DIAMOND_CHESTPLATE,
            Identifier::vanilla_static("thorns"),
            10,
        );
        chestplate.set_damage_value(chestplate.get_max_damage() - 1);
        victim.equip(EquipmentSlot::Chest, chestplate);

        let damage_source = DamageSource::direct(
            &vanilla_damage_types::PLAYER_ATTACK,
            Arc::<TestLivingEntity>::clone(&attacker),
        );
        let victim_entity: SharedEntity = Arc::<TestLivingEntity>::clone(&victim);
        let context = EnchantmentPostAttackContext::new(&victim_entity, &damage_source);
        let source = ItemStack::empty();

        do_post_attack_effects_with_item_source(
            test_world(),
            victim.as_ref(),
            Some(source),
            &context,
        );

        let mut chestplate_broke = false;
        victim
            .living()
            .with_equipment_slot(EquipmentSlot::Chest, &mut |stack| {
                chestplate_broke = stack.is_empty();
            });
        assert!(chestplate_broke);
        assert_eq!(victim.broken_slots(), vec![EquipmentSlot::Chest]);
    }

    #[test]
    fn lunge_post_piercing_requirements_and_effect_are_supported() {
        init_vanilla_registry();

        let user = TestLivingEntity::new(1, &vanilla_entities::ZOMBIE);
        let effects = vanilla_enchantments::LUNGE.effects.post_piercing_attack;
        assert_eq!(effects.len(), 1);
        assert!(entity_requirements_match(effects[0].requirements, &user, 1));
        assert!(post_piercing_entity_effect_is_supported(&effects[0].effect));
    }

    #[test]
    fn post_attack_ignite_skips_indirect_damage_source() {
        init_vanilla_registry();

        let attacker = Arc::new(TestLivingEntity::new(1, &vanilla_entities::PLAYER));
        let direct_entity = Arc::new(TestLivingEntity::new(2, &vanilla_entities::PLAYER));
        let victim = Arc::new(TestLivingEntity::new(3, &vanilla_entities::ZOMBIE));
        let stack = enchanted_item(
            &vanilla_items::DIAMOND_SWORD,
            Identifier::vanilla_static("fire_aspect"),
            2,
        );
        let damage_source = DamageSource::environment(&vanilla_damage_types::ARROW)
            .with_causing_entity(Arc::<TestLivingEntity>::clone(&attacker))
            .with_direct_entity(Arc::<TestLivingEntity>::clone(&direct_entity));
        let victim_entity: SharedEntity = Arc::<TestLivingEntity>::clone(&victim);
        let context = EnchantmentPostAttackContext::new(&victim_entity, &damage_source);

        do_post_attack_effects_from_item(test_world(), &stack, &context);

        assert_eq!(victim.remaining_fire_ticks(), 0);
    }

    #[test]
    fn post_attack_mob_effect_matches_victim_predicate() {
        init_vanilla_registry();
        init_behaviors();

        let attacker = Arc::new(TestLivingEntity::new(1, &vanilla_entities::PLAYER));
        let spider = Arc::new(TestLivingEntity::new(2, &vanilla_entities::SPIDER));
        let zombie = Arc::new(TestLivingEntity::new(3, &vanilla_entities::ZOMBIE));
        let stack = enchanted_item(
            &vanilla_items::DIAMOND_SWORD,
            Identifier::vanilla_static("bane_of_arthropods"),
            1,
        );
        let damage_source = DamageSource::direct(
            &vanilla_damage_types::PLAYER_ATTACK,
            Arc::<TestLivingEntity>::clone(&attacker),
        );
        let spider_entity: SharedEntity = Arc::<TestLivingEntity>::clone(&spider);
        let spider_context = EnchantmentPostAttackContext::new(&spider_entity, &damage_source);
        let zombie_entity: SharedEntity = Arc::<TestLivingEntity>::clone(&zombie);
        let zombie_context = EnchantmentPostAttackContext::new(&zombie_entity, &damage_source);

        do_post_attack_effects_from_item(test_world(), &stack, &spider_context);
        do_post_attack_effects_from_item(test_world(), &stack, &zombie_context);

        let Some(slowness) = spider.living().mob_effect(vanilla_mob_effects::SLOWNESS) else {
            panic!("bane of arthropods should apply slowness to spiders");
        };
        assert_eq!(slowness.duration(), 30);
        assert_eq!(slowness.amplifier(), 3);
        assert!(
            zombie
                .living()
                .mob_effect(vanilla_mob_effects::SLOWNESS)
                .is_none()
        );
    }

    #[test]
    fn projectile_spawned_effect_ignites_firework() {
        init_vanilla_registry();

        let projectile = FireworkRocketEntity::new(
            &vanilla_entities::FIREWORK_ROCKET,
            2,
            DVec3::ZERO,
            Weak::new(),
        );
        let mut rocket = enchanted_item(
            &vanilla_items::FIREWORK_ROCKET,
            Identifier::vanilla_static("flame"),
            1,
        );

        on_projectile_spawned(test_world(), &mut rocket, &*projectile, None);

        assert_eq!(projectile.remaining_fire_ticks(), 2_000);
    }
}
