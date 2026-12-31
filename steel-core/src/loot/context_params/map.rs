//! Typed storage for loot context parameters.

use glam::DVec3;

use steel_registry::item_stack::ItemStack;
use steel_utils::BlockStateId;

use super::{
    ContextKey, ContextKeySet, ContextParam, ContextValidationError, ErasedContextKey,
    MissingParameter, loot_context_params,
};
use crate::{
    block_entity::BlockEntity,
    inventory::container::Container,
    loot::{DamageSourceInfo, EntityRef},
};

/// Loot-visible parameters supplied by the caller for one evaluation.
///
/// Field access is public so generated operations and snapshots can read the
/// same values as [`crate::loot::LootContext`], which dereferences to this map.
#[derive(Default)]
pub struct ContextMap<'a> {
    /// Vanilla `LootParams.luck` (not a `ContextKey`, but supplied with the parameters).
    pub luck: f32,
    /// Vanilla `this_entity`.
    pub this_entity: Option<EntityRef<'a>>,
    /// Vanilla `interacting_entity`.
    pub interacting_entity: Option<EntityRef<'a>>,
    /// Vanilla `target_entity`.
    pub target_entity: Option<EntityRef<'a>>,
    /// Vanilla `last_damage_player`.
    pub last_damage_player: Option<EntityRef<'a>>,
    /// Vanilla `damage_source`.
    pub damage_source: Option<DamageSourceInfo<'a>>,
    /// Vanilla `attacking_entity`.
    pub attacking_entity: Option<EntityRef<'a>>,
    /// Vanilla `direct_attacking_entity`.
    pub direct_attacking_entity: Option<EntityRef<'a>>,
    /// Vanilla `origin`.
    pub origin: Option<DVec3>,
    /// Vanilla `block_state`.
    pub block_state: Option<BlockStateId>,
    /// Vanilla `block_entity`.
    pub block_entity: Option<&'a dyn BlockEntity>,
    /// Vanilla `tool`.
    pub tool: Option<&'a ItemStack>,
    /// Vanilla `explosion_radius`.
    pub explosion_radius: Option<f32>,
    /// Vanilla `enchantment_level`.
    pub enchantment_level: Option<i32>,
    /// Vanilla `enchantment_active`.
    pub enchantment_active: Option<bool>,
    /// Vanilla `additional_cost_component_allowed`.
    pub additional_cost_component_allowed: Option<bool>,
    /// Vanilla `container`.
    pub container: Option<&'a dyn Container>,
}

impl<'a> ContextMap<'a> {
    /// Reads a typed parameter by key.
    #[must_use]
    pub fn get<P: ContextParam>(&self, key: ContextKey<P>) -> Option<P::Value<'a>> {
        let _ = key;
        P::get(self)
    }

    /// Reads a typed parameter that vanilla operations declare as required.
    pub fn get_required<P: ContextParam>(
        &self,
        key: ContextKey<P>,
    ) -> Result<P::Value<'a>, MissingParameter> {
        self.get(key).ok_or(MissingParameter(key.erased()))
    }

    /// Returns whether a parameter is present.
    #[must_use]
    pub fn has<P: ContextParam>(&self, key: ContextKey<P>) -> bool {
        let _ = key;
        P::is_present(self)
    }

    /// Returns the keys of every present parameter in vanilla declaration order.
    #[must_use]
    pub fn present_keys(&self) -> Vec<ErasedContextKey> {
        use loot_context_params::*;
        [
            (THIS_ENTITY.erased(), self.this_entity.is_some()),
            (
                INTERACTING_ENTITY.erased(),
                self.interacting_entity.is_some(),
            ),
            (TARGET_ENTITY.erased(), self.target_entity.is_some()),
            (
                LAST_DAMAGE_PLAYER.erased(),
                self.last_damage_player.is_some(),
            ),
            (DAMAGE_SOURCE.erased(), self.damage_source.is_some()),
            (ATTACKING_ENTITY.erased(), self.attacking_entity.is_some()),
            (
                DIRECT_ATTACKING_ENTITY.erased(),
                self.direct_attacking_entity.is_some(),
            ),
            (ORIGIN.erased(), self.origin.is_some()),
            (BLOCK_STATE.erased(), self.block_state.is_some()),
            (BLOCK_ENTITY.erased(), self.block_entity.is_some()),
            (TOOL.erased(), self.tool.is_some()),
            (EXPLOSION_RADIUS.erased(), self.explosion_radius.is_some()),
            (ENCHANTMENT_LEVEL.erased(), self.enchantment_level.is_some()),
            (
                ENCHANTMENT_ACTIVE.erased(),
                self.enchantment_active.is_some(),
            ),
            (
                ADDITIONAL_COST_COMPONENT_ALLOWED.erased(),
                self.additional_cost_component_allowed.is_some(),
            ),
            (CONTAINER.erased(), self.container.is_some()),
        ]
        .into_iter()
        .filter_map(|(key, present)| present.then_some(key))
        .collect()
    }
}

/// Builds a [`ContextMap`], optionally validating it against a [`ContextKeySet`].
#[derive(Default)]
pub struct ContextMapBuilder<'a> {
    map: ContextMap<'a>,
}

impl<'a> ContextMapBuilder<'a> {
    /// Creates an empty builder.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            map: ContextMap {
                luck: 0.0,
                this_entity: None,
                interacting_entity: None,
                target_entity: None,
                last_damage_player: None,
                damage_source: None,
                attacking_entity: None,
                direct_attacking_entity: None,
                origin: None,
                block_state: None,
                block_entity: None,
                tool: None,
                explosion_radius: None,
                enchantment_level: None,
                enchantment_active: None,
                additional_cost_component_allowed: None,
                container: None,
            },
        }
    }

    /// Sets a typed parameter, mirroring vanilla `ContextMap.Builder.set`.
    #[must_use]
    pub fn set<P: ContextParam>(mut self, key: ContextKey<P>, value: P::Value<'a>) -> Self {
        let _ = key;
        P::set(&mut self.map, value);
        self
    }

    /// Builds the map without parameter-set validation.
    #[must_use]
    pub fn build(self) -> ContextMap<'a> {
        self.map
    }

    /// Builds and validates the map, mirroring vanilla `buildAndValidate`.
    ///
    /// Disallowed parameters are reported before missing required parameters.
    pub fn build_and_validate(
        self,
        param_set: &ContextKeySet,
    ) -> Result<ContextMap<'a>, ContextValidationError> {
        let present = self.map.present_keys();
        let disallowed = present
            .iter()
            .copied()
            .filter(|key| !param_set.allows(*key))
            .collect::<Vec<_>>();
        if !disallowed.is_empty() {
            return Err(ContextValidationError::DisallowedParameters {
                param_set: param_set.name().clone(),
                keys: disallowed,
            });
        }
        let missing = param_set
            .required()
            .iter()
            .copied()
            .filter(|key| !present.contains(key))
            .collect::<Vec<_>>();
        if !missing.is_empty() {
            return Err(ContextValidationError::MissingRequiredParameters {
                param_set: param_set.name().clone(),
                keys: missing,
            });
        }
        Ok(self.map)
    }
}
