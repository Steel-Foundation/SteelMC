//! Shared operations used by compiled item modifier functions.
use std::io::Cursor;

use simdnbt::{FromNbtTag, borrow::read_tag};

use steel_registry::REGISTRY;
use steel_registry::data_components::DataComponentPatch;
use steel_registry::data_components::components::{SuspiciousStewEffect, SuspiciousStewEffects};
use steel_registry::data_components::vanilla_components::{
    POTION_CONTENTS, PotionContents, SUSPICIOUS_STEW_EFFECTS,
};
use steel_registry::enchantment::Enchantment;
use steel_registry::item_stack::ItemStack;
use steel_registry::mob_effect::MobEffectRef;
use steel_registry::potion::PotionRef;
use steel_registry::recipe::{SingleItemRecipeInput, vanilla_recipe_types};
use steel_utils::{Identifier, TICKS_PER_SECOND, random::Random};

use super::{EntityRef, LootContext, LootContextEntity};
use crate::behavior::MOB_EFFECT_BEHAVIORS;

#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "The target's built-in tables do not copy entity components"
    )
)]
pub(super) fn copy_entity_components(
    context: &LootContext<'_>,
    item: &mut ItemStack,
    target: LootContextEntity,
    include: Option<&[Identifier]>,
    exclude: &[Identifier],
) {
    if let Some(components) = context
        .get_entity(target)
        .and_then(EntityRef::item_components)
    {
        item.apply_components(components, |key| {
            !exclude.contains(key) && include.is_none_or(|include| include.contains(key))
        });
    }
}

pub(super) fn decode_component_patch(bytes: &[u8]) -> Option<DataComponentPatch> {
    let tag = read_tag(&mut Cursor::new(bytes)).ok()?;
    DataComponentPatch::from_nbt_tag(tag.as_tag())
}

pub(super) fn add_stew_effect(item: &mut ItemStack, effect: MobEffectRef, duration: i32) {
    let duration = if MOB_EFFECT_BEHAVIORS
        .get_behavior(effect)
        .as_instantaneous()
        .is_some()
    {
        duration
    } else {
        duration.wrapping_mul(TICKS_PER_SECOND)
    };
    let mut effects = item
        .get(SUSPICIOUS_STEW_EFFECTS)
        .map_or_else(Vec::new, |effects| effects.effects().to_vec());
    effects.push(SuspiciousStewEffect::new(effect, duration));
    item.set(SUSPICIOUS_STEW_EFFECTS, SuspiciousStewEffects::new(effects));
}

pub(super) fn set_enchantment(item: &mut ItemStack, key: Identifier, level: i32, add: bool) {
    let Some(enchantments) = item.get_enchantments_for_crafting() else {
        return;
    };
    let base = if add {
        enchantments.get_level(&key) as i32
    } else {
        0
    };
    item.set_enchantments(
        &[(
            key,
            base.wrapping_add(level)
                .clamp(0, Enchantment::MAX_LEVEL as i32) as u32,
        )],
        false,
    );
}

pub(super) fn set_potion(item: &mut ItemStack, potion: PotionRef) {
    let contents = item.get_or_default(POTION_CONTENTS, PotionContents::empty());
    item.set(POTION_CONTENTS, contents.with_potion(potion));
}

/// Sets a damageable item's remaining durability to the `damage` fraction,
/// added to its current fraction when `add` is set.
pub(super) fn set_damage(item: &mut ItemStack, damage: f32, add: bool) {
    // Vanilla evaluates this provider with `getFloat`, which maps non-finite results to zero.
    let damage = if damage.is_finite() { damage } else { 0.0 };
    let max_damage = item.get_max_damage();
    let base = if add {
        1.0 - item.get_damage_value() as f32 / max_damage as f32
    } else {
        0.0
    };
    let pct = 1.0 - steel_math::clamp_f32(damage + base, 0.0, 1.0);
    item.set_damage_value((pct * max_damage as f32).floor() as i32);
}

pub(super) fn smelt(item: &mut ItemStack, use_input_count: bool) {
    if item.is_empty() {
        return;
    }
    let input = SingleItemRecipeInput::new(item.copy_with_count(item.count()));
    let Some(recipe) = REGISTRY
        .recipes
        .find_match(&vanilla_recipe_types::SMELTING, &input)
    else {
        log::warn!(
            "Couldn't smelt {} because there is no smelting recipe",
            item.item.key
        );
        return;
    };
    let mut result = recipe.data().result.create();
    if result.is_empty() {
        return;
    }
    let count = if use_input_count { item.count() } else { 1 };
    result.set_count(
        count
            .wrapping_mul(result.count())
            .min(result.max_stack_size()),
    );
    *item = result;
}

pub(super) fn uniform_bonus(
    item: &mut ItemStack,
    random: &mut (dyn Random + Send),
    level: i32,
    multiplier: i32,
) {
    let bonus = random.next_i32_bounded(multiplier * level + 1);
    item.set_count(item.count().wrapping_add(bonus));
}
