use glam::DVec3;
use simdnbt::owned::NbtCompound;
use text_components::TextComponent;

use steel_registry::{
    DyeColor, GameProfile, REGISTRY, RegistryExt, data_components::DataComponentMap,
    entity_variant::MooshroomVariant, equipment::EquipmentSlot, item_stack::ItemStack,
};
use steel_utils::{BlockStateId, Identifier, random::Random};

use super::visitation::LootVisitation;
use super::{
    DynamicDrops, LootTableBehaviorRegistry, LootTextActor, OperationError, OperationResult,
};
use crate::entity::EntityCast;
use crate::entity::EntityPersistence;
use crate::entity::Living;
use crate::player::Player;
use crate::{block_entity::BlockEntity, entity::Entity, world::World};

/// Entity target for loot context lookups.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LootContextEntity {
    /// The entity being looted (killed mob, block entity owner).
    This,
    /// The entity that killed the target.
    Killer,
    /// The direct attacker (e.g., arrow, not the player who shot it).
    DirectKiller,
    /// The player who dealt the final damage.
    KillerPlayer,
    /// The target of the action that supplied this loot context.
    Target,
    /// The entity interacting with a block/entity.
    Interacting,
}

/// Context for loot table evaluation, containing all relevant game state.
///
/// This mirrors vanilla's `LootContext` / `LootParams` system.
pub struct LootContext<'a> {
    /// World access for compiled gameplay operations.
    pub world: Option<&'a World>,
    /// Random number generator.
    pub rng: &'a mut (dyn Random + Send),
    pub(super) visited: LootVisitation,
    /// Optional callable registry override, useful for custom compiled tables.
    pub tables: Option<&'a LootTableBehaviorRegistry>,
    /// Luck value (e.g., from Luck of the Sea enchantment).
    pub luck: f32,
    /// Whether this caller permits item modifiers to attach an additional trade cost.
    pub additional_cost_component_allowed: bool,
    /// The block state being broken (for block loot tables).
    pub block_state: Option<BlockStateId>,
    /// The tool used to break the block.
    pub tool: Option<&'a ItemStack>,
    /// Explosion radius if caused by an explosion.
    pub explosion_radius: Option<f32>,
    /// Whether the entity was killed by a player.
    pub killed_by_player: bool,

    /// World position where the loot is generated (block position or entity death location).
    pub origin: Option<DVec3>,
    /// Current game time in ticks (for `TimeCheck` condition).
    pub game_time: Option<i64>,
    /// Current weather state.
    pub weather: Option<WeatherState>,
    /// The entity being looted (the killed mob, block entity owner, etc.).
    /// Snapshot and live capability access for entity predicates.
    pub this_entity: Option<EntityRef<'a>>,
    /// The entity that killed `this_entity` (for mob loot tables).
    pub killer_entity: Option<EntityRef<'a>>,
    /// The direct attacker entity (e.g., arrow, not the player who shot it).
    pub direct_killer_entity: Option<EntityRef<'a>>,
    /// The player who dealt the final damage (may be different from killer).
    pub last_damage_player: Option<EntityRef<'a>>,
    /// Target supplied by an interaction or effect context.
    pub target_entity: Option<EntityRef<'a>>,
    /// Damage source information for entity deaths.
    pub damage_source: Option<DamageSourceInfo<'a>>,
    /// Block entity reference for container/block loot.
    pub block_entity: Option<&'a dyn BlockEntity>,
    /// The entity interacting with a block/entity (e.g., player opening a chest).
    pub interacting_entity: Option<EntityRef<'a>>,
    dynamic_drops: Option<&'a DynamicDrops<'a>>,
}

/// Weather state for `WeatherCheck` condition.
#[derive(Debug, Clone, Copy, Default)]
pub struct WeatherState {
    /// Whether rain is currently active.
    pub raining: bool,
    /// Whether thunder is currently active.
    pub thundering: bool,
}

