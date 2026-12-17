use serde::{Deserialize, Deserializer, de, de::DeserializeOwned};
use serde_json::{Map, Value};

use super::{
    DoubleBoundsJson, EntityFlagsPredicateJson, EntityPredicateJson, EntityTypePredicateJson,
    EntityTypeSpecificPredicateJson, EntityVehiclePredicateJson, GameType, Ident, Identifier,
    ItemHolderSetJson, LevelBasedValueJson, MobEffectSelectionJson, MovementPredicateJson,
    PlayerPredicateJson, Span, TokenStream, deserialize_present, quote,
};

pub(super) fn slot_to_tokens(slot: &str) -> TokenStream {
    match slot {
        "any" => quote! { EquipmentSlotGroup::Any },
        "hand" => quote! { EquipmentSlotGroup::Hand },
        "mainhand" => quote! { EquipmentSlotGroup::MainHand },
        "offhand" => quote! { EquipmentSlotGroup::OffHand },
        "armor" => quote! { EquipmentSlotGroup::Armor },
        "head" => quote! { EquipmentSlotGroup::Head },
        "chest" => quote! { EquipmentSlotGroup::Chest },
        "legs" => quote! { EquipmentSlotGroup::Legs },
        "feet" => quote! { EquipmentSlotGroup::Feet },
        "body" => quote! { EquipmentSlotGroup::Body },
        other => panic!("Unknown equipment slot group: {other}"),
    }
}

pub(super) fn identifier_token(identifier: &Identifier) -> TokenStream {
    let namespace = identifier.namespace.as_ref();
    let path = identifier.path.as_ref();
    quote! { Identifier::new_static(#namespace, #path) }
}

pub(super) fn damage_type_ref_token(identifier: &Identifier) -> TokenStream {
    assert_eq!(
        identifier.namespace.as_ref(),
        "minecraft",
        "vanilla enchantment damage_type references must use the minecraft namespace: {identifier}"
    );
    let ident = Ident::new(&identifier.path.to_ascii_uppercase(), Span::call_site());
    quote! { &crate::vanilla_damage_types::#ident }
}

pub(super) fn parse_identifier(raw: &str) -> Result<Identifier, String> {
    raw.parse::<Identifier>()
        .map_err(|error| format!("invalid identifier {raw}: {error}"))
}

/// Parses a value that must be a `#`-prefixed tag reference (as opposed to the
/// tag-or-direct-id shapes handled inline elsewhere in this module).
pub(super) fn parse_required_tag(raw: &str) -> Result<Identifier, String> {
    let tag = raw
        .strip_prefix('#')
        .ok_or_else(|| format!("expected a tag reference (`#...`), got {raw}"))?;
    parse_identifier(tag)
}

pub(super) fn deserialize_required_tag<'de, D>(deserializer: D) -> Result<Identifier, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    parse_required_tag(&raw).map_err(de::Error::custom)
}

/// An internally tagged `T` together with its raw `type`, so a `#[serde(other)]`
/// variant can still name the unsupported vanilla type.
#[derive(Debug)]
pub(super) struct TypedJson<T> {
    pub(super) kind: Identifier,
    pub(super) value: T,
}

impl<'de, T: DeserializeOwned> Deserialize<'de> for TypedJson<T> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct Tag {
            #[serde(rename = "type")]
            kind: Identifier,
        }

        let value = Value::deserialize(deserializer)?;
        let Tag { kind } = Tag::deserialize(&value).map_err(de::Error::custom)?;
        let value = T::deserialize(value).map_err(de::Error::custom)?;
        Ok(Self { kind, value })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum GameTypeInput {
    Survival,
    Creative,
    Adventure,
    Spectator,
}

impl From<GameTypeInput> for GameType {
    fn from(value: GameTypeInput) -> Self {
        match value {
            GameTypeInput::Survival => Self::Survival,
            GameTypeInput::Creative => Self::Creative,
            GameTypeInput::Adventure => Self::Adventure,
            GameTypeInput::Spectator => Self::Spectator,
        }
    }
}

#[derive(Deserialize)]
pub(super) struct EntityPredicateInput {
    #[serde(
        default,
        deserialize_with = "deserialize_present",
        rename = "type",
        alias = "minecraft:entity_type"
    )]
    entity_type: Option<EntityTypePredicateJson>,
    #[serde(
        default,
        deserialize_with = "deserialize_present",
        alias = "minecraft:vehicle"
    )]
    vehicle: Option<Map<String, Value>>,
    #[serde(
        default,
        deserialize_with = "deserialize_present",
        alias = "minecraft:flags"
    )]
    flags: Option<EntityFlagsInput>,
    #[serde(
        default,
        deserialize_with = "deserialize_present",
        alias = "minecraft:movement"
    )]
    movement: Option<MovementPredicateJson>,
    #[serde(default, deserialize_with = "deserialize_present")]
    type_specific: Option<TypeSpecificPredicateInput>,
    #[serde(
        default,
        deserialize_with = "deserialize_present",
        rename = "minecraft:type_specific/player"
    )]
    player_type_specific: Option<PlayerPredicateInput>,
    #[serde(flatten)]
    unsupported_fields: Map<String, Value>,
}

