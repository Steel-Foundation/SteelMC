use rustc_hash::FxHashMap;
use simdnbt::ToNbtTag;
use simdnbt::owned::NbtTag;

use steel_utils::Identifier;
use steel_utils::random::Random;

use crate::biome::BiomeRef;
use crate::shared_structs::{
    SpawnConditionEntry, insert_spawn_conditions, pick_spawn_conditioned_entry,
};

/// Represents a full pig variant definition from a data pack JSON file.
#[derive(Debug)]
pub struct PigVariant {
    pub key: Identifier,
    pub asset_id: Identifier,
    pub baby_asset_id: Identifier,
    pub model: PigModelType,
    pub spawn_conditions: &'static [SpawnConditionEntry],
}

/// The model type for the pig, which can affect its shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PigModelType {
    #[default]
    Normal,
    Cold,
}

impl ToNbtTag for &PigVariant {
    fn to_nbt_tag(self) -> NbtTag {
        use simdnbt::owned::{NbtCompound, NbtTag};
        let mut compound = NbtCompound::new();
        compound.insert("asset_id", self.asset_id.clone());
        compound.insert("baby_asset_id", self.baby_asset_id.clone());
        compound.insert(
            "model",
            match self.model {
                PigModelType::Normal => "normal",
                PigModelType::Cold => "cold",
            },
        );
        insert_spawn_conditions(&mut compound, self.spawn_conditions);
        NbtTag::Compound(compound)
    }
}

pub type PigVariantRef = &'static PigVariant;

pub struct PigVariantRegistry {
    pig_variants_by_id: Vec<PigVariantRef>,
    pig_variants_by_key: FxHashMap<Identifier, usize>,
    allows_registering: bool,
}

impl PigVariantRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self {
            pig_variants_by_id: Vec::new(),
            pig_variants_by_key: FxHashMap::default(),
            allows_registering: true,
        }
    }
}

impl crate::SpawnVariantRegistry for PigVariantRegistry {
    fn select_spawn_variant(
        &self,
        biome: BiomeRef,
        random: &mut impl Random,
    ) -> Option<&'static Self::Entry> {
        pick_spawn_conditioned_entry(
            self.iter().map(|(_, variant)| variant),
            |variant| variant.spawn_conditions,
            biome,
            random,
        )
    }
}

crate::impl_standard_methods!(
    PigVariantRegistry,
    PigVariantRef,
    pig_variants_by_id,
    pig_variants_by_key,
    allows_registering
);

crate::impl_registry!(
    PigVariantRegistry,
    PigVariant,
    pig_variants_by_id,
    pig_variants_by_key,
    pig_variants
);

#[cfg(test)]
mod tests {
    use steel_utils::random::legacy_random::LegacyRandom;

    use crate::{
        REGISTRY, SpawnVariantRegistry as _, init_vanilla_registry, vanilla_biomes,
        vanilla_pig_variants,
    };

    #[test]
    fn select_spawn_variant_uses_highest_matching_biome_priority() {
        init_vanilla_registry();

        let mut random = LegacyRandom::from_seed(0);
        assert_eq!(
            REGISTRY
                .pig_variants
                .select_spawn_variant(&vanilla_biomes::DESERT, &mut random)
                .map(|variant| &variant.key),
            Some(&vanilla_pig_variants::WARM.key)
        );

        let mut random = LegacyRandom::from_seed(0);
        assert_eq!(
            REGISTRY
                .pig_variants
                .select_spawn_variant(&vanilla_biomes::SNOWY_PLAINS, &mut random)
                .map(|variant| &variant.key),
            Some(&vanilla_pig_variants::COLD.key)
        );

        let mut random = LegacyRandom::from_seed(0);
        assert_eq!(
            REGISTRY
                .pig_variants
                .select_spawn_variant(&vanilla_biomes::PLAINS, &mut random)
                .map(|variant| &variant.key),
            Some(&vanilla_pig_variants::TEMPERATE.key)
        );
    }
}