/// A reference to an entity for loot context.
/// Snapshot fields avoid holding entity locks during evaluation. Live living-entity
/// access is available for equipment checks.
#[derive(Clone, Copy, Default)]
pub struct EntityRef<'a> {
    /// Live access for compiled operations requiring additional entity capabilities.
    pub entity: Option<&'a dyn Entity>,
    /// Type identifier for the entity.
    pub entity_type: Option<&'a Identifier>,
    /// Entity flags for predicate checking.
    pub flags: EntityRefFlags,
    /// Equipment slots for equipment predicates. `None` for non-living entities.
    pub equipment: Option<EntityEquipmentRef<'a>>,
    /// Entity name (for `copy_name` function).
    pub custom_name: Option<&'a TextComponent>,
    /// Player profile captured for player head loot.
    pub player_profile: Option<&'a GameProfile>,
    /// NBT captured for modifiers that copy entity data.
    pub nbt: Option<&'a NbtCompound>,
    /// Entity data components captured for a deferred loot operation.
    pub item_components: Option<&'a DataComponentMap>,
    /// Captured command-source actor for an owned loot context.
    pub text_actor: Option<&'a LootTextActor>,
    /// Vanilla `minecraft:components.sheep/color` entity data component.
    pub sheep_color: Option<DyeColor>,
    /// Vanilla `minecraft:type_specific/sheep.sheared`. `None` when the entity is
    /// not a sheep, matching vanilla `SheepPredicate.matches`' non-sheep rejection.
    pub sheep_sheared: Option<bool>,
    /// Fishing-hook open-water state; `None` for other entity kinds.
    pub fishing_hook_open_water: Option<bool>,
    /// Vanilla `minecraft:components.chicken/variant` entity data component key.
    pub chicken_variant: Option<&'a Identifier>,
    /// Vanilla `minecraft:mooshroom/variant` entity data component.
    pub mooshroom_variant: Option<MooshroomVariant>,
}

impl<'a> EntityRef<'a> {
    /// The custom name captured for this loot event or supplied by the live entity.
    #[must_use]
    pub fn custom_name(self) -> Option<TextComponent> {
        self.custom_name
            .cloned()
            .or_else(|| self.entity.and_then(|entity| entity.custom_name()))
    }

    /// The profile of a player in this loot context.
    #[must_use]
    pub fn player_profile(self) -> Option<&'a GameProfile> {
        self.player_profile.or_else(|| {
            self.entity
                .and_then(EntityCast::cast::<Player>)
                .map(|player| &player.gameprofile)
        })
    }

    /// Serializes the same entity data used by predicates and command data access.
    pub(super) fn nbt_for_data_compare(self) -> Option<NbtCompound> {
        self.nbt
            .cloned()
            .or_else(|| self.entity.map(EntityPersistence::nbt_for_data_compare))
    }

    pub(super) fn item_components(self) -> Option<DataComponentMap> {
        self.item_components
            .cloned()
            .or_else(|| self.entity.map(EntityPersistence::collect_item_components))
    }
}

/// Entity flags for predicate checking.
#[derive(Debug, Clone, Copy, Default)]
pub struct EntityRefFlags {
    /// Entity is burning.
    pub is_on_fire: bool,
    /// Entity is crouching.
    pub is_sneaking: bool,
    /// Entity is sprinting.
    pub is_sprinting: bool,
    /// Entity is swimming.
    pub is_swimming: bool,
    /// Entity is a baby.
    pub is_baby: bool,
}

/// One item stack per equipment slot, indexed by [`EquipmentSlot::index`].
pub type EntityEquipmentSlots = [ItemStack; EquipmentSlot::ALL.len()];

/// Every equipment slot of a living entity.
#[derive(Debug, Clone, Copy)]
pub struct EntityEquipmentRef<'a>(&'a EntityEquipmentSlots);

impl<'a> EntityEquipmentRef<'a> {
    /// Borrows a snapshot of every equipment slot.
    #[must_use]
    pub const fn new(slots: &'a EntityEquipmentSlots) -> Self {
        Self(slots)
    }

