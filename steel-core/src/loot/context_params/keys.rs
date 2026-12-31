//! Vanilla `LootContextParams` keys and their Steel value types.

use glam::DVec3;

use steel_registry::item_stack::ItemStack;
use steel_utils::BlockStateId;

use super::{ContextKey, ContextMap, ContextParam};
use crate::{
    block_entity::BlockEntity,
    inventory::container::Container,
    loot::{DamageSourceInfo, EntityRef},
};

macro_rules! context_params {
    ($($constant:ident ($marker:ident) : $field:ident => $name:literal : $value:ty,)*) => {
        $(
            #[doc = concat!("Marker for vanilla `", $name, "`.")]
            pub struct $marker;

            impl ContextParam for $marker {
                type Value<'a> = $value;
                const NAME: &'static str = $name;

                fn get<'a>(map: &ContextMap<'a>) -> Option<Self::Value<'a>> {
                    map.$field
                }

                fn set<'a>(map: &mut ContextMap<'a>, value: Self::Value<'a>) {
                    map.$field = Some(value);
                }
            }

            #[doc = concat!("Typed key for vanilla `", $name, "`.")]
            pub const $constant: ContextKey<$marker> = ContextKey::new($name);
        )*
    };
}

/// Typed keys matching vanilla `LootContextParams`.
pub mod loot_context_params {
    use super::*;

    context_params! {
        THIS_ENTITY (ThisEntity) : this_entity => "minecraft:this_entity" : EntityRef<'a>,
        INTERACTING_ENTITY (InteractingEntity) : interacting_entity => "minecraft:interacting_entity" : EntityRef<'a>,
        TARGET_ENTITY (TargetEntity) : target_entity => "minecraft:target_entity" : EntityRef<'a>,
        LAST_DAMAGE_PLAYER (LastDamagePlayer) : last_damage_player => "minecraft:last_damage_player" : EntityRef<'a>,
        DAMAGE_SOURCE (DamageSource) : damage_source => "minecraft:damage_source" : DamageSourceInfo<'a>,
        ATTACKING_ENTITY (AttackingEntity) : attacking_entity => "minecraft:attacking_entity" : EntityRef<'a>,
        DIRECT_ATTACKING_ENTITY (DirectAttackingEntity) : direct_attacking_entity => "minecraft:direct_attacking_entity" : EntityRef<'a>,
        ORIGIN (Origin) : origin => "minecraft:origin" : DVec3,
        BLOCK_STATE (BlockState) : block_state => "minecraft:block_state" : BlockStateId,
        BLOCK_ENTITY (BlockEntityParam) : block_entity => "minecraft:block_entity" : &'a dyn BlockEntity,
        TOOL (Tool) : tool => "minecraft:tool" : &'a ItemStack,
        EXPLOSION_RADIUS (ExplosionRadius) : explosion_radius => "minecraft:explosion_radius" : f32,
        ENCHANTMENT_LEVEL (EnchantmentLevel) : enchantment_level => "minecraft:enchantment_level" : i32,
        ENCHANTMENT_ACTIVE (EnchantmentActive) : enchantment_active => "minecraft:enchantment_active" : bool,
        ADDITIONAL_COST_COMPONENT_ALLOWED (AdditionalCostComponentAllowed) : additional_cost_component_allowed => "minecraft:additional_cost_component_allowed" : bool,
        CONTAINER (ContainerParam) : container => "minecraft:container" : &'a dyn Container,
    }
}
