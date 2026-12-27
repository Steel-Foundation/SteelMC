//! Vanilla data component definitions and registration.
//!
//! This module defines all vanilla Minecraft data components and provides
//! the registration function to add them to the registry.
use simdnbt::FromNbtTag as _;
use text_components::TextComponent;

use steel_utils::{Identifier, nbt::NbtNumeric as _};

use super::component_data::ComponentData;
use super::registry::DataComponentRegistry;
pub use super::registry::DataComponentType;
pub use crate::attribute::AttributeModifierOperation;
pub use crate::equipment::{EquipmentSlot, EquipmentSlotGroup};
// Re-export component types for convenience
pub use super::components::{
    ArmorTrim, AttackRange, BannerPatternLayer, BannerPatternLayers, BeehiveOccupant, Bees,
    BlockEntityData, BlockItemStateProperties, BlocksAttacks, BrewingFuel, BundleContents,
    ChargedProjectiles, Compostable, Consumable, CookingFuel, CustomData, CustomModelData,
    DamageReduction, DamageResistant, DamageTypeComponent, DeathProtection, DebugStickProperty,
    DebugStickState, DyedItemColor, Enchantable, EntityData, Equippable, EquippableAllowedEntities,
    Filterable, FireworkExplosion, FireworkExplosionShape, Fireworks, FoodProperties, GlobalPos,
    InstrumentComponent, InvalidEnchantableValue, ItemAttributeModifierDisplay,
    ItemAttributeModifierEntry, ItemAttributeModifiers, ItemContainerContents, ItemDamageFunction,
    ItemEnchantments, ItemLore, ItemLoreTooLong, ItemUseAnimation, JukeboxPlayable, KineticWeapon,
    KineticWeaponCondition, LodestoneTracker, MapDecorationEntry, MapDecorations, MapId,
    MapItemColor, MapPostProcessing, MobVisibility, OminousBottleAmplifier,
    PaintingVariantComponent, PiercingWeapon, PotDecorations, PotionContents,
    ProvidesBannerPatterns, ProvidesPotteryPattern, ProvidesTrimMaterial, Rarity, Recipes,
    Repairable, SeededContainerLoot, SignText, SulfurCubeContent, SuspiciousStewEffect,
    SuspiciousStewEffects, SwingAnimation, SwingAnimationType, Tool, ToolRule, ToolRuleBlocks,
    TooltipDisplay, UseCooldown, UseEffects, UseRemainder, VillagerFood, Weapon,
    WritableBookContent, WrittenBookContent,
};
pub use crate::ItemStackTemplate;
pub use crate::block_transformer::BlockTransformerComponent;
pub use crate::cat_sound_variant::CatSoundVariant;
pub use crate::cat_variant::CatVariant;
pub use crate::chicken_sound_variant::ChickenSoundVariant;
pub use crate::chicken_variant::ChickenVariant;
pub use crate::cow_sound_variant::CowSoundVariant;
pub use crate::cow_variant::CowVariant;
pub use crate::dispense_behavior::DispenseBehaviorComponent;
pub use crate::frog_variant::FrogVariant;
pub use crate::game_profile::{GameProfile, ProfileProperty};
pub use crate::item_predicate::{AdventureModePredicate, BlockPredicate, ItemPredicate, LockCode};
pub use crate::pig_sound_variant::PigSoundVariant;
pub use crate::pig_variant::PigVariant;
pub use crate::resolvable_number::{ResolvableFloat, ResolvableInt};
pub use crate::resolvable_profile::{
    PartialProfile, PlayerModelType, PlayerSkinPatch, ResolvableProfile, ResolvableProfileContents,
};
pub use crate::sound_event::SoundEventHolder;
pub use crate::villager_type::VillagerType;
pub use crate::wolf_sound_variant::WolfSoundVariant;
pub use crate::wolf_variant::WolfVariant;
pub use crate::zombie_nautilus_variant::ZombieNautilusVariant;
pub use crate::{
    AxolotlVariant, DyeColor, FoxVariant, HorseVariant, LlamaVariant, MooshroomVariant,
    ParrotVariant, RabbitVariant, RegistryReference, SalmonVariant, TropicalFishPattern,
};

pub const MAX_STACK_SIZE: DataComponentType<i32> =
    DataComponentType::new(Identifier::vanilla_static("max_stack_size"));

pub const MAX_DAMAGE: DataComponentType<i32> =
    DataComponentType::new(Identifier::vanilla_static("max_damage"));

pub const CUSTOM_NAME: DataComponentType<TextComponent> =
    DataComponentType::new(Identifier::vanilla_static("custom_name"));

pub const ITEM_NAME: DataComponentType<TextComponent> =
    DataComponentType::new(Identifier::vanilla_static("item_name"));

pub const DAMAGE: DataComponentType<i32> =
    DataComponentType::new_ignoring_swap_animation(Identifier::vanilla_static("damage"));

pub const REPAIR_COST: DataComponentType<i32> =
    DataComponentType::new(Identifier::vanilla_static("repair_cost"));

pub const UNBREAKABLE: DataComponentType<()> =
    DataComponentType::new(Identifier::vanilla_static("unbreakable"));

pub const TOOL: DataComponentType<Tool> =
    DataComponentType::new(Identifier::vanilla_static("tool"));

pub const WEAPON: DataComponentType<Weapon> =
    DataComponentType::new(Identifier::vanilla_static("weapon"));

pub const ATTACK_RANGE: DataComponentType<AttackRange> =
    DataComponentType::new(Identifier::vanilla_static("attack_range"));

pub const EQUIPPABLE: DataComponentType<Equippable> =
    DataComponentType::new(Identifier::vanilla_static("equippable"));

pub const GLIDER: DataComponentType<()> =
    DataComponentType::new(Identifier::vanilla_static("glider"));

pub const CREATIVE_SLOT_LOCK: DataComponentType<()> =
    DataComponentType::new(Identifier::vanilla_static("creative_slot_lock"));