    /// Returns the item in the given equipment slot.
    #[must_use]
    pub const fn get(self, slot: EquipmentSlot) -> &'a ItemStack {
        &self.0[slot.index()]
    }

    /// Returns the highest enchantment level from matching equipment slots.
    #[must_use]
    pub fn get_enchantment_level(self, enchantment: &Identifier) -> i32 {
        let Some(definition) = REGISTRY.enchantments.by_key(enchantment) else {
            return 0;
        };
        EquipmentSlot::ALL
            .into_iter()
            .filter(|slot| definition.matching_slot(*slot))
            .filter_map(|slot| {
                let stack = self.get(slot);
                (!stack.is_empty()).then(|| stack.get_enchantment_level(enchantment))
            })
            .max()
            .unwrap_or(0)
    }
}

/// Damage source information for loot context.
#[derive(Debug, Clone, Copy)]
pub struct DamageSourceInfo<'a> {
    /// The damage type identifier.
    pub damage_type: Option<&'a Identifier>,
    /// Tags associated with this damage source.
    pub tags: &'a [Identifier],
    /// Whether this is direct damage (not from a projectile).
    pub is_direct: bool,
}

impl<'a> LootContext<'a> {
    /// Create a new loot context with just an RNG.
    pub fn new(rng: &'a mut (dyn Random + Send)) -> Self {
        Self {
            world: None,
            rng,
            visited: LootVisitation::default(),
            tables: None,
            luck: 0.0,
            additional_cost_component_allowed: false,
            block_state: None,
            tool: None,
            explosion_radius: None,
            killed_by_player: false,
            origin: None,
            game_time: None,
            weather: None,
            this_entity: None,
            killer_entity: None,
            direct_killer_entity: None,
            last_damage_player: None,
            target_entity: None,
            damage_source: None,
            block_entity: None,
            interacting_entity: None,
            dynamic_drops: None,
        }
    }

    /// Supplies named item sources for dynamic entries in this evaluation.
    #[must_use]
    pub const fn with_dynamic_drops(mut self, drops: &'a DynamicDrops<'a>) -> Self {
        self.dynamic_drops = Some(drops);
        self
    }

    pub(super) fn dynamic_items(&self, name: &Identifier) -> Vec<ItemStack> {
        self.dynamic_drops
            .map_or_else(Vec::new, |drops| drops.items(name))
    }

    /// Provides world access without acquiring or retaining a world lock.
    #[must_use]
    pub const fn with_world(mut self, world: &'a World) -> Self {
        self.world = Some(world);
        self
    }

    /// Set the luck value.
    #[must_use]
    pub const fn with_luck(mut self, luck: f32) -> Self {
        self.luck = luck;
        self
    }

    /// Set the block state.
    #[must_use]
    pub const fn with_block_state(mut self, state: BlockStateId) -> Self {
        self.block_state = Some(state);
        self
    }

    /// Set the tool used.
    #[must_use]
    pub const fn with_tool(mut self, tool: &'a ItemStack) -> Self {
        self.tool = Some(tool);
        self
    }

    // TODO: Supply the radius from explosion block-drop callers only when the
    // vanilla interaction mode enables decay.
    /// Set the explosion radius.
    #[must_use]
    pub const fn with_explosion(mut self, radius: f32) -> Self {
        self.explosion_radius = Some(radius);
        self
    }

    /// Set whether killed by player.
    #[must_use]
    pub const fn with_killed_by_player(mut self, killed: bool) -> Self {
        self.killed_by_player = killed;
        self
    }

    /// Set the world origin position.
    #[must_use]
    pub const fn with_origin(mut self, origin: DVec3) -> Self {
        self.origin = Some(origin);
        self
    }

    /// Set the game time.
    #[must_use]
    pub const fn with_game_time(mut self, time: i64) -> Self {
        self.game_time = Some(time);
        self
    }

    /// Set the weather state.
    #[must_use]
    pub const fn with_weather(mut self, weather: WeatherState) -> Self {
        self.weather = Some(weather);
        self
    }

    /// Set the entity being looted.
    #[must_use]
    pub const fn with_this_entity(mut self, entity: EntityRef<'a>) -> Self {
        self.this_entity = Some(entity);
        self
    }

