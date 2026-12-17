use proc_macro2::{Ident, Span, TokenStream};
use quote::quote;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Map, Value};

use super::{
    DamageSourcePredicateJson, DamageSourceTagPredicateJson, DoubleBoundsJson,
    EnchantmentTargetJson, EntityEffectJson, EntityFlagsPredicateJson, EntityPredicateJson,
    EntityTargetJson, EntityTypePredicateJson, EntityTypeSpecificPredicateJson,
    EntityVehiclePredicateJson, ExplodeEffectJson, ExplosionInteractionJson, GameType, Ident,
    Identifier, ItemHolderSetJson, LevelBasedValueJson, MobEffectSelectionJson,
    MovementPredicateJson, PlayerPredicateJson, RequirementsJson, Span, TokenStream, quote,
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

pub(super) fn parse_required_tag(raw: &str) -> Result<Identifier, String> {
    let tag = raw
        .strip_prefix('#')
        .ok_or_else(|| format!("expected a tag reference (#...), got {raw}"))?;
    parse_identifier(tag)
}

fn decode<T: DeserializeOwned>(value: &Value, description: &str) -> Result<T, String> {
    serde_json::from_value(value.clone()).map_err(|error| format!("invalid {description}: {error}"))
}

fn deserialize_present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
struct TaggedObject {
    #[serde(rename = "type")]
    kind: String,
    #[serde(flatten)]
    _fields: Map<String, Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum EntityTargetInput {
    This,
    Attacker,
    DirectAttacker,
}

impl From<EntityTargetInput> for EntityTargetJson {
    fn from(value: EntityTargetInput) -> Self {
        match value {
            EntityTargetInput::This => Self::This,
            EntityTargetInput::Attacker => Self::Attacker,
            EntityTargetInput::DirectAttacker => Self::DirectAttacker,
        }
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
struct EntityPredicateInput {
    #[serde(
        default,
        deserialize_with = "deserialize_present",
        rename = "type",
        alias = "minecraft:entity_type"
    )]
    entity_type: Option<String>,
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
    #[serde(default, deserialize_with = "deserialize_present")]
    type_specific: Option<Map<String, Value>>,
    #[serde(
        default,
        deserialize_with = "deserialize_present",
        rename = "minecraft:type_specific/player"
    )]
    player_type_specific: Option<Map<String, Value>>,
    #[serde(flatten)]
    unsupported_fields: Map<String, Value>,
}