pub const INTANGIBLE_PROJECTILE: DataComponentType<()> =
    DataComponentType::new(Identifier::vanilla_static("intangible_projectile"));

pub const ENCHANTMENT_GLINT_OVERRIDE: DataComponentType<bool> =
    DataComponentType::new(Identifier::vanilla_static("enchantment_glint_override"));

pub const POTION_DURATION_SCALE: DataComponentType<f32> =
    DataComponentType::new(Identifier::vanilla_static("potion_duration_scale"));

pub const CUSTOM_DATA: DataComponentType<CustomData> =
    DataComponentType::new(Identifier::vanilla_static("custom_data"));

pub const USE_EFFECTS: DataComponentType<UseEffects> =
    DataComponentType::new(Identifier::vanilla_static("use_effects"));

pub const MINIMUM_ATTACK_CHARGE: DataComponentType<f32> =
    DataComponentType::new(Identifier::vanilla_static("minimum_attack_charge"));

pub const DAMAGE_TYPE: DataComponentType<DamageTypeComponent> =
    DataComponentType::new(Identifier::vanilla_static("damage_type"));

pub const ITEM_MODEL: DataComponentType<Identifier> =
    DataComponentType::new(Identifier::vanilla_static("item_model"));

pub const LORE: DataComponentType<ItemLore> =
    DataComponentType::new(Identifier::vanilla_static("lore"));

pub const RARITY: DataComponentType<Rarity> =
    DataComponentType::new(Identifier::vanilla_static("rarity"));

pub const ENCHANTMENTS: DataComponentType<ItemEnchantments> =
    DataComponentType::new(Identifier::vanilla_static("enchantments"));

pub const CAN_PLACE_ON: DataComponentType<AdventureModePredicate> =
    DataComponentType::new(Identifier::vanilla_static("can_place_on"));

pub const CAN_BREAK: DataComponentType<AdventureModePredicate> =
    DataComponentType::new(Identifier::vanilla_static("can_break"));

pub const ATTRIBUTE_MODIFIERS: DataComponentType<ItemAttributeModifiers> =
    DataComponentType::new(Identifier::vanilla_static("attribute_modifiers"));

pub const CUSTOM_MODEL_DATA: DataComponentType<CustomModelData> =
    DataComponentType::new(Identifier::vanilla_static("custom_model_data"));

pub const TOOLTIP_DISPLAY: DataComponentType<TooltipDisplay> =
    DataComponentType::new(Identifier::vanilla_static("tooltip_display"));

pub const TOOLTIP_STYLE: DataComponentType<Identifier> =
    DataComponentType::new(Identifier::vanilla_static("tooltip_style"));

pub const NOTE_BLOCK_SOUND: DataComponentType<Identifier> =
    DataComponentType::new(Identifier::vanilla_static("note_block_sound"));

pub const FOOD: DataComponentType<FoodProperties> =
    DataComponentType::new(Identifier::vanilla_static("food"));

pub const CONSUMABLE: DataComponentType<Consumable> =
    DataComponentType::new(Identifier::vanilla_static("consumable"));

pub const USE_REMAINDER: DataComponentType<UseRemainder> =
    DataComponentType::new(Identifier::vanilla_static("use_remainder"));

pub const USE_COOLDOWN: DataComponentType<UseCooldown> =
    DataComponentType::new(Identifier::vanilla_static("use_cooldown"));

pub const DAMAGE_RESISTANT: DataComponentType<DamageResistant> =
    DataComponentType::new(Identifier::vanilla_static("damage_resistant"));

pub const ENCHANTABLE: DataComponentType<Enchantable> =
    DataComponentType::new(Identifier::vanilla_static("enchantable"));

pub const REPAIRABLE: DataComponentType<Repairable> =
    DataComponentType::new(Identifier::vanilla_static("repairable"));

pub const DEATH_PROTECTION: DataComponentType<DeathProtection> =
    DataComponentType::new(Identifier::vanilla_static("death_protection"));

pub const BLOCKS_ATTACKS: DataComponentType<BlocksAttacks> =
    DataComponentType::new(Identifier::vanilla_static("blocks_attacks"));

pub const PIERCING_WEAPON: DataComponentType<PiercingWeapon> =
    DataComponentType::new(Identifier::vanilla_static("piercing_weapon"));

pub const KINETIC_WEAPON: DataComponentType<KineticWeapon> =
    DataComponentType::new(Identifier::vanilla_static("kinetic_weapon"));

pub const ATTACK_ANIMATION: DataComponentType<SwingAnimation> =
    DataComponentType::new(Identifier::vanilla_static("attack_animation"));

pub const INTERACT_ANIMATION: DataComponentType<SwingAnimation> =
    DataComponentType::new(Identifier::vanilla_static("interact_animation"));

pub const ADDITIONAL_TRADE_COST: DataComponentType<i32> =
    DataComponentType::new(Identifier::vanilla_static("additional_trade_cost"));

pub const BLOCK_TRANSFORMER: DataComponentType<BlockTransformerComponent> =
    DataComponentType::new(Identifier::vanilla_static("block_transformer"));

pub const VILLAGER_FOOD: DataComponentType<VillagerFood> =
    DataComponentType::new(Identifier::vanilla_static("villager_food"));

pub const DISPENSE_BEHAVIOR: DataComponentType<DispenseBehaviorComponent> =
    DataComponentType::new(Identifier::vanilla_static("dispense_behavior"));

pub const COMPOSTABLE: DataComponentType<Compostable> =
    DataComponentType::new(Identifier::vanilla_static("compostable"));

pub const COOKING_FUEL: DataComponentType<CookingFuel> =
    DataComponentType::new(Identifier::vanilla_static("cooking_fuel"));

pub const BREWING_FUEL: DataComponentType<BrewingFuel> =
    DataComponentType::new(Identifier::vanilla_static("brewing_fuel"));