    /// Set the killer entity.
    #[must_use]
    pub const fn with_killer_entity(mut self, entity: EntityRef<'a>) -> Self {
        self.killer_entity = Some(entity);
        self
    }

    /// Set the direct killer entity (e.g., projectile).
    #[must_use]
    pub const fn with_direct_killer_entity(mut self, entity: EntityRef<'a>) -> Self {
        self.direct_killer_entity = Some(entity);
        self
    }

    /// Set the player who dealt the final damage.
    #[must_use]
    pub const fn with_last_damage_player(mut self, entity: EntityRef<'a>) -> Self {
        self.last_damage_player = Some(entity);
        self
    }

    /// Set the damage source information.
    #[must_use]
    pub const fn with_damage_source(mut self, damage_source: DamageSourceInfo<'a>) -> Self {
        self.damage_source = Some(damage_source);
        self
    }

    /// Set the block entity reference.
    #[must_use]
    pub const fn with_block_entity(mut self, block_entity: &'a dyn BlockEntity) -> Self {
        self.block_entity = Some(block_entity);
        self
    }

    /// Set the interacting entity (e.g., player opening a chest).
    #[must_use]
    pub const fn with_interacting_entity(mut self, entity: EntityRef<'a>) -> Self {
        self.interacting_entity = Some(entity);
        self
    }

    /// Get the level of an enchantment on the tool by identifier.
    #[must_use]
    pub fn get_enchantment_level_by_id(&self, enchantment: &Identifier) -> i32 {
        self.tool
            .map_or(0, |t| t.get_enchantment_level(enchantment))
    }

    /// Get an entity reference by target.
    #[must_use]
    pub const fn get_entity(&self, target: LootContextEntity) -> Option<EntityRef<'a>> {
        match target {
            LootContextEntity::This => self.this_entity,
            LootContextEntity::Killer => self.killer_entity,
            LootContextEntity::DirectKiller => self.direct_killer_entity,
            LootContextEntity::KillerPlayer => self.last_damage_player,
            LootContextEntity::Target => self.target_entity,
            LootContextEntity::Interacting => self.interacting_entity,
        }
    }
}

impl LootContext<'_> {
    /// Fails an unsupported operation with the currently evaluating table.
    pub fn unsupported<T>(&self, operation: &'static str) -> OperationResult<T> {
        Err(OperationError::Unsupported {
            table: self.visited.current(),
            operation,
        })
    }

    /// Enchantment level over the attacking living entity's applicable equipment slots.
    #[must_use]
    pub fn attacker_enchantment_level(&self, key: &Identifier) -> i32 {
        if let Some(equipment) = self.killer_entity.and_then(|entity| entity.equipment) {
            return equipment.get_enchantment_level(key);
        }
        let Some(entity) = self
            .killer_entity
            .and_then(|entity| entity.entity)
            .and_then(EntityCast::cast::<Living<'_>>)
        else {
            return 0;
        };
        let Some(enchantment) = REGISTRY.enchantments.by_key(key) else {
            return 0;
        };
        let mut best = 0;
        for slot in EquipmentSlot::ALL {
            if !enchantment.matching_slot(slot) {
                continue;
            }
            entity.with_equipment_slot(slot, &mut |item| {
                if !item.is_empty() {
                    best = best.max(item.get_enchantment_level(key));
                }
            });
        }
        best
    }
}

#[cfg(test)]
mod tests {
    use steel_registry::{init_vanilla_registry, vanilla_enchantments, vanilla_items};

    use super::*;

    #[test]
    fn equipment_enchantment_level_ignores_empty_stacks() {
        init_vanilla_registry();
        let enchantment = &vanilla_enchantments::LOOTING.key;
        let mut sword = ItemStack::new(&vanilla_items::DIAMOND_SWORD);
        sword.set_enchantments(&[(enchantment.clone(), 3)], false);
        sword.set_count(0);
        let mut slots = EntityEquipmentSlots::default();
        slots[EquipmentSlot::MainHand.index()] = sword;

        assert_eq!(
            EntityEquipmentRef::new(&slots).get_enchantment_level(enchantment),
            0
        );
    }
}