#[derive(Deserialize)]
pub(super) struct EntityFlagsInput {
    #[serde(default, deserialize_with = "deserialize_present")]
    is_flying: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_present")]
    is_fall_flying: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_present")]
    is_in_water: Option<bool>,
    #[serde(flatten)]
    unsupported_fields: Map<String, Value>,
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum TypeSpecificPredicateInput {
    #[serde(rename = "minecraft:player")]
    Player(PlayerPredicateInput),
    #[serde(other)]
    Unsupported,
}

#[derive(Deserialize)]
struct PlayerPredicateInput {
    #[serde(default)]
    gamemode: Vec<GameTypeInput>,
    #[serde(default, deserialize_with = "deserialize_present")]
    food: Option<PlayerFoodInput>,
    #[serde(flatten)]
    unsupported_fields: Map<String, Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlayerFoodInput {
    level: PlayerFoodLevelInput,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlayerFoodLevelInput {
    min: i32,
}

impl From<PlayerPredicateInput> for PlayerPredicateJson {
    fn from(value: PlayerPredicateInput) -> Self {
        Self {
            game_modes: value.gamemode.into_iter().map(GameType::from).collect(),
            food_level_min: value.food.map(|food| food.level.min),
            unsupported: !value.unsupported_fields.is_empty(),
        }
    }
}

impl From<EntityFlagsInput> for EntityFlagsPredicateJson {
    fn from(value: EntityFlagsInput) -> Self {
        Self {
            is_flying: value.is_flying,
            is_fall_flying: value.is_fall_flying,
            is_in_water: value.is_in_water,
            unsupported: !value.unsupported_fields.is_empty(),
        }
    }
}

impl TryFrom<EntityPredicateInput> for EntityPredicateJson {
    type Error = String;

    fn try_from(input: EntityPredicateInput) -> Result<Self, Self::Error> {
        let vehicle = input
            .vehicle
            .map_or(EntityVehiclePredicateJson::Any, |vehicle| {
                if vehicle.is_empty() {
                    EntityVehiclePredicateJson::Present
                } else {
                    EntityVehiclePredicateJson::Unsupported
                }
            });

        let type_specific = match (input.type_specific, input.player_type_specific) {
            (Some(_), Some(_)) => {
                return Err(
                    "entity_properties predicate must not contain both type_specific and minecraft:type_specific/player"
                        .to_owned(),
                );
            }
            (Some(TypeSpecificPredicateInput::Player(player)), None) | (None, Some(player)) => {
                EntityTypeSpecificPredicateJson::Player(player.into())
            }
            (Some(TypeSpecificPredicateInput::Unsupported), None) => {
                EntityTypeSpecificPredicateJson::Unsupported
            }
            (None, None) => EntityTypeSpecificPredicateJson::Any,
        };

        Ok(Self {
            entity_type: input.entity_type.unwrap_or(EntityTypePredicateJson::Any),
            vehicle,
            movement: input.movement.map(Box::new),
            flags: input.flags.map_or_else(
                EntityFlagsPredicateJson::any,
                EntityFlagsPredicateJson::from,
            ),
            type_specific,
            unsupported: !input.unsupported_fields.is_empty(),
        })
    }
}

impl TryFrom<String> for EntityTypePredicateJson {
    type Error = String;

    fn try_from(raw: String) -> Result<Self, Self::Error> {
        if let Some(tag) = raw.strip_prefix('#') {
            return Ok(Self::Tag(parse_identifier(tag)?));
        }
        Ok(Self::Type(parse_identifier(&raw)?))
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum ItemHolderSetInput {
    Single(String),
    Direct(Vec<String>),
}

impl TryFrom<ItemHolderSetInput> for ItemHolderSetJson {
    type Error = String;

    fn try_from(input: ItemHolderSetInput) -> Result<Self, Self::Error> {
        match input {
            ItemHolderSetInput::Single(raw) => {
                if let Some(tag) = raw.strip_prefix('#') {
                    Ok(Self::Tag(parse_identifier(tag)?))
                } else {
                    Ok(Self::Direct(vec![parse_identifier(&raw)?]))
                }
            }
            ItemHolderSetInput::Direct(items) => {
                let items = items
                    .into_iter()
                    .map(|item| {
                        if item.starts_with('#') {
                            return Err(
                                "match_tool direct item lists cannot contain tags".to_owned()
                            );
                        }
                        parse_identifier(&item)
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(Self::Direct(items))
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum SoundListInput {
    Single(Identifier),
    Multiple(Vec<Identifier>),
}

pub(super) fn deserialize_sound_list<'de, D>(deserializer: D) -> Result<Vec<Identifier>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(match SoundListInput::deserialize(deserializer)? {
        SoundListInput::Single(sound) => vec![sound],
        SoundListInput::Multiple(sounds) => sounds,
    })
}

#[derive(Deserialize)]
enum EnchantmentLevelType {
    #[serde(rename = "minecraft:enchantment_level")]
    EnchantmentLevel,
}

#[derive(Deserialize)]
struct EnchantmentLevelValueInput {
    #[serde(rename = "type")]
    _kind: EnchantmentLevelType,
    amount: LevelBasedValueJson,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RandomChanceValueInput {
    EnchantmentLevel(EnchantmentLevelValueInput),
    Value(LevelBasedValueJson),
}

pub(super) fn deserialize_random_chance<'de, D>(
    deserializer: D,
) -> Result<LevelBasedValueJson, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(match RandomChanceValueInput::deserialize(deserializer)? {
        RandomChanceValueInput::EnchantmentLevel(input) => input.amount,
        RandomChanceValueInput::Value(value) => value,
    })
}

impl TryFrom<String> for MobEffectSelectionJson {
    type Error = String;

    fn try_from(raw: String) -> Result<Self, Self::Error> {
        if let Some(tag) = raw.strip_prefix('#') {
            return Ok(Self::UnsupportedTag(parse_identifier(tag)?));
        }
        Ok(Self::Single(parse_identifier(&raw)?))
    }
}

/// Explode `immune_blocks`: Steel only supports a block tag, not a direct block list.
pub(super) fn deserialize_immune_blocks_tag<'de, D>(
    deserializer: D,
) -> Result<Option<Identifier>, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = String::deserialize(deserializer).map_err(|error| {
        de::Error::custom(format!(
            "explode `immune_blocks` must be a block tag (direct block lists are unsupported): {error}"
        ))
    })?;
    parse_required_tag(&raw)
        .map(Some)
        .map_err(de::Error::custom)
}

/// A particle without options beyond its type; particle options are unsupported in
/// enchantment effects.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SimpleParticleInput {
    #[serde(rename = "type")]
    kind: Identifier,
}

pub(super) fn deserialize_simple_particle<'de, D>(deserializer: D) -> Result<Identifier, D::Error>
where
    D: Deserializer<'de>,
{
    SimpleParticleInput::deserialize(deserializer).map(|particle| particle.kind)
}

/// Vanilla `MinMaxBounds.Doubles`: a number for an exact value, or `{min, max}`.
#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum DoubleBoundsInput {
    Exact(f64),
    Range(DoubleRangeInput),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DoubleRangeInput {
    #[serde(default, deserialize_with = "deserialize_present")]
    min: Option<f64>,
    #[serde(default, deserialize_with = "deserialize_present")]
    max: Option<f64>,
}

impl TryFrom<DoubleBoundsInput> for DoubleBoundsJson {
    type Error = String;

    fn try_from(input: DoubleBoundsInput) -> Result<Self, Self::Error> {
        let (min, max) = match input {
            DoubleBoundsInput::Exact(exact) => (Some(exact), Some(exact)),
            DoubleBoundsInput::Range(range) => (range.min, range.max),
        };
        if let (Some(min), Some(max)) = (min, max)
            && min > max
        {
            return Err("bounds min must not exceed max".to_owned());
        }
        Ok(Self { min, max })
    }
}