pub const MOB_VISIBILITY: DataComponentType<MobVisibility> =
    DataComponentType::new(Identifier::vanilla_static("mob_visibility"));

pub const STORED_ENCHANTMENTS: DataComponentType<ItemEnchantments> =
    DataComponentType::new(Identifier::vanilla_static("stored_enchantments"));

pub const DYE: DataComponentType<DyeColor> =
    DataComponentType::new(Identifier::vanilla_static("dye"));

pub const DYED_COLOR: DataComponentType<DyedItemColor> =
    DataComponentType::new(Identifier::vanilla_static("dyed_color"));

pub const MAP_ID: DataComponentType<MapId> =
    DataComponentType::new(Identifier::vanilla_static("map_id"));

pub const MAP_DECORATIONS: DataComponentType<MapDecorations> =
    DataComponentType::new(Identifier::vanilla_static("map_decorations"));

pub const MAP_POST_PROCESSING: DataComponentType<MapPostProcessing> =
    DataComponentType::new(Identifier::vanilla_static("map_post_processing"));

pub const CHARGED_PROJECTILES: DataComponentType<ChargedProjectiles> =
    DataComponentType::new(Identifier::vanilla_static("charged_projectiles"));

pub const BUNDLE_CONTENTS: DataComponentType<BundleContents> =
    DataComponentType::new(Identifier::vanilla_static("bundle_contents"));

pub const POTION_CONTENTS: DataComponentType<PotionContents> =
    DataComponentType::new(Identifier::vanilla_static("potion_contents"));

pub const SUSPICIOUS_STEW_EFFECTS: DataComponentType<SuspiciousStewEffects> =
    DataComponentType::new(Identifier::vanilla_static("suspicious_stew_effects"));

pub const WRITABLE_BOOK_CONTENT: DataComponentType<WritableBookContent> =
    DataComponentType::new(Identifier::vanilla_static("writable_book_content"));

pub const WRITTEN_BOOK_CONTENT: DataComponentType<WrittenBookContent> =
    DataComponentType::new(Identifier::vanilla_static("written_book_content"));

pub const TRIM: DataComponentType<ArmorTrim> =
    DataComponentType::new(Identifier::vanilla_static("trim"));

pub const DEBUG_STICK_STATE: DataComponentType<DebugStickState> =
    DataComponentType::new(Identifier::vanilla_static("debug_stick_state"));

pub const ENTITY_DATA: DataComponentType<EntityData> =
    DataComponentType::new(Identifier::vanilla_static("entity_data"));

pub const BUCKET_ENTITY_DATA: DataComponentType<CustomData> =
    DataComponentType::new(Identifier::vanilla_static("bucket_entity_data"));

pub const BLOCK_ENTITY_DATA: DataComponentType<BlockEntityData> =
    DataComponentType::new(Identifier::vanilla_static("block_entity_data"));

pub const INSTRUMENT: DataComponentType<InstrumentComponent> =
    DataComponentType::new(Identifier::vanilla_static("instrument"));

pub const PROVIDES_TRIM_MATERIAL: DataComponentType<ProvidesTrimMaterial> =
    DataComponentType::new(Identifier::vanilla_static("provides_trim_material"));

pub const PROVIDES_POTTERY_PATTERN: DataComponentType<ProvidesPotteryPattern> =
    DataComponentType::new(Identifier::vanilla_static("provides_pottery_pattern"));

pub const OMINOUS_BOTTLE_AMPLIFIER: DataComponentType<OminousBottleAmplifier> =
    DataComponentType::new(Identifier::vanilla_static("ominous_bottle_amplifier"));

pub const JUKEBOX_PLAYABLE: DataComponentType<JukeboxPlayable> =
    DataComponentType::new(Identifier::vanilla_static("jukebox_playable"));

pub const PROVIDES_BANNER_PATTERNS: DataComponentType<ProvidesBannerPatterns> =
    DataComponentType::new(Identifier::vanilla_static("provides_banner_patterns"));

pub const RECIPES: DataComponentType<Recipes> =
    DataComponentType::new(Identifier::vanilla_static("recipes"));

pub const LODESTONE_TRACKER: DataComponentType<LodestoneTracker> =
    DataComponentType::new(Identifier::vanilla_static("lodestone_tracker"));

pub const FIREWORK_EXPLOSION: DataComponentType<FireworkExplosion> =
    DataComponentType::new(Identifier::vanilla_static("firework_explosion"));

pub const FIREWORKS: DataComponentType<Fireworks> =
    DataComponentType::new(Identifier::vanilla_static("fireworks"));

pub const PROFILE: DataComponentType<ResolvableProfile> =
    DataComponentType::new(Identifier::vanilla_static("profile"));

pub const BANNER_PATTERNS: DataComponentType<BannerPatternLayers> =
    DataComponentType::new(Identifier::vanilla_static("banner_patterns"));

pub const BASE_COLOR: DataComponentType<DyeColor> =
    DataComponentType::new(Identifier::vanilla_static("base_color"));

pub const POT_DECORATIONS: DataComponentType<PotDecorations> =
    DataComponentType::new(Identifier::vanilla_static("pot_decorations"));

pub const CONTAINER: DataComponentType<ItemContainerContents> =
    DataComponentType::new(Identifier::vanilla_static("container"));

pub const BLOCK_STATE: DataComponentType<BlockItemStateProperties> =
    DataComponentType::new(Identifier::vanilla_static("block_state"));

pub const BEES: DataComponentType<Bees> =
    DataComponentType::new(Identifier::vanilla_static("bees"));

pub const SULFUR_CUBE_CONTENT: DataComponentType<SulfurCubeContent> =
    DataComponentType::new(Identifier::vanilla_static("sulfur_cube_content"));

pub const LOCK: DataComponentType<LockCode> =
    DataComponentType::new(Identifier::vanilla_static("lock"));

pub const CONTAINER_LOOT: DataComponentType<SeededContainerLoot> =
    DataComponentType::new(Identifier::vanilla_static("container_loot"));

