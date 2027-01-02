//! Vanilla Cow entity with variant + sound-variant parity.

use std::sync::Arc;

use steel_macros::entity_behavior;
use steel_registry::cow_sound_variant::{CowSoundVariantRef, CowSoundVariantRegistry};
use steel_registry::cow_variant::{CowVariantRef, CowVariantRegistry};
use steel_registry::data_components::DataComponentMap;
use steel_registry::data_components::vanilla_components::{COW_SOUND_VARIANT, COW_VARIANT};
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::item_stack::ItemStack;
use steel_registry::vanilla_entity_data::CowEntityData;
use steel_registry::{REGISTRY, RegistryReference};
use steel_registry::{SoundVariantRegistry as _, SpawnVariantRegistry as _};
use steel_utils::locks::SyncMutex;
use steel_utils::{BlockPos, BlockStateId};

use super::abstract_cow;
use crate::entity::EntitySpawnReason;
use crate::entity::EntityTable;
use crate::entity::LivingTable;
use crate::entity::MobTable;
use crate::entity::SpawnGroupData;
use crate::entity::ageable;
use crate::entity::ageable::{Age, AgeableProps, AgeableTable};
use crate::entity::animal::{self, AnimalProps, AnimalTable, Breeding};
use crate::entity::prelude::*;
use crate::entity::variant::{self, Variants};
use crate::entity::{
    EntityBase, EntityProps, LivingEntityBase, LivingProps, MobBase, MobProps, SpawnRule,
};
use crate::world::{DifficultyInstance, World};
use crate::worldgen::spawn::finalize::{
    DEFAULT_AGEABLE_GROUP_DATA, Sample, SpawnGroupFactory, required_variant, variant_initializer,
    with_ageable_group,
};
use crate::worldgen::spawn::rules::WorldgenSpawnRule;

/// Vanilla cow entity.
#[entity_behavior(class = "Cow", spawn_rule)]
#[derive(Entity)]
#[entity(save = variant::save, load = variant::load)]
pub struct CowEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    #[entity(component)]
    living_base: LivingEntityBase,
    #[entity(component)]
    mob_base: MobBase,
    #[entity(component)]
    age: Age,
    #[entity(component)]
    breeding: Breeding,
    entity_data: SyncMutex<CowEntityData>,
}

impl FromEntityBase for CowEntity {
    fn from_base(base: EntityBase, entity_type: EntityTypeRef) -> Self {
        let mut entity_data = CowEntityData::new();
        let living_base = LivingEntityBase::new(entity_type, &mut entity_data);
        Self {
            base,
            entity_type,
            living_base,
            mob_base: MobBase::new(abstract_cow::construct),
            age: Age::new(),
            breeding: Breeding::new(),
            entity_data: SyncMutex::new(entity_data),
        }
    }
}

impl AgeableTable for CowEntity {
    const AGEABLE: AgeableProps<Self> = AgeableProps {
        breed_offspring: variant::breed_offspring::<Self>,
        ..abstract_cow::ageable_props()
    };
}

impl AnimalTable for CowEntity {
    const ANIMAL: AnimalProps<Self> = AnimalProps {
        is_food: |_, item_stack| abstract_cow::is_food(item_stack),
        ..abstract_cow::animal_props()
    };
}

impl CowEntity {
    /// Vanilla `SpawnPlacements` predicate: `Animal.checkAnimalSpawnRules`.
    pub(crate) const SPAWN_RULE: SpawnRule = |entity_type, level, spawn_reason, pos, random| {
        animal::check_animal_spawn_rules(entity_type, level, spawn_reason, pos, random)
    };

    pub(crate) const WORLDGEN_SPAWN_RULE: WorldgenSpawnRule =
        WorldgenSpawnRule::new(|level, spawn_reason, pos| {
            animal::check_animal_spawn_placement(level, spawn_reason, pos)
        });