#[derive(Deserialize)]
struct EntityFlagsInput {
    #[serde(default, deserialize_with = "deserialize_present")]
    is_fall_flying: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_present")]
    is_in_water: Option<bool>,
    #[serde(flatten)]
    unsupported_fields: Map<String, Value>,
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
struct TypedPlayerPredicateInput {
    #[serde(rename = "type")]
    _kind: String,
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

fn player_predicate(
    game_modes: Vec<GameTypeInput>,
    food: Option<PlayerFoodInput>,
    unsupported: bool,
) -> PlayerPredicateJson {
    PlayerPredicateJson {
        game_modes: game_modes.into_iter().map(GameType::from).collect(),
        food_level_min: food.map(|food| food.level.min),
        unsupported,
    }
}

pub(super) fn parse_entity_predicate_json(value: &Value) -> Result<EntityPredicateJson, String> {
    let input: EntityPredicateInput = decode(value, "entity_properties predicate")?;

    let entity_type = input
        .entity_type
        .as_deref()
        .map(parse_entity_type_predicate)
        .transpose()?
        .unwrap_or(EntityTypePredicateJson::Any);

    let vehicle = input
        .vehicle
        .map_or(EntityVehiclePredicateJson::Any, |vehicle| {
            if vehicle.is_empty() {
                EntityVehiclePredicateJson::Present
            } else {
                EntityVehiclePredicateJson::Unsupported
            }
        });

    let flags = input
        .flags
        .map_or_else(EntityFlagsPredicateJson::any, |flags| {
            EntityFlagsPredicateJson {
                is_fall_flying: flags.is_fall_flying,
                is_in_water: flags.is_in_water,
                unsupported: !flags.unsupported_fields.is_empty(),
            }
        });

    let type_specific = match (input.type_specific, input.player_type_specific) {
        (Some(_), Some(_)) => {
            return Err(
                "entity_properties predicate must not contain both type_specific and minecraft:type_specific/player"
                    .to_owned(),
            );
        }
        (Some(value), None) => parse_type_specific_predicate_json(&Value::Object(value))?,
        (None, Some(value)) => {
            let player: PlayerPredicateInput = decode(&Value::Object(value), "player predicate")?;
            EntityTypeSpecificPredicateJson::Player(player_predicate(
                player.gamemode,
                player.food,
                !player.unsupported_fields.is_empty(),
            ))
        }
        (None, None) => EntityTypeSpecificPredicateJson::Any,
    };

    Ok(EntityPredicateJson {
        entity_type,
        vehicle,
        flags,
        type_specific,
        unsupported: !input.unsupported_fields.is_empty(),
    })
}

fn parse_entity_type_predicate(raw: &str) -> Result<EntityTypePredicateJson, String> {
    if let Some(tag) = raw.strip_prefix('#') {
        return Ok(EntityTypePredicateJson::Tag(parse_identifier(tag)?));
    }
    Ok(EntityTypePredicateJson::Type(parse_identifier(raw)?))
}

fn parse_type_specific_predicate_json(
    value: &Value,
) -> Result<EntityTypeSpecificPredicateJson, String> {
    let tagged: TaggedObject = decode(value, "entity type_specific predicate")?;
    if tagged.kind != "minecraft:player" {
        return Ok(EntityTypeSpecificPredicateJson::Unsupported);
    }

    let player: TypedPlayerPredicateInput = decode(value, "player predicate")?;
    Ok(EntityTypeSpecificPredicateJson::Player(player_predicate(
        player.gamemode,
        player.food,
        !player.unsupported_fields.is_empty(),
    )))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DamageSourcePredicateInput {
    #[serde(default)]
    tags: Vec<DamageSourceTagPredicateInput>,
    #[serde(default, deserialize_with = "deserialize_present")]
    is_direct: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DamageSourceTagPredicateInput {
    id: String,
    expected: bool,
}

pub(super) fn parse_damage_source_predicate_json(
    value: &Value,
) -> Result<DamageSourcePredicateJson, String> {
    let input: DamageSourcePredicateInput = decode(value, "damage_source_properties predicate")?;
    let tags = input
        .tags
        .into_iter()
        .map(|tag| {
            Ok(DamageSourceTagPredicateJson {
                tag: parse_required_tag(&tag.id)?,
                expected: tag.expected,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;

    Ok(DamageSourcePredicateJson {
        tags,
        is_direct: input.is_direct,
    })
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ItemHolderSetInput {
    Single(String),
    Direct(Vec<String>),
}

fn convert_item_holder_set(input: ItemHolderSetInput) -> Result<ItemHolderSetJson, String> {
    match input {
        ItemHolderSetInput::Single(raw) => {
            if let Some(tag) = raw.strip_prefix('#') {
                Ok(ItemHolderSetJson::Tag(parse_identifier(tag)?))
            } else {
                Ok(ItemHolderSetJson::Direct(vec![parse_identifier(&raw)?]))
            }
        }
        ItemHolderSetInput::Direct(items) => {
            let items = items
                .into_iter()
                .map(|item| {
                    if item.starts_with('#') {
                        return Err("match_tool direct item lists cannot contain tags".to_owned());
                    }
                    parse_identifier(&item)
                })
                .collect::<Result<Vec<_>, _>>()?;
            Ok(ItemHolderSetJson::Direct(items))
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum SoundListInput {
    Single(Identifier),
    Multiple(Vec<Identifier>),
}

fn parse_sound_list_json(value: SoundListInput) -> Vec<Identifier> {
    match value {
        SoundListInput::Single(sound) => vec![sound],
        SoundListInput::Multiple(sounds) => sounds,
    }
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

fn parse_random_chance_value(value: &Value) -> Result<LevelBasedValueJson, String> {
    match decode(value, "random_chance value")? {
        RandomChanceValueInput::EnchantmentLevel(input) => Ok(input.amount),
        RandomChanceValueInput::Value(value) => Ok(value),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AllOfEffectInput {
    #[serde(rename = "type")]
    _kind: String,
    effects: Vec<super::EntityEffectJson>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChangeItemDamageEffectInput {
    #[serde(rename = "type")]
    _kind: String,
    amount: LevelBasedValueJson,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApplyExhaustionEffectInput {
    #[serde(rename = "type")]
    _kind: String,
    amount: LevelBasedValueJson,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApplyImpulseEffectInput {
    #[serde(rename = "type")]
    _kind: String,
    direction: [f64; 3],
    coordinate_scale: [f64; 3],
    magnitude: LevelBasedValueJson,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DamageEntityEffectInput {
    #[serde(rename = "type")]
    _kind: String,
    min_damage: LevelBasedValueJson,
    max_damage: LevelBasedValueJson,
    damage_type: Identifier,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlaySoundEffectInput {
    #[serde(rename = "type")]
    _kind: String,
    sound: SoundListInput,
    volume: f32,
    pitch: f32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IgniteEffectInput {
    #[serde(rename = "type")]
    _kind: String,
    duration: LevelBasedValueJson,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApplyMobEffectInput {
    #[serde(rename = "type")]
    _kind: String,
    to_apply: String,
    min_duration: LevelBasedValueJson,
    max_duration: LevelBasedValueJson,
    min_amplifier: LevelBasedValueJson,
    max_amplifier: LevelBasedValueJson,
}

fn parse_mob_effect_selection(raw: &str) -> Result<MobEffectSelectionJson, String> {
    if let Some(tag) = raw.strip_prefix('#') {
        return Ok(MobEffectSelectionJson::UnsupportedTag(parse_identifier(
            tag,
        )?));
    }
    Ok(MobEffectSelectionJson::Single(parse_identifier(raw)?))
}

pub(super) fn parse_entity_effect_json(value: &Value) -> Result<super::EntityEffectJson, String> {
    use super::EntityEffectJson;

    let tagged: TaggedObject = decode(value, "enchantment entity effect")?;
    match tagged.kind.as_str() {
        "minecraft:all_of" => {
            let input: AllOfEffectInput = decode(value, "all_of entity effect")?;
            Ok(EntityEffectJson::AllOf(input.effects))
        }
        "minecraft:change_item_damage" => {
            let input: ChangeItemDamageEffectInput = decode(value, "change_item_damage effect")?;
            Ok(EntityEffectJson::ChangeItemDamage {
                amount: input.amount,
            })
        }
        "minecraft:apply_exhaustion" => {
            let input: ApplyExhaustionEffectInput = decode(value, "apply_exhaustion effect")?;
            Ok(EntityEffectJson::ApplyExhaustion {
                amount: input.amount,
            })
        }
        "minecraft:apply_impulse" => {
            let input: ApplyImpulseEffectInput = decode(value, "apply_impulse effect")?;
            Ok(EntityEffectJson::ApplyImpulse {
                direction: input.direction,
                coordinate_scale: input.coordinate_scale,
                magnitude: input.magnitude,
            })
        }
        "minecraft:damage_entity" => {
            let input: DamageEntityEffectInput = decode(value, "damage_entity effect")?;
            Ok(EntityEffectJson::DamageEntity {
                min_damage: input.min_damage,
                max_damage: input.max_damage,
                damage_type: input.damage_type,
            })
        }
        "minecraft:play_sound" => {
            let input: PlaySoundEffectInput = decode(value, "play_sound effect")?;
            Ok(EntityEffectJson::PlaySound {
                sounds: parse_sound_list_json(input.sound),
                volume: input.volume,
                pitch: input.pitch,
            })
        }
        "minecraft:ignite" => {
            let input: IgniteEffectInput = decode(value, "ignite effect")?;
            Ok(EntityEffectJson::Ignite {
                duration: input.duration,
            })
        }
        "minecraft:apply_mob_effect" => {
            let input: ApplyMobEffectInput = decode(value, "apply_mob_effect effect")?;
            Ok(EntityEffectJson::ApplyMobEffect {
                to_apply: parse_mob_effect_selection(&input.to_apply)?,
                min_duration: input.min_duration,
                max_duration: input.max_duration,
                min_amplifier: input.min_amplifier,
                max_amplifier: input.max_amplifier,
            })
        }
        "minecraft:explode" => Ok(EntityEffectJson::Explode(Box::new(
            parse_explode_effect_json(object)?,
        ))),
        _ => Ok(EntityEffectJson::Unsupported {
            effect_type: parse_identifier(&tagged.kind)?,
        }),
    }
}

#[derive(Deserialize)]
struct AllOfRequirementsInput {
    #[serde(rename = "type")]
    _kind: String,
    terms: Vec<RequirementsJson>,
}

fn parse_explode_effect_json(
    object: &serde_json::Map<String, serde_json::Value>,
) -> Result<ExplodeEffectJson, String> {
    for key in object.keys() {
        if !matches!(
            key.as_str(),
            "type"
                | "attribute_to_user"
                | "damage_type"
                | "knockback_multiplier"
                | "immune_blocks"
                | "offset"
                | "radius"
                | "create_fire"
                | "block_interaction"
                | "small_particle"
                | "large_particle"
                | "sound"
        ) {
            // Includes `block_particles`: Steel only supports vanilla's empty default.
            return Err(format!("unsupported explode effect field `{key}`"));
        }
    }

    let immune_blocks_tag = match object.get("immune_blocks") {
        Some(serde_json::Value::String(raw)) => Some(parse_required_tag(raw).map_err(|error| {
            format!("explode `immune_blocks` must be a block tag (direct block lists are unsupported): {error}")
        })?),
        Some(_) => {
            return Err(
                "explode `immune_blocks` must be a block tag (direct block lists are unsupported)"
                    .to_owned(),
            );
        }
        None => None,
    };

    Ok(ExplodeEffectJson {
        attribute_to_user: optional_bool_field(object, "attribute_to_user")?.unwrap_or(false),
        damage_type: object
            .get("damage_type")
            .map(|value| {
                value
                    .as_str()
                    .ok_or_else(|| "explode `damage_type` must be a string".to_owned())
                    .and_then(parse_identifier)
            })
            .transpose()?,
        knockback_multiplier: object
            .get("knockback_multiplier")
            .map(parse_level_based_value_json)
            .transpose()?,
        immune_blocks_tag,
        offset: object
            .get("offset")
            .map(parse_vec3_json)
            .transpose()?
            .unwrap_or([0.0; 3]),
        radius: parse_level_based_value_json(object_field(object, "radius")?)?,
        create_fire: optional_bool_field(object, "create_fire")?.unwrap_or(false),
        block_interaction: parse_explosion_interaction(&string_field(
            object,
            "block_interaction",
        )?)?,
        small_particle: parse_simple_particle_json(object_field(object, "small_particle")?)?,
        large_particle: parse_simple_particle_json(object_field(object, "large_particle")?)?,
        sound: object_field(object, "sound")?
            .as_str()
            .ok_or_else(|| {
                "explode `sound` must be a sound event id (inline sound events are unsupported)"
                    .to_owned()
            })
            .and_then(parse_identifier)?,
    })
}

fn parse_explosion_interaction(raw: &str) -> Result<ExplosionInteractionJson, String> {
    match raw {
        "none" => Ok(ExplosionInteractionJson::None),
        "block" => Ok(ExplosionInteractionJson::Block),
        "mob" => Ok(ExplosionInteractionJson::Mob),
        "tnt" => Ok(ExplosionInteractionJson::Tnt),
        "trigger" => Ok(ExplosionInteractionJson::Trigger),
        other => Err(format!("unknown explosion block_interaction `{other}`")),
    }
}

/// Parses a particle that carries no options beyond its type.
fn parse_simple_particle_json(value: &serde_json::Value) -> Result<Identifier, String> {
    let Some(object) = value.as_object() else {
        return Err("particle must be an object".to_owned());
    };
    if let Some(key) = object.keys().find(|key| *key != "type") {
        return Err(format!(
            "particle options are unsupported in enchantment effects (field `{key}`)"
        ));
    }
    parse_identifier(&string_field(object, "type")?)
}

pub(super) fn parse_vec3_json(value: &serde_json::Value) -> Result<[f64; 3], String> {
    let Some(values) = value.as_array() else {
        return Err("vec3 must be an array".to_owned());
    };
    let [x, y, z] = values.as_slice() else {
        return Err("vec3 must have exactly three values".to_owned());
    };

    Ok([
        x.as_f64()
            .ok_or_else(|| "vec3 x must be a number".to_owned())?,
        y.as_f64()
            .ok_or_else(|| "vec3 y must be a number".to_owned())?,
        z.as_f64()
            .ok_or_else(|| "vec3 z must be a number".to_owned())?,
    ])
}

#[derive(Deserialize)]
struct AnyOfRequirementsInput {
    #[serde(rename = "type")]
    _kind: String,
    terms: Vec<RequirementsJson>,
}

#[derive(Deserialize)]
struct InvertedRequirementsInput {
    #[serde(rename = "type")]
    _kind: String,
    term: Box<RequirementsJson>,
}

#[derive(Deserialize)]
struct EntityPropertiesRequirementsInput {
    #[serde(rename = "type")]
    _kind: String,
    entity: EntityTargetInput,
    predicate: Value,
}

#[derive(Deserialize)]
struct DamageSourcePropertiesRequirementsInput {
    #[serde(rename = "type")]
    _kind: String,
    predicate: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RandomChanceRequirementsInput {
    #[serde(rename = "type")]
    _kind: String,
    chance: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MatchToolRequirementsInput {
    #[serde(rename = "type")]
    _kind: String,
    predicate: MatchToolPredicateInput,
}

pub(super) fn parse_entity_predicate_json(
    value: &serde_json::Value,
) -> Result<EntityPredicateJson, String> {
    let Some(object) = value.as_object() else {
        return Err("entity_properties predicate must be an object".to_owned());
    };
    let unsupported = object.keys().any(|key| {
        !matches!(
            key.as_str(),
            "type"
                | "minecraft:entity_type"
                | "vehicle"
                | "minecraft:vehicle"
                | "flags"
                | "minecraft:flags"
                | "movement"
                | "minecraft:movement"
                | "type_specific"
                | "minecraft:type_specific/player"
        )
    });
    let entity_type = match aliased_object_field(object, &["type", "minecraft:entity_type"])? {
        Some(serde_json::Value::String(raw)) => parse_entity_type_predicate(raw)?,
        Some(_) => return Err("entity_properties predicate `type` must be a string".to_owned()),
        None => EntityTypePredicateJson::Any,
    };
    let vehicle = match aliased_object_field(object, &["vehicle", "minecraft:vehicle"])? {
        Some(serde_json::Value::Object(vehicle)) if vehicle.is_empty() => {
            EntityVehiclePredicateJson::Present
        }
        Some(serde_json::Value::Object(_)) => EntityVehiclePredicateJson::Unsupported,
        Some(_) => return Err("entity_properties predicate `vehicle` must be an object".to_owned()),
        None => EntityVehiclePredicateJson::Any,
    };
    let flags = aliased_object_field(object, &["flags", "minecraft:flags"])?
        .map(parse_entity_flags_predicate_json)
        .transpose()?
        .unwrap_or_else(EntityFlagsPredicateJson::any);
    let movement = aliased_object_field(object, &["movement", "minecraft:movement"])?
        .map(parse_movement_predicate_json)
        .transpose()?
        .map(Box::new);
    let type_specific =
        match aliased_object_field(object, &["type_specific", "minecraft:type_specific/player"])? {
            Some(value) if object.contains_key("minecraft:type_specific/player") => {
                EntityTypeSpecificPredicateJson::Player(parse_player_predicate_json(value, false)?)
            }
            Some(value) => parse_type_specific_predicate_json(value)?,
            None => EntityTypeSpecificPredicateJson::Any,
        };

    Ok(EntityPredicateJson {
        entity_type,
        vehicle,
        flags,
        movement,
        type_specific,
        unsupported,
    })
}

fn parse_movement_predicate_json(
    value: &serde_json::Value,
) -> Result<MovementPredicateJson, String> {
    let Some(object) = value.as_object() else {
        return Err("movement predicate must be an object".to_owned());
    };
    let mut movement = MovementPredicateJson::default();
    for (key, value) in object {
        let bounds = match key.as_str() {
            "x" => &mut movement.x,
            "y" => &mut movement.y,
            "z" => &mut movement.z,
            "speed" => &mut movement.speed,
            "horizontal_speed" => &mut movement.horizontal_speed,
            "vertical_speed" => &mut movement.vertical_speed,
            "fall_distance" => &mut movement.fall_distance,
            other => return Err(format!("unknown movement predicate field `{other}`")),
        };
        *bounds = parse_double_bounds_json(value)
            .map_err(|error| format!("movement predicate `{key}`: {error}"))?;
    }
    Ok(movement)
}

/// Parses vanilla `MinMaxBounds.Doubles`: a number for an exact value, or `{min, max}`.
fn parse_double_bounds_json(value: &serde_json::Value) -> Result<DoubleBoundsJson, String> {
    if let Some(exact) = value.as_f64() {
        return Ok(DoubleBoundsJson {
            min: Some(exact),
            max: Some(exact),
        });
    }
    let Some(object) = value.as_object() else {
        return Err("bounds must be a number or an object".to_owned());
    };
    let bound = |field: &str| -> Result<Option<f64>, String> {
        object
            .get(field)
            .map(|value| {
                value
                    .as_f64()
                    .ok_or_else(|| format!("bounds `{field}` must be a number"))
            })
            .transpose()
    };
    if let Some(key) = object.keys().find(|key| *key != "min" && *key != "max") {
        return Err(format!("unknown bounds field `{key}`"));
    }
    let bounds = DoubleBoundsJson {
        min: bound("min")?,
        max: bound("max")?,
    };
    if let (Some(min), Some(max)) = (bounds.min, bounds.max)
        && min > max
    {
        return Err("bounds min must not exceed max".to_owned());
    }
    Ok(bounds)
}

pub(super) fn aliased_object_field<'a>(
    object: &'a serde_json::Map<String, serde_json::Value>,
    fields: &[&str],
) -> Result<Option<&'a serde_json::Value>, String> {
    let mut found: Option<(&str, &serde_json::Value)> = None;
    for field in fields {
        if let Some(value) = object.get(*field) {
            if let Some(previous) = found {
                let previous_field = previous.0;
                return Err(format!(
                    "entity_properties predicate must not contain both `{previous_field}` and `{field}`"
                ));
            }
            found = Some((*field, value));
        }
    }

    Ok(found.map(|(_, value)| value))
}

pub(super) fn parse_entity_flags_predicate_json(
    value: &serde_json::Value,
) -> Result<EntityFlagsPredicateJson, String> {
    let Some(object) = value.as_object() else {
        return Err("entity flags predicate must be an object".to_owned());
    };
    let unsupported = object
        .keys()
        .any(|key| !matches!(key.as_str(), "is_flying" | "is_fall_flying" | "is_in_water"));
    let is_flying = optional_bool_field(object, "is_flying")?;
    let is_fall_flying = optional_bool_field(object, "is_fall_flying")?;
    let is_in_water = optional_bool_field(object, "is_in_water")?;

    Ok(EntityFlagsPredicateJson {
        is_flying,
        is_fall_flying,
        is_in_water,
        unsupported,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MatchToolPredicateInput {
    #[serde(default, deserialize_with = "deserialize_present")]
    items: Option<ItemHolderSetInput>,
}

pub(super) fn parse_requirements_json(value: &Value) -> Result<RequirementsJson, String> {
    let tagged: TaggedObject = decode(value, "enchantment effect requirements")?;
    match tagged.kind.as_str() {
        "minecraft:all_of" => {
            let input: AllOfRequirementsInput = decode(value, "all_of requirements")?;
            Ok(RequirementsJson::AllOf(input.terms))
        }
        "minecraft:any_of" => {
            let input: AnyOfRequirementsInput = decode(value, "any_of requirements")?;
            Ok(RequirementsJson::AnyOf(input.terms))
        }
        "minecraft:inverted" => {
            let input: InvertedRequirementsInput = decode(value, "inverted requirements")?;
            Ok(RequirementsJson::Inverted(input.term))
        }
        "minecraft:entity_properties" => {
            let input: EntityPropertiesRequirementsInput =
                decode(value, "entity_properties requirement")?;
            Ok(RequirementsJson::EntityProperties {
                entity: input.entity.into(),
                predicate: parse_entity_predicate_json(&input.predicate)?,
            })
        }
        "minecraft:damage_source_properties" => {
            let input: DamageSourcePropertiesRequirementsInput =
                decode(value, "damage_source_properties requirement")?;
            Ok(RequirementsJson::DamageSourceProperties(
                parse_damage_source_predicate_json(&input.predicate)?,
            ))
        }
        "minecraft:random_chance" => {
            let input: RandomChanceRequirementsInput = decode(value, "random_chance requirement")?;
            Ok(RequirementsJson::RandomChance {
                chance: parse_random_chance_value(&input.chance)?,
            })
        }
        "minecraft:match_tool" => {
            let input: MatchToolRequirementsInput = decode(value, "match_tool requirement")?;
            let items = input
                .predicate
                .items
                .map(convert_item_holder_set)
                .transpose()?;
            Ok(RequirementsJson::MatchTool { items })
        }
        _ => Ok(RequirementsJson::Unsupported {
            condition: parse_identifier(&tagged.kind)?,
        }),
    }
}