pub const BREAK_SOUND: DataComponentType<SoundEventHolder> =
    DataComponentType::new(Identifier::vanilla_static("break_sound"));

// Entity variant components
pub const VILLAGER_VARIANT: DataComponentType<RegistryReference<VillagerType>> =
    DataComponentType::new(Identifier::vanilla_static("villager/variant"));

pub const WOLF_VARIANT: DataComponentType<RegistryReference<WolfVariant>> =
    DataComponentType::new(Identifier::vanilla_static("wolf/variant"));

pub const WOLF_SOUND_VARIANT: DataComponentType<RegistryReference<WolfSoundVariant>> =
    DataComponentType::new(Identifier::vanilla_static("wolf/sound_variant"));

pub const WOLF_COLLAR: DataComponentType<DyeColor> =
    DataComponentType::new(Identifier::vanilla_static("wolf/collar"));

pub const FOX_VARIANT: DataComponentType<FoxVariant> =
    DataComponentType::new(Identifier::vanilla_static("fox/variant"));

pub const SALMON_SIZE: DataComponentType<SalmonVariant> =
    DataComponentType::new(Identifier::vanilla_static("salmon/size"));

pub const PARROT_VARIANT: DataComponentType<ParrotVariant> =
    DataComponentType::new(Identifier::vanilla_static("parrot/variant"));

pub const TROPICAL_FISH_PATTERN: DataComponentType<TropicalFishPattern> =
    DataComponentType::new(Identifier::vanilla_static("tropical_fish/pattern"));

pub const TROPICAL_FISH_BASE_COLOR: DataComponentType<DyeColor> =
    DataComponentType::new(Identifier::vanilla_static("tropical_fish/base_color"));

pub const TROPICAL_FISH_PATTERN_COLOR: DataComponentType<DyeColor> =
    DataComponentType::new(Identifier::vanilla_static("tropical_fish/pattern_color"));

pub const MOOSHROOM_VARIANT: DataComponentType<MooshroomVariant> =
    DataComponentType::new(Identifier::vanilla_static("mooshroom/variant"));

pub const RABBIT_VARIANT: DataComponentType<RabbitVariant> =
    DataComponentType::new(Identifier::vanilla_static("rabbit/variant"));

pub const PIG_VARIANT: DataComponentType<RegistryReference<PigVariant>> =
    DataComponentType::new(Identifier::vanilla_static("pig/variant"));

pub const PIG_SOUND_VARIANT: DataComponentType<RegistryReference<PigSoundVariant>> =
    DataComponentType::new(Identifier::vanilla_static("pig/sound_variant"));

pub const COW_VARIANT: DataComponentType<RegistryReference<CowVariant>> =
    DataComponentType::new(Identifier::vanilla_static("cow/variant"));

pub const COW_SOUND_VARIANT: DataComponentType<RegistryReference<CowSoundVariant>> =
    DataComponentType::new(Identifier::vanilla_static("cow/sound_variant"));

pub const CHICKEN_VARIANT: DataComponentType<RegistryReference<ChickenVariant>> =
    DataComponentType::new(Identifier::vanilla_static("chicken/variant"));

pub const CHICKEN_SOUND_VARIANT: DataComponentType<RegistryReference<ChickenSoundVariant>> =
    DataComponentType::new(Identifier::vanilla_static("chicken/sound_variant"));

pub const ZOMBIE_NAUTILUS_VARIANT: DataComponentType<RegistryReference<ZombieNautilusVariant>> =
    DataComponentType::new(Identifier::vanilla_static("zombie_nautilus/variant"));

pub const FROG_VARIANT: DataComponentType<RegistryReference<FrogVariant>> =
    DataComponentType::new(Identifier::vanilla_static("frog/variant"));

pub const HORSE_VARIANT: DataComponentType<HorseVariant> =
    DataComponentType::new(Identifier::vanilla_static("horse/variant"));

pub const PAINTING_VARIANT: DataComponentType<PaintingVariantComponent> =
    DataComponentType::new(Identifier::vanilla_static("painting/variant"));

pub const LLAMA_VARIANT: DataComponentType<LlamaVariant> =
    DataComponentType::new(Identifier::vanilla_static("llama/variant"));

pub const AXOLOTL_VARIANT: DataComponentType<AxolotlVariant> =
    DataComponentType::new(Identifier::vanilla_static("axolotl/variant"));

pub const CAT_VARIANT: DataComponentType<RegistryReference<CatVariant>> =
    DataComponentType::new(Identifier::vanilla_static("cat/variant"));

pub const CAT_SOUND_VARIANT: DataComponentType<RegistryReference<CatSoundVariant>> =
    DataComponentType::new(Identifier::vanilla_static("cat/sound_variant"));

pub const CAT_COLLAR: DataComponentType<DyeColor> =
    DataComponentType::new(Identifier::vanilla_static("cat/collar"));

pub const SHEEP_COLOR: DataComponentType<DyeColor> =
    DataComponentType::new(Identifier::vanilla_static("sheep/color"));

pub const SHULKER_COLOR: DataComponentType<DyeColor> =
    DataComponentType::new(Identifier::vanilla_static("shulker/color"));

pub const SIGN_TEXT_FRONT: DataComponentType<SignText> =
    DataComponentType::new(Identifier::vanilla_static("sign_text_front"));

pub const SIGN_TEXT_BACK: DataComponentType<SignText> =
    DataComponentType::new(Identifier::vanilla_static("sign_text_back"));

pub const WAXED: DataComponentType<()> =
    DataComponentType::new(Identifier::vanilla_static("waxed"));

pub const CUSHION_COLOR: DataComponentType<DyeColor> =
    DataComponentType::new(Identifier::vanilla_static("cushion/color"));

/// Network reader for VarInt-encoded i32 components.
fn varint_reader(cursor: &mut std::io::Cursor<&[u8]>) -> std::io::Result<ComponentData> {
    use steel_utils::{codec::VarInt, serial::ReadFrom};
    let value = VarInt::read(cursor)?;
    Ok(ComponentData::new(value.0))
}

