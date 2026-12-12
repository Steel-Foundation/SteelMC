use rustc_hash::FxHashMap;
use simdnbt::ToNbtTag;
use simdnbt::owned::NbtTag;

use steel_utils::Identifier;
use steel_utils::random::Random;

use crate::biome::BiomeRef;
use crate::shared_structs::pick_spawn_conditioned_entry;
use crate::shared_structs::{SpawnConditionEntry, insert_spawn_conditions};

/// Represents a full chicken variant definition from a data pack JSON file.
#[derive(Debug)]
pub struct ChickenVariant {
    pub key: Identifier,
    pub asset_id: Identifier,
    pub baby_asset_id: Identifier,
    pub model: ChickenModelType,
    pub spawn_conditions: &'static [SpawnConditionEntry],
}

/// The model type for the chicken, which can affect its shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ChickenModelType {
    #[default]
    Normal,
    Cold,
}

impl ToNbtTag for &ChickenVariant {
    fn to_nbt_tag(self) -> NbtTag {
        use simdnbt::owned::{NbtCompound, NbtTag};
        let mut compound = NbtCompound::new();
        compound.insert("asset_id", self.asset_id.clone());
        compound.insert("baby_asset_id", self.baby_asset_id.clone());
        compound.insert(
            "model",
            match self.model {
                ChickenModelType::Normal => "normal",
                ChickenModelType::Cold => "cold",
            },
        );
        insert_spawn_conditions(&mut compound, self.spawn_conditions);
        NbtTag::Compound(compound)
    }
}

pub type ChickenVariantRef = &'static ChickenVariant;

pub struct ChickenVariantRegistry {
    chicken_variants_by_id: Vec<ChickenVariantRef>,
    chicken_variants_by_key: FxHashMap<Identifier, usize>,
    allows_registering: bool,
}

impl ChickenVariantRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self {
            chicken_variants_by_id: Vec::new(),
            chicken_variants_by_key: FxHashMap::default(),
            allows_registering: true,
        }
    }
}

impl crate::SpawnVariantRegistry for ChickenVariantRegistry {
    fn select_spawn_variant(
        &self,
        biome: BiomeRef,
        random: &mut impl Random,
    ) -> Option<&'static Self::Entry> {
        // Mirrors vanilla conditioned variant selection against the spawn biome.
        pick_spawn_conditioned_entry(
            self.iter().map(|(_, variant)| variant),
            |variant| variant.spawn_conditions,
            biome,
            random,
        )
    }
}

crate::impl_standard_methods!(
    ChickenVariantRegistry,
    ChickenVariantRef,
    chicken_variants_by_id,
    chicken_variants_by_key,
    allows_registering
);

crate::impl_registry!(
    ChickenVariantRegistry,
    ChickenVariant,
    chicken_variants_by_id,
    chicken_variants_by_key,
    chicken_variants
);
