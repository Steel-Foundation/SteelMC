use rustc_hash::FxHashMap;
use simdnbt::ToNbtTag;
use simdnbt::owned::NbtTag;

use steel_utils::Identifier;

use crate::environment_attribute::EnvironmentAttributeMap;
use crate::timeline::{Timeline, TimelineRef};
use crate::world_clock::WorldClockRef;
use crate::{REGISTRY, RegistryHolderSet, TaggedRegistryExt as _};

/// Represents a full dimension type definition from a data pack JSON file.
#[derive(Debug)]
pub struct DimensionType {
    pub key: Identifier,
    pub has_fixed_time: bool,
    pub has_skylight: bool,
    pub has_ceiling: bool,
    pub coordinate_scale: f64,
    pub min_y: i32,
    pub height: i32,
    pub logical_height: i32,
    pub infiniburn: &'static str,
    pub ambient_light: f32,
    pub default_clock: Option<WorldClockRef>,
    /// Timelines whose tracks layer this dimension's environment attributes.
    pub timelines: RegistryHolderSet<Timeline>,
    pub has_ender_dragon_fight: bool,
    pub monster_spawn_light_level: MonsterSpawnLightLevel,
    pub monster_spawn_block_light_limit: i32,

    pub skybox: Option<&'static str>,
    pub cardinal_light: Option<&'static str>,

    /// Constant environment attribute layer of this dimension.
    pub attributes: EnvironmentAttributeMap,
}

impl DimensionType {
    /// Brightness multiplier indexed by vanilla moon phase.
    pub const MOON_BRIGHTNESS_PER_PHASE: [f32; 8] = [1.0, 0.75, 0.5, 0.25, 0.0, 0.25, 0.5, 0.75];

    /// Resolves `timelines` to the timelines it names.
    #[must_use]
    pub fn timelines(&self) -> Vec<TimelineRef> {
        match &self.timelines {
            RegistryHolderSet::Tag(tag) => REGISTRY.timelines.iter_tag(tag.as_ref()).collect(),
            RegistryHolderSet::Direct(timelines) => timelines.clone(),
        }
    }

    #[must_use]
    pub fn get_teleportation_scale(last_dimension_type: &Self, new_dimension_type: &Self) -> f64 {
        last_dimension_type.coordinate_scale / new_dimension_type.coordinate_scale
    }
}

/// Represents the complex structure for monster spawn light level.
#[derive(Debug)]
pub enum MonsterSpawnLightLevel {
    Simple(i32),
    Complex {
        distribution_type: &'static str,
        min_inclusive: i32,
        max_inclusive: i32,
    },
}

impl ToNbtTag for &DimensionType {
    fn to_nbt_tag(self) -> NbtTag {
        use simdnbt::owned::{NbtCompound, NbtTag};
        let mut compound = NbtCompound::new();

        // Top-level fields
        // Vanilla's codec omits the field when it holds the false default.
        if self.has_fixed_time {
            compound.insert("has_fixed_time", true);
        }
        compound.insert("has_skylight", self.has_skylight);
        compound.insert("has_ceiling", self.has_ceiling);
        compound.insert("coordinate_scale", self.coordinate_scale);
        compound.insert("min_y", self.min_y);
        compound.insert("height", self.height);
        compound.insert("logical_height", self.logical_height);
        compound.insert("infiniburn", self.infiniburn);
        compound.insert("ambient_light", self.ambient_light);
        compound.insert("has_ender_dragon_fight", self.has_ender_dragon_fight);
        if let Some(clock) = self.default_clock {
            compound.insert("default_clock", clock.key.to_string().as_str());
        }
        // Vanilla omits the field when it holds the empty default.
        if !matches!(&self.timelines, RegistryHolderSet::Direct(timelines) if timelines.is_empty())
        {
            compound.insert("timelines", self.timelines.clone().to_nbt_tag());
        }
        if let Some(skybox) = self.skybox {
            compound.insert("skybox", skybox);
        }
        if let Some(cardinal_light) = self.cardinal_light {
            compound.insert("cardinal_light", cardinal_light);
        }
        compound.insert(
            "monster_spawn_light_level",
            match &self.monster_spawn_light_level {
                MonsterSpawnLightLevel::Simple(v) => NbtTag::Int(*v),
                MonsterSpawnLightLevel::Complex {
                    distribution_type,
                    min_inclusive,
                    max_inclusive,
                } => {
                    let mut inner = NbtCompound::new();
                    inner.insert("type", *distribution_type);
                    inner.insert("min_inclusive", *min_inclusive);
                    inner.insert("max_inclusive", *max_inclusive);
                    NbtTag::Compound(inner)
                }
            },
        );
        compound.insert(
            "monster_spawn_block_light_limit",
            self.monster_spawn_block_light_limit,
        );

        if let Some(attributes) = self.attributes.to_sync_nbt() {
            compound.insert("attributes", attributes);
        }

        NbtTag::Compound(compound)
    }
}

pub type DimensionTypeRef = &'static DimensionType;

pub struct DimensionTypeRegistry {
    dimension_types_by_id: Vec<DimensionTypeRef>,
    dimension_types_by_key: FxHashMap<Identifier, usize>,
    allows_registering: bool,
}

impl DimensionTypeRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self {
            dimension_types_by_id: Vec::new(),
            dimension_types_by_key: FxHashMap::default(),
            allows_registering: true,
        }
    }

    #[must_use]
    pub fn get_ids(&self) -> Vec<Identifier> {
        self.dimension_types_by_key.keys().cloned().collect()
    }
}

crate::impl_standard_methods!(
    DimensionTypeRegistry,
    DimensionTypeRef,
    dimension_types_by_id,
    dimension_types_by_key,
    allows_registering
);

crate::impl_registry!(
    DimensionTypeRegistry,
    DimensionType,
    dimension_types_by_id,
    dimension_types_by_key,
    dimension_types
);

#[cfg(test)]
mod tests {
    use crate::dimension_type::DimensionType;
    use crate::vanilla_dimension_types::{OVERWORLD, THE_END, THE_NETHER};

    #[test]
    fn teleportation_scale_matches_vanilla_coordinate_ratio() {
        assert_eq!(
            DimensionType::get_teleportation_scale(&OVERWORLD, &THE_NETHER),
            0.125
        );
        assert_eq!(
            DimensionType::get_teleportation_scale(&THE_NETHER, &OVERWORLD),
            8.0
        );
        assert_eq!(
            DimensionType::get_teleportation_scale(&THE_END, &THE_NETHER),
            0.125
        );
    }
}