/// Network writer for VarInt-encoded i32 components.
fn varint_writer(data: &ComponentData, writer: &mut Vec<u8>) -> std::io::Result<()> {
    use steel_utils::{codec::VarInt, serial::WriteTo};
    if let Some(v) = data.downcast_ref::<i32>() {
        VarInt(*v).write(writer)
    } else {
        Err(std::io::Error::other("Component type mismatch"))
    }
}

fn float_reader(cursor: &mut std::io::Cursor<&[u8]>) -> std::io::Result<ComponentData> {
    use steel_utils::serial::ReadFrom;
    Ok(ComponentData::new(f32::read(cursor)?))
}

fn float_writer(data: &ComponentData, writer: &mut Vec<u8>) -> std::io::Result<()> {
    use steel_utils::serial::WriteTo;
    let Some(value) = data.downcast_ref::<f32>() else {
        return Err(std::io::Error::other("Component type mismatch"));
    };
    value.write(writer)
}

fn bool_reader(cursor: &mut std::io::Cursor<&[u8]>) -> std::io::Result<ComponentData> {
    use steel_utils::serial::ReadFrom;
    Ok(ComponentData::new(bool::read(cursor)?))
}

fn bool_writer(data: &ComponentData, writer: &mut Vec<u8>) -> std::io::Result<()> {
    use steel_utils::serial::WriteTo;
    let Some(value) = data.downcast_ref::<bool>() else {
        return Err(std::io::Error::other("Component type mismatch"));
    };
    value.write(writer)
}

fn text_component_network_reader(
    cursor: &mut std::io::Cursor<&[u8]>,
) -> std::io::Result<ComponentData> {
    use steel_utils::serial::ReadFrom as _;
    TextComponent::read(cursor).map(ComponentData::new)
}

fn text_component_network_writer(
    data: &ComponentData,
    writer: &mut Vec<u8>,
) -> std::io::Result<()> {
    use steel_utils::serial::WriteTo as _;
    let Some(value) = data.downcast_ref::<TextComponent>() else {
        return Err(std::io::Error::other("Component type mismatch"));
    };
    value.write(writer)
}

fn text_component_nbt_reader(tag: simdnbt::borrow::NbtTag) -> Option<ComponentData> {
    use simdnbt::FromNbtTag as _;
    TextComponent::from_nbt_tag(tag).map(ComponentData::new)
}

fn text_component_nbt_writer(data: &ComponentData) -> std::io::Result<simdnbt::owned::NbtTag> {
    let Some(value) = data.downcast_ref::<TextComponent>() else {
        return Err(std::io::Error::other("Component type mismatch"));
    };
    Ok(value.to_codec_nbt())
}

fn custom_data_codec_reader(cursor: &mut std::io::Cursor<&[u8]>) -> std::io::Result<ComponentData> {
    CustomData::read_codec_network(cursor).map(ComponentData::new)
}

fn custom_data_writer(data: &ComponentData, writer: &mut Vec<u8>) -> std::io::Result<()> {
    use steel_utils::serial::WriteTo as _;
    let Some(value) = data.downcast_ref::<CustomData>() else {
        return Err(std::io::Error::other("Component type mismatch"));
    };
    value.write(writer)
}

#[expect(
    clippy::unnecessary_wraps,
    reason = "network reader function pointers return io::Result"
)]
fn unit_reader(_cursor: &mut std::io::Cursor<&[u8]>) -> std::io::Result<ComponentData> {
    Ok(ComponentData::new(()))
}

fn unit_writer(data: &ComponentData, _writer: &mut Vec<u8>) -> std::io::Result<()> {
    if data.downcast_ref::<()>().is_some() {
        Ok(())
    } else {
        Err(std::io::Error::other("Component type mismatch"))
    }
}

fn codec_unit_network_reader(
    cursor: &mut std::io::Cursor<&[u8]>,
) -> std::io::Result<ComponentData> {
    let tag = simdnbt::owned::read_tag(cursor)
        .map_err(|error| std::io::Error::other(format!("Invalid NBT: {error:?}")))?;
    tag.compound()
        .map(|_| ComponentData::new(()))
        .ok_or_else(|| std::io::Error::other("Unit codec network value is not a compound"))
}

fn codec_unit_network_writer(data: &ComponentData, writer: &mut Vec<u8>) -> std::io::Result<()> {
    unit_nbt_writer(data)?.write(writer);
    Ok(())
}

fn ranged_i32_nbt_reader<const MIN: i32, const MAX: i32>(
    tag: simdnbt::borrow::NbtTag,
) -> Option<ComponentData> {
    let value = tag.codec_i32()?;
    (MIN..=MAX)
        .contains(&value)
        .then(|| ComponentData::new(value))
}

fn ranged_i32_nbt_writer<const MIN: i32, const MAX: i32>(
    data: &ComponentData,
) -> std::io::Result<simdnbt::owned::NbtTag> {
    let Some(value) = data.downcast_ref::<i32>() else {
        return Err(std::io::Error::other("Component type mismatch"));
    };
    if !(MIN..=MAX).contains(value) {
        return Err(std::io::Error::other(format!(
            "Value {value} outside of range [{MIN}:{MAX}]"
        )));
    }
    Ok(simdnbt::owned::NbtTag::Int(*value))
}

fn minimum_attack_charge_nbt_reader(tag: simdnbt::borrow::NbtTag) -> Option<ComponentData> {
    let value = tag.codec_f32()?;
    (value.is_finite() && !value.is_sign_negative() && value <= 1.0)
        .then(|| ComponentData::new(value))
}

fn potion_duration_scale_nbt_reader(tag: simdnbt::borrow::NbtTag) -> Option<ComponentData> {
    let value = tag.codec_f32()?;
    (value.is_finite() && !value.is_sign_negative()).then(|| ComponentData::new(value))
}

