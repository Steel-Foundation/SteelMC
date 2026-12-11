use std::{collections::BTreeMap, str::FromStr};

use serde::{Deserialize, Deserializer, de::Error as _};

use steel_utils::Identifier;

/// Shared `{"id": ..., "properties": {...}}`-or-bare-string shorthand
/// deserialization, used by both [`BlockStateData`] and [`FluidStateData`]
/// (identical shape, just a `Name`/`Properties` pair either way).
fn deserialize_id_and_properties<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<(Identifier, BTreeMap<String, String>), D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged, deny_unknown_fields)]
    enum Repr {
        Shorthand(Identifier),
        Full {
            id: Identifier,
            #[serde(default)]
            properties: BTreeMap<String, String>,
        },
    }

    Ok(match Repr::deserialize(deserializer)? {
        Repr::Shorthand(id) => (id, BTreeMap::new()),
        Repr::Full { id, properties } => (id, properties),
    })
}

#[derive(Debug, Clone)]
pub struct BlockStateData {
    pub name: Identifier,
    pub properties: BTreeMap<String, String>,
}

impl<'de> Deserialize<'de> for BlockStateData {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let (name, properties) = deserialize_id_and_properties(deserializer)?;
        Ok(Self { name, properties })
    }
}

#[derive(Debug, Clone)]
pub struct FluidStateData {
    pub name: Identifier,
    pub properties: BTreeMap<String, String>,
}

impl<'de> Deserialize<'de> for FluidStateData {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let (name, properties) = deserialize_id_and_properties(deserializer)?;
        Ok(Self { name, properties })
    }
}

pub fn deserialize_tag_identifier<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Identifier, D::Error> {
    let value = String::deserialize(deserializer)?;
    let tag = value.strip_prefix('#').unwrap_or(&value);
    Identifier::from_str(tag).map_err(D::Error::custom)
}

pub fn deserialize_optional_tag_identifier<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Identifier>, D::Error> {
    let Some(value) = Option::<String>::deserialize(deserializer)? else {
        return Ok(None);
    };
    let tag = value.strip_prefix('#').unwrap_or(&value);
    Identifier::from_str(tag)
        .map(Some)
        .map_err(D::Error::custom)
}

#[derive(Deserialize, Debug)]
pub struct SpawnConditionEntry {
    pub(crate) priority: i32,
    #[serde(default)]
    pub(crate) condition: Option<BiomeCondition>,
}

#[derive(Deserialize, Debug)]
pub struct BiomeCondition {
    #[serde(rename = "type")]
    pub(crate) condition_type: String,
    #[serde(deserialize_with = "deserialize_biome_condition_target")]
    pub(crate) biomes: BiomeConditionTarget,
}

#[derive(Debug)]
pub(crate) enum BiomeConditionTarget {
    Tag(Identifier),
    Direct(Identifier),
}

fn deserialize_biome_condition_target<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BiomeConditionTarget, D::Error> {
    let value = String::deserialize(deserializer)?;
    if let Some(tag) = value.strip_prefix('#') {
        return Identifier::from_str(tag)
            .map(BiomeConditionTarget::Tag)
            .map_err(D::Error::custom);
    }

    Identifier::from_str(&value)
        .map(BiomeConditionTarget::Direct)
        .map_err(D::Error::custom)
}

#[derive(Deserialize, Debug)]
pub struct TextComponentJson {
    pub(crate) translate: String,
    #[serde(default)]
    pub(crate) color: Option<String>,
}

#[derive(Deserialize, Debug)]
pub struct ItemStackTemplateJson {
    pub(crate) id: Identifier,
    #[serde(default = "one")]
    pub(crate) count: i32,
    // TODO: add components deserialisation
}

const fn one() -> i32 {
    1
}