    pub(crate) const WORLDGEN_SPAWN_GROUP: SpawnGroupFactory = |run| {
        with_ageable_group(run, DEFAULT_AGEABLE_GROUP_DATA, (), |(), _, context| {
            let variant = REGISTRY
                .cow_variants
                .select_spawn_variant(context.biome, context.random);
            let sound = required_variant(REGISTRY.cow_sound_variants.pick_random(context.random));
            Sample::typed(variant_initializer(
                variant,
                sound,
                Self::set_variant,
                Self::set_sound_variant,
            ))
        });
    };

    /// `Cow.finalizeSpawn` picks the variants before `super`.
    fn mob_finalize_spawn(
        &self,
        world: &Arc<World>,
        difficulty: DifficultyInstance,
        reason: EntitySpawnReason,
        group_data: Option<SpawnGroupData>,
    ) -> Option<SpawnGroupData> {
        variant::pick_spawn_variants(self, world);
        ageable::finalize_spawn(self, world, difficulty, reason, group_data)
    }

    fn entity_collect_implicit_item_components(&self, components: &mut DataComponentMap) {
        components.set(COW_VARIANT, Some(RegistryReference::new(self.variant())));
        components.set(
            COW_SOUND_VARIANT,
            Some(RegistryReference::new(self.sound_variant())),
        );
    }

    fn entity_apply_implicit_item_components(&self, item_stack: &ItemStack) {
        if let Some(variant) = item_stack.get(COW_VARIANT) {
            self.set_variant(variant.value());
        }
        if let Some(sound_variant) = item_stack.get(COW_SOUND_VARIANT) {
            self.set_sound_variant(sound_variant.value());
        }
    }

    fn entity_play_step_sound(&self, _pos: BlockPos, _block_state: BlockStateId) {
        self.play_sound(self.sound_variant().step_sound, 0.15, 1.0);
    }
}

impl MobTable for CowEntity {
    const MOB: MobProps<Self> = MobProps {
        ambient_sound: |cow| Some(cow.sound_variant().ambient_sound),
        finalize_spawn: Self::mob_finalize_spawn,
        ..abstract_cow::mob_props()
    };
}

impl LivingTable for CowEntity {
    const LIVING: LivingProps<Self> = LivingProps {
        hurt_sound: |cow, _| Some(cow.sound_variant().hurt_sound),
        death_sound: |cow| Some(cow.sound_variant().death_sound),
        ..abstract_cow::living_props()
    };
}

impl Variants for CowEntity {
    type VariantRegistry = CowVariantRegistry;
    type SoundVariantRegistry = CowSoundVariantRegistry;

    fn variant_registry() -> &'static CowVariantRegistry {
        &REGISTRY.cow_variants
    }

    fn sound_variant_registry() -> &'static CowSoundVariantRegistry {
        &REGISTRY.cow_sound_variants
    }

    fn variant(&self) -> CowVariantRef {
        self.entity_data.lock().variant.get().value()
    }

    fn set_variant(&self, variant: CowVariantRef) {
        self.entity_data
            .lock()
            .variant
            .set(RegistryReference::new(variant));
    }

    /// Vanilla `Cow.getSoundSet`.
    fn sound_variant(&self) -> CowSoundVariantRef {
        self.entity_data.lock().sound_variant.get().value()
    }

    fn set_sound_variant(&self, sound_variant: CowSoundVariantRef) {
        self.entity_data
            .lock()
            .sound_variant
            .set(RegistryReference::new(sound_variant));
    }
}

impl EntityTable for CowEntity {
    type Layer = AbstractCowLayer;
    const ENTITY: EntityProps<Self> = EntityProps {
        apply_implicit_item_components: Self::entity_apply_implicit_item_components,
        collect_implicit_item_components: Self::entity_collect_implicit_item_components,
        play_step_sound: Self::entity_play_step_sound,
        ..abstract_cow::entity_props()
    };
}

#[cfg(test)]
mod tests;