fn minimum_attack_charge_nbt_writer(
    data: &ComponentData,
) -> std::io::Result<simdnbt::owned::NbtTag> {
    let Some(value) = data.downcast_ref::<f32>() else {
        return Err(std::io::Error::other("Component type mismatch"));
    };
    if !value.is_finite() || value.is_sign_negative() || *value > 1.0 {
        return Err(std::io::Error::other(format!(
            "Value {value} outside of range [0:1]"
        )));
    }
    Ok(simdnbt::owned::NbtTag::Float(*value))
}

fn potion_duration_scale_nbt_writer(
    data: &ComponentData,
) -> std::io::Result<simdnbt::owned::NbtTag> {
    let Some(value) = data.downcast_ref::<f32>() else {
        return Err(std::io::Error::other("Component type mismatch"));
    };
    if !value.is_finite() || value.is_sign_negative() {
        return Err(std::io::Error::other(format!(
            "Value {value} must be non-negative and finite"
        )));
    }
    Ok(simdnbt::owned::NbtTag::Float(*value))
}

fn bool_nbt_reader(tag: simdnbt::borrow::NbtTag) -> Option<ComponentData> {
    tag.codec_bool().map(ComponentData::new)
}

fn bool_nbt_writer(data: &ComponentData) -> std::io::Result<simdnbt::owned::NbtTag> {
    let Some(value) = data.downcast_ref::<bool>() else {
        return Err(std::io::Error::other("Component type mismatch"));
    };
    Ok(simdnbt::owned::NbtTag::Byte(i8::from(*value)))
}

fn unit_nbt_reader(tag: simdnbt::borrow::NbtTag) -> Option<ComponentData> {
    tag.compound().map(|_| ComponentData::new(()))
}

fn unit_nbt_writer(data: &ComponentData) -> std::io::Result<simdnbt::owned::NbtTag> {
    if data.downcast_ref::<()>().is_none() {
        return Err(std::io::Error::other("Component type mismatch"));
    }
    Ok(simdnbt::owned::NbtTag::Compound(
        simdnbt::owned::NbtCompound::new(),
    ))
}

fn jukebox_playable_network_reader(
    cursor: &mut std::io::Cursor<&[u8]>,
) -> std::io::Result<ComponentData> {
    use steel_utils::serial::ReadFrom;
    JukeboxPlayable::read(cursor).map(ComponentData::new)
}

fn jukebox_playable_network_writer(
    data: &ComponentData,
    writer: &mut Vec<u8>,
) -> std::io::Result<()> {
    use steel_utils::serial::WriteTo;
    let Some(value) = data.downcast_ref::<JukeboxPlayable>() else {
        return Err(std::io::Error::other("Component type mismatch"));
    };
    value.write(writer)
}

fn jukebox_playable_nbt_reader(tag: simdnbt::borrow::NbtTag) -> Option<ComponentData> {
    JukeboxPlayable::from_persistent_nbt(tag).map(ComponentData::new)
}

fn jukebox_playable_nbt_writer(data: &ComponentData) -> std::io::Result<simdnbt::owned::NbtTag> {
    let Some(value) = data.downcast_ref::<JukeboxPlayable>() else {
        return Err(std::io::Error::other("Component type mismatch"));
    };
    value.to_persistent_nbt()
}

fn fireworks_nbt_reader(tag: simdnbt::borrow::NbtTag) -> Option<ComponentData> {
    Fireworks::from_nbt_tag(tag).map(ComponentData::new)
}

fn fireworks_network_reader(cursor: &mut std::io::Cursor<&[u8]>) -> std::io::Result<ComponentData> {
    use steel_utils::serial::ReadFrom as _;
    Fireworks::read(cursor).map(ComponentData::new)
}

fn fireworks_network_writer(data: &ComponentData, writer: &mut Vec<u8>) -> std::io::Result<()> {
    use steel_utils::serial::WriteTo as _;
    let Some(value) = data.downcast_ref::<Fireworks>() else {
        return Err(std::io::Error::other("Component type mismatch"));
    };
    value.write(writer)
}

fn fireworks_nbt_writer(data: &ComponentData) -> std::io::Result<simdnbt::owned::NbtTag> {
    let Some(value) = data.downcast_ref::<Fireworks>() else {
        return Err(std::io::Error::other("Component type mismatch"));
    };
    value.try_to_persistent_nbt()
}

fn painting_variant_network_reader(
    cursor: &mut std::io::Cursor<&[u8]>,
) -> std::io::Result<ComponentData> {
    use steel_utils::serial::ReadFrom as _;
    PaintingVariantComponent::read(cursor).map(ComponentData::new)
}

fn painting_variant_network_writer(
    data: &ComponentData,
    writer: &mut Vec<u8>,
) -> std::io::Result<()> {
    use steel_utils::serial::WriteTo as _;
    let Some(value) = data.downcast_ref::<PaintingVariantComponent>() else {
        return Err(std::io::Error::other("Component type mismatch"));
    };
    value.write(writer)
}

fn painting_variant_nbt_reader(tag: simdnbt::borrow::NbtTag) -> Option<ComponentData> {
    PaintingVariantComponent::from_nbt_tag(tag).map(ComponentData::new)
}

fn painting_variant_nbt_writer(data: &ComponentData) -> std::io::Result<simdnbt::owned::NbtTag> {
    let Some(value) = data.downcast_ref::<PaintingVariantComponent>() else {
        return Err(std::io::Error::other("Component type mismatch"));
    };
    value.try_to_persistent_nbt()
}

macro_rules! register_ranged_i32 {
    ($registry:expr, $component:expr, $min:expr, $max:expr) => {
        $registry.register_with_codecs(
            $component,
            varint_reader,
            varint_writer,
            ranged_i32_nbt_reader::<{ $min }, { $max }>,
            ranged_i32_nbt_writer::<{ $min }, { $max }>,
        );
    };
}

