//! Vanilla `LootContextParamSets` profiles.

use steel_utils::Identifier;

use super::{ContextKeySet, loot_context_params};

macro_rules! param_sets {
    ($($(#[$meta:meta])* $constant:ident => $name:literal, required [$($required:ident),* $(,)?], optional [$($optional:ident),* $(,)?];)*) => {
        $(
            $(#[$meta])*
            pub const $constant: ContextKeySet = ContextKeySet::new(
                Identifier::vanilla_static($name),
                &[$($required.erased()),*],
                &[$($required.erased()),* $(, $optional.erased())*],
            );
        )*
    };
}

use loot_context_params::*;

param_sets! {
    /// No parameters.
    EMPTY => "empty", required [], optional [];
    /// Every vanilla parameter, all required.
    ALL_PARAMS => "generic", required [
        THIS_ENTITY, INTERACTING_ENTITY, TARGET_ENTITY, LAST_DAMAGE_PLAYER, DAMAGE_SOURCE,
        ATTACKING_ENTITY, DIRECT_ATTACKING_ENTITY, ORIGIN, BLOCK_STATE, BLOCK_ENTITY, TOOL,
        EXPLOSION_RADIUS, ENCHANTMENT_LEVEL, ENCHANTMENT_ACTIVE,
        ADDITIONAL_COST_COMPONENT_ALLOWED, CONTAINER,
    ], optional [];
    /// Chest loot.
    CHEST => "chest", required [ORIGIN], optional [THIS_ENTITY];
    /// Loot from commands.
    COMMAND => "command", required [ORIGIN], optional [THIS_ENTITY];
    /// Loot taken from a command-specified container.
    COMMAND_SLOT_SOURCE => "command_slot_source", required [ORIGIN, CONTAINER], optional [THIS_ENTITY];
    /// Default value of a command item component.
    COMMAND_COMPUTE_DEFAULT => "command_compute_default", required [ORIGIN], optional [THIS_ENTITY];
    /// Position-based value of a command item component.
    COMMAND_COMPUTE_POSITION => "command_compute_position", required [ORIGIN, BLOCK_STATE], optional [THIS_ENTITY, BLOCK_ENTITY];
    /// Entity-based value of a command item component.
    COMMAND_COMPUTE_ENTITY => "command_compute_entity", required [ORIGIN, TARGET_ENTITY], optional [THIS_ENTITY];
    /// Entity selector loot.
    SELECTOR => "selector", required [ORIGIN, THIS_ENTITY], optional [];
    /// Villager trade loot.
    VILLAGER_TRADE => "villager_trade", required [ORIGIN, THIS_ENTITY, ADDITIONAL_COST_COMPONENT_ALLOWED], optional [];
    /// Fishing loot.
    FISHING => "fishing", required [ORIGIN, TOOL], optional [THIS_ENTITY];
    /// Entity death loot.
    ENTITY => "entity", required [THIS_ENTITY, ORIGIN, DAMAGE_SOURCE], optional [ATTACKING_ENTITY, DIRECT_ATTACKING_ENTITY, LAST_DAMAGE_PLAYER];
    /// Equipment drop loot.
    EQUIPMENT => "equipment", required [ORIGIN, THIS_ENTITY], optional [];
    /// Archaeology loot.
    ARCHAEOLOGY => "archaeology", required [ORIGIN, THIS_ENTITY, TOOL], optional [];
    /// Gift loot.
    GIFT => "gift", required [ORIGIN, THIS_ENTITY], optional [];
    /// Piglin bartering loot.
    PIGLIN_BARTER => "barter", required [THIS_ENTITY], optional [];
    /// Vault loot.
    VAULT => "vault", required [ORIGIN], optional [THIS_ENTITY, TOOL];
    /// Advancement reward loot.
    ADVANCEMENT_REWARD => "advancement_reward", required [THIS_ENTITY, ORIGIN], optional [];
    /// Entity-predicate context for advancement criteria and validation.
    ADVANCEMENT_ENTITY => "advancement_entity", required [THIS_ENTITY, ORIGIN], optional [];
    /// Location-check context for advancement criteria.
    ADVANCEMENT_LOCATION => "advancement_location", required [THIS_ENTITY, ORIGIN, TOOL, BLOCK_STATE], optional [BLOCK_ENTITY];
    /// Default `minecraft:block_use` predicate context.
    BLOCK_USE => "block_use", required [THIS_ENTITY, ORIGIN, BLOCK_STATE], optional [];
    /// Block drop loot.
    BLOCK => "block", required [BLOCK_STATE, ORIGIN, TOOL], optional [THIS_ENTITY, BLOCK_ENTITY, EXPLOSION_RADIUS];
    /// Shearing loot.
    SHEARING => "shearing", required [ORIGIN, THIS_ENTITY, TOOL], optional [];
    /// Entity interaction loot.
    ENTITY_INTERACT => "entity_interact", required [TARGET_ENTITY, TOOL], optional [INTERACTING_ENTITY];
    /// Block interaction loot.
    BLOCK_INTERACT => "block_interact", required [BLOCK_STATE, ORIGIN], optional [BLOCK_ENTITY, INTERACTING_ENTITY, TOOL];
    /// Container processing loot.
    CONTAINER_PROCESS => "container_process", required [BLOCK_ENTITY, BLOCK_STATE, CONTAINER, ORIGIN], optional [];
    /// Enchanted damage loot.
    ENCHANTED_DAMAGE => "enchanted_damage", required [THIS_ENTITY, ENCHANTMENT_LEVEL, ORIGIN, DAMAGE_SOURCE], optional [DIRECT_ATTACKING_ENTITY, ATTACKING_ENTITY];
    /// Enchanted item loot.
    ENCHANTED_ITEM => "enchanted_item", required [TOOL, ENCHANTMENT_LEVEL], optional [];
    /// Enchanted location loot.
    ENCHANTED_LOCATION => "enchanted_location", required [THIS_ENTITY, ENCHANTMENT_LEVEL, ORIGIN, ENCHANTMENT_ACTIVE], optional [];
    /// Enchanted entity loot.
    ENCHANTED_ENTITY => "enchanted_entity", required [THIS_ENTITY, ENCHANTMENT_LEVEL, ORIGIN], optional [];
    /// Enchanted hit-block loot.
    HIT_BLOCK => "hit_block", required [THIS_ENTITY, ENCHANTMENT_LEVEL, ORIGIN, BLOCK_STATE], optional [];
}

/// Every vanilla parameter set in declaration order.
pub static ALL_PARAM_SETS: &[&ContextKeySet] = &[
    &EMPTY,
    &ALL_PARAMS,
    &CHEST,
    &COMMAND,
    &COMMAND_SLOT_SOURCE,
    &COMMAND_COMPUTE_DEFAULT,
    &COMMAND_COMPUTE_POSITION,
    &COMMAND_COMPUTE_ENTITY,
    &SELECTOR,
    &VILLAGER_TRADE,
    &FISHING,
    &ENTITY,
    &EQUIPMENT,
    &ARCHAEOLOGY,
    &GIFT,
    &PIGLIN_BARTER,
    &VAULT,
    &ADVANCEMENT_REWARD,
    &ADVANCEMENT_ENTITY,
    &ADVANCEMENT_LOCATION,
    &BLOCK_USE,
    &BLOCK,
    &SHEARING,
    &ENTITY_INTERACT,
    &BLOCK_INTERACT,
    &CONTAINER_PROCESS,
    &ENCHANTED_DAMAGE,
    &ENCHANTED_ITEM,
    &ENCHANTED_LOCATION,
    &ENCHANTED_ENTITY,
    &HIT_BLOCK,
];

/// Resolves a vanilla parameter set by its registry identifier.
#[must_use]
pub fn by_name(name: &Identifier) -> Option<&'static ContextKeySet> {
    ALL_PARAM_SETS
        .iter()
        .copied()
        .find(|set| set.name() == name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loot::{
        EntityRef,
        context_params::{ContextMapBuilder, ContextValidationError, loot_context_params},
    };

    #[test]
    fn param_sets_are_consistent_with_all_params() {
        // Mirrors vanilla LootContextParamSets.validate().
        for set in ALL_PARAM_SETS {
            let mut seen_required = Vec::new();
            for key in set.required() {
                assert!(
                    !seen_required.contains(key),
                    "{}: duplicate required {key}",
                    set.name()
                );
                assert!(
                    set.allows(*key),
                    "{}: required {key} not allowed",
                    set.name()
                );
                seen_required.push(*key);
            }
            let mut seen_allowed = Vec::new();
            for key in set.allowed() {
                assert!(
                    !seen_allowed.contains(key),
                    "{}: duplicate allowed {key}",
                    set.name()
                );
                assert!(
                    ALL_PARAMS.requires(*key),
                    "{}: allowed {key} missing from generic",
                    set.name()
                );
                seen_allowed.push(*key);
            }
            assert!(
                by_name(set.name()).is_some_and(|found| std::ptr::eq(found, *set)),
                "{}: not found by name",
                set.name()
            );
        }
    }

    #[test]
    fn build_and_validate_reports_disallowed_before_missing() {
        let entry = EntityRef::default();
        let tool = steel_registry::item_stack::ItemStack::empty();
        let Err(error) = ContextMapBuilder::new()
            .set(loot_context_params::ORIGIN, glam::DVec3::ZERO)
            .set(loot_context_params::TOOL, &tool)
            .build_and_validate(&ADVANCEMENT_ENTITY)
        else {
            panic!("disallowed tool parameter must fail validation");
        };
        assert!(matches!(
            error,
            ContextValidationError::DisallowedParameters { .. }
        ));

        let Err(error) = ContextMapBuilder::new()
            .set(loot_context_params::THIS_ENTITY, entry)
            .build_and_validate(&ADVANCEMENT_ENTITY)
        else {
            panic!("missing origin must fail validation");
        };
        assert_eq!(
            error,
            ContextValidationError::MissingRequiredParameters {
                param_set: Identifier::vanilla_static("advancement_entity"),
                keys: vec![loot_context_params::ORIGIN.erased()],
            }
        );
    }

    #[test]
    fn typed_keys_read_and_write_values() {
        let map = ContextMapBuilder::new()
            .set(ORIGIN, glam::DVec3::new(1.0, 2.0, 3.0))
            .set(EXPLOSION_RADIUS, 4.0)
            .set(ENCHANTMENT_ACTIVE, true)
            .build();
        assert_eq!(map.get(ORIGIN), Some(glam::DVec3::new(1.0, 2.0, 3.0)));
        assert_eq!(map.get(EXPLOSION_RADIUS), Some(4.0));
        assert_eq!(map.get_required(ENCHANTMENT_ACTIVE), Ok(true));
        assert!(!map.has(THIS_ENTITY));
        assert!(map.get_required(THIS_ENTITY).is_err());
    }
}