macro_rules! register_stream_unit {
    ($registry:expr, $component:expr) => {
        $registry.register_with_codecs(
            $component,
            unit_reader,
            unit_writer,
            unit_nbt_reader,
            unit_nbt_writer,
        );
    };
}

/// Registers all vanilla data components.
///
/// IMPORTANT: The registration order MUST match vanilla's DataComponents.java exactly,
/// as the component's network ID is determined by its registration order.
pub fn register_vanilla_data_components(registry: &mut DataComponentRegistry) {
    // Order must match vanilla's DataComponents.java exactly!
    // 0: custom_data
    registry.register_custom_network(CUSTOM_DATA, custom_data_codec_reader, custom_data_writer);
    // 1: max_stack_size
    register_ranged_i32!(registry, MAX_STACK_SIZE, 1, 99);
    // 2: max_damage
    register_ranged_i32!(registry, MAX_DAMAGE, 1, i32::MAX);
    // 3: damage
    register_ranged_i32!(registry, DAMAGE, 0, i32::MAX);
    // 4: unbreakable
    register_stream_unit!(registry, UNBREAKABLE);
    // 5: use_effects
    registry.register(USE_EFFECTS);
    // 6: custom_name
    registry.register_with_codecs(
        CUSTOM_NAME,
        text_component_network_reader,
        text_component_network_writer,
        text_component_nbt_reader,
        text_component_nbt_writer,
    );
    // 7: minimum_attack_charge
    registry.register_with_codecs(
        MINIMUM_ATTACK_CHARGE,
        float_reader,
        float_writer,
        minimum_attack_charge_nbt_reader,
        minimum_attack_charge_nbt_writer,
    );
    // 8: damage_type
    registry.register(DAMAGE_TYPE);
    // 9: item_name
    registry.register_with_codecs(
        ITEM_NAME,
        text_component_network_reader,
        text_component_network_writer,
        text_component_nbt_reader,
        text_component_nbt_writer,
    );
    // 10: item_model
    registry.register(ITEM_MODEL);
    // 11: lore
    registry.register(LORE);
    // 12: rarity
    registry.register(RARITY);
    // 13: enchantments
    registry.register(ENCHANTMENTS);
    // 14: can_place_on
    registry.register(CAN_PLACE_ON);
    // 15: can_break
    registry.register(CAN_BREAK);
    // 16: attribute_modifiers
    registry.register(ATTRIBUTE_MODIFIERS);
    // 17: custom_model_data
    registry.register(CUSTOM_MODEL_DATA);
    // 18: tooltip_display
    registry.register(TOOLTIP_DISPLAY);
    // 19: repair_cost
    register_ranged_i32!(registry, REPAIR_COST, 0, i32::MAX);
    // 20: creative_slot_lock
    registry.register_transient(CREATIVE_SLOT_LOCK);
    // 21: enchantment_glint_override
    registry.register_with_codecs(
        ENCHANTMENT_GLINT_OVERRIDE,
        bool_reader,
        bool_writer,
        bool_nbt_reader,
        bool_nbt_writer,
    );
    // 22: intangible_projectile
    registry.register_with_codecs(
        INTANGIBLE_PROJECTILE,
        codec_unit_network_reader,
        codec_unit_network_writer,
        unit_nbt_reader,
        unit_nbt_writer,
    );
    // 23: food
    registry.register(FOOD);
    // 24: consumable
    registry.register(CONSUMABLE);
    // 25: use_remainder
    registry.register_validated(USE_REMAINDER);
    // 26: use_cooldown
    registry.register(USE_COOLDOWN);
    // 27: damage_resistant
    registry.register(DAMAGE_RESISTANT);
    // 28: tool
    registry.register(TOOL);
    // 29: weapon
    registry.register(WEAPON);
    // 30: attack_range
    registry.register(ATTACK_RANGE);
    // 31: enchantable
    registry.register(ENCHANTABLE);
    // 32: equippable
    registry.register(EQUIPPABLE);
    // 33: repairable
    registry.register(REPAIRABLE);
    // 34: glider
    register_stream_unit!(registry, GLIDER);
    // 35: tooltip_style
    registry.register(TOOLTIP_STYLE);
    // 36: death_protection
    registry.register(DEATH_PROTECTION);
    // 37: blocks_attacks
    registry.register(BLOCKS_ATTACKS);
    // 38: piercing_weapon
    registry.register(PIERCING_WEAPON);
    // 39: kinetic_weapon
    registry.register(KINETIC_WEAPON);
    // 40: attack_animation
    registry.register(ATTACK_ANIMATION);
    // 41: interact_animation
    registry.register(INTERACT_ANIMATION);
    // 42: additional_trade_cost
    registry.register_transient_with_codecs(ADDITIONAL_TRADE_COST, varint_reader, varint_writer);
    // 43: block_transformer
    registry.register(BLOCK_TRANSFORMER);
    // 44: villager_food
    registry.register(VILLAGER_FOOD);
    // 45: dispense_behavior
    registry.register(DISPENSE_BEHAVIOR);
    // 46: stored_enchantments
    registry.register(STORED_ENCHANTMENTS);
    // 47: dye
    registry.register(DYE);
    // 48: dyed_color
    registry.register(DYED_COLOR);
    // 49: map_id
    registry.register(MAP_ID);
    // 50: map_decorations
    registry.register(MAP_DECORATIONS);
    // 51: map_post_processing
    registry.register_transient(MAP_POST_PROCESSING);
    // 52: charged_projectiles
    registry.register_validated(CHARGED_PROJECTILES);
    // 53: bundle_contents
    registry.register_validated(BUNDLE_CONTENTS);
    // 54: potion_contents
    registry.register(POTION_CONTENTS);
    // 55: potion_duration_scale
    registry.register_with_codecs(
        POTION_DURATION_SCALE,
        float_reader,
        float_writer,
        potion_duration_scale_nbt_reader,
        potion_duration_scale_nbt_writer,
    );
    // 56: suspicious_stew_effects
    registry.register(SUSPICIOUS_STEW_EFFECTS);
    // 57: writable_book_content
    registry.register(WRITABLE_BOOK_CONTENT);
    // 58: written_book_content
    registry.register(WRITTEN_BOOK_CONTENT);
    // 59: trim
    registry.register(TRIM);
    // 60: debug_stick_state
    registry.register(DEBUG_STICK_STATE);
    // 61: entity_data
    registry.register(ENTITY_DATA);
    // 62: bucket_entity_data
    registry.register(BUCKET_ENTITY_DATA);
    // 63: block_entity_data
    registry.register(BLOCK_ENTITY_DATA);
    // 64: instrument
    registry.register(INSTRUMENT);
    // 65: provides_trim_material
    registry.register(PROVIDES_TRIM_MATERIAL);
    // 66: ominous_bottle_amplifier
    registry.register(OMINOUS_BOTTLE_AMPLIFIER);
    // 67: jukebox_playable
    registry.register_with_codecs(
        JUKEBOX_PLAYABLE,
        jukebox_playable_network_reader,
        jukebox_playable_network_writer,
        jukebox_playable_nbt_reader,
        jukebox_playable_nbt_writer,
    );
    // 68: provides_banner_patterns
    registry.register(PROVIDES_BANNER_PATTERNS);
    // 69: recipes
    registry.register(RECIPES);
    // 70: lodestone_tracker
    registry.register(LODESTONE_TRACKER);
    // 71: firework_explosion
    registry.register(FIREWORK_EXPLOSION);
    // 72: fireworks
    registry.register_with_codecs(
        FIREWORKS,
        fireworks_network_reader,
        fireworks_network_writer,
        fireworks_nbt_reader,
        fireworks_nbt_writer,
    );
    // 73: profile
    registry.register(PROFILE);
    // 74: note_block_sound
    registry.register(NOTE_BLOCK_SOUND);
    // 75: banner_patterns
    registry.register(BANNER_PATTERNS);
    // 76: base_color
    registry.register(BASE_COLOR);
    // 77: pot_decorations
    registry.register(POT_DECORATIONS);
    // 78: container
    registry.register_validated(CONTAINER);
    // 79: block_state
    registry.register(BLOCK_STATE);
    // 80: bees
    registry.register(BEES);
    // 81: sulfur_cube_content
    registry.register_validated(SULFUR_CUBE_CONTENT);
    // 82: lock
    registry.register(LOCK);
    // 83: container_loot
    registry.register(CONTAINER_LOOT);
    // 84: break_sound
    registry.register(BREAK_SOUND);
    // 85: compostable
    registry.register(COMPOSTABLE);
    // 86: cooking_fuel
    registry.register(COOKING_FUEL);
    // 87: brewing_fuel
    registry.register(BREWING_FUEL);
    // 88: mob_visibility
    registry.register(MOB_VISIBILITY);
    // 89: villager/variant
    registry.register(VILLAGER_VARIANT);
    // 90: wolf/variant
    registry.register(WOLF_VARIANT);
    // 91: wolf/sound_variant
    registry.register(WOLF_SOUND_VARIANT);
    // 92: wolf/collar
    registry.register(WOLF_COLLAR);
    // 93: fox/variant
    registry.register(FOX_VARIANT);
    // 94: salmon/size
    registry.register(SALMON_SIZE);
    // 95: parrot/variant
    registry.register(PARROT_VARIANT);
    // 96: tropical_fish/pattern
    registry.register(TROPICAL_FISH_PATTERN);
    // 97: tropical_fish/base_color
    registry.register(TROPICAL_FISH_BASE_COLOR);
    // 98: tropical_fish/pattern_color
    registry.register(TROPICAL_FISH_PATTERN_COLOR);
    // 99: mooshroom/variant
    registry.register(MOOSHROOM_VARIANT);
    // 100: rabbit/variant
    registry.register(RABBIT_VARIANT);
    // 101: pig/variant
    registry.register(PIG_VARIANT);
    // 102: pig/sound_variant
    registry.register(PIG_SOUND_VARIANT);
    // 103: cow/variant
    registry.register(COW_VARIANT);
    // 104: cow/sound_variant
    registry.register(COW_SOUND_VARIANT);
    // 105: chicken/variant
    registry.register(CHICKEN_VARIANT);
    // 106: chicken/sound_variant
    registry.register(CHICKEN_SOUND_VARIANT);
    // 107: zombie_nautilus/variant
    registry.register(ZOMBIE_NAUTILUS_VARIANT);
    // 108: frog/variant
    registry.register(FROG_VARIANT);
    // 109: horse/variant
    registry.register(HORSE_VARIANT);
    // 110: painting/variant
    registry.register_with_codecs(
        PAINTING_VARIANT,
        painting_variant_network_reader,
        painting_variant_network_writer,
        painting_variant_nbt_reader,
        painting_variant_nbt_writer,
    );
    // 111: llama/variant
    registry.register(LLAMA_VARIANT);
    // 112: axolotl/variant
    registry.register(AXOLOTL_VARIANT);
    // 113: cat/variant
    registry.register(CAT_VARIANT);
    // 114: cat/sound_variant
    registry.register(CAT_SOUND_VARIANT);
    // 115: cat/collar
    registry.register(CAT_COLLAR);
    // 116: sheep/color
    registry.register(SHEEP_COLOR);
    // 117: shulker/color
    registry.register(SHULKER_COLOR);
    // 118: provides_pottery_pattern
    registry.register(PROVIDES_POTTERY_PATTERN);
    // 119: sign_text_front
    registry.register(SIGN_TEXT_FRONT);
    // 120: sign_text_back
    registry.register(SIGN_TEXT_BACK);
    // 121: waxed
    register_stream_unit!(registry, WAXED);
    // 122: cushion/color
    registry.register(CUSHION_COLOR);
}

#[cfg(test)]
mod tests;
