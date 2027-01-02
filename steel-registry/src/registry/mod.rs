//! Registry ownership, lookup, tagging, and reference codecs.

pub mod holder;
pub mod holder_set;
pub mod reference;
mod tags;

use std::{
    fmt::Debug,
    ops::Deref,
    sync::{Once, OnceLock},
};

use steel_utils::Identifier;

use crate::advancement::registry::AdvancementRegistry;
use crate::game_events::GameEventRegistry;
use crate::stat::custom::CustomStatRegistry;
use crate::stat::{StatTypeRegistry, vanilla_stat_types};
use crate::ticket_type::TicketTypeRegistry;
use crate::world_clock::WorldClockRegistry;
use crate::{
    attribute::AttributeRegistry,
    banner_pattern::BannerPatternRegistry,
    biome::BiomeRegistry,
    block_entity_type::BlockEntityTypeRegistry,
    block_sound_set::BlockSoundSetRegistry,
    block_transformer::BlockTransformerRegistry,
    blocks::BlockRegistry,
    carver::ConfiguredCarverRegistry,
    cat_sound_variant::CatSoundVariantRegistry,
    cat_variant::CatVariantRegistry,
    chat_type::ChatTypeRegistry,
    chicken_sound_variant::ChickenSoundVariantRegistry,
    chicken_variant::ChickenVariantRegistry,
    consume_effect::{self, ConsumeEffectTypeRegistry},
    cow_sound_variant::CowSoundVariantRegistry,
    cow_variant::CowVariantRegistry,
    damage_type::DamageTypeRegistry,
    data_component_predicate::{self, DataComponentPredicateTypeRegistry},
    data_components::{DataComponentRegistry, vanilla_components},
    decorated_pot_pattern::DecoratedPotPatternRegistry,
    dialog::DialogRegistry,
    dimension_type::DimensionTypeRegistry,
    dispense_behavior::DispenseBehaviorRegistry,
    enchantment::EnchantmentRegistry,
    entity_data::{EntityDataSerializerRegistry, register_vanilla_entity_data_serializers},
    entity_type::EntityTypeRegistry,
    feature::{
        BlockStateProviderRegistry, ConfiguredFeatureKind, ConfiguredFeatureRef,
        ConfiguredFeatureRegistry, PlacedFeatureData, PlacedFeatureRef, PlacedFeatureRegistry,
    },
    fluid::FluidRegistry,
    frog_variant::FrogVariantRegistry,
    game_rules::GameRuleRegistry,
    instrument::InstrumentRegistry,
    items::ItemRegistry,
    jukebox_song::JukeboxSongRegistry,
    map_decoration_type::MapDecorationTypeRegistry,
    menu_type::MenuTypeRegistry,
    mob_effect::MobEffectRegistry,
    painting_variant::PaintingVariantRegistry,
    particle_type::ParticleTypeRegistry,
    pig_sound_variant::PigSoundVariantRegistry,
    pig_variant::PigVariantRegistry,
    poi::PoiTypeRegistry,
    position_source::PositionSourceTypeRegistry,
    potion::PotionRegistry,
    recipe::{
        RecipeBookCategoryRegistry, RecipeDisplaySet, RecipePropertySets, RecipeRegistry,
        RecipeTypeRegistry, StonecutterRecipeSet, vanilla_recipe_book_categories,
        vanilla_recipe_types,
    },
    sound_event::SoundEventRegistry,
    sound_events, steel_ticket_types,
    structure::StructureRegistry,
    structure_processor::StructureProcessorListRegistry,
    template_pool,
    timeline::TimelineRegistry,
    trim_material::TrimMaterialRegistry,
    trim_pattern::TrimPatternRegistry,
    vanilla_advancements, vanilla_attributes, vanilla_banner_pattern_tags, vanilla_banner_patterns,
    vanilla_biome_tags, vanilla_biomes, vanilla_block_entity_types, vanilla_block_sound_set_tags,
    vanilla_block_sound_sets, vanilla_block_state_providers, vanilla_block_tags,
    vanilla_block_transformers, vanilla_blocks, vanilla_cat_sound_variants, vanilla_cat_variants,
    vanilla_chat_types, vanilla_chicken_sound_variants, vanilla_chicken_variants,
    vanilla_configured_carvers, vanilla_configured_features, vanilla_cow_sound_variants,
    vanilla_cow_variants, vanilla_custom_stats, vanilla_damage_type_tags, vanilla_damage_types,
    vanilla_decorated_pot_patterns, vanilla_dialog_tags, vanilla_dialogs, vanilla_dimension_types,
    vanilla_dispense_behaviors, vanilla_enchantment_tags, vanilla_enchantments, vanilla_entities,
    vanilla_entity_type_tags, vanilla_fluid_tags, vanilla_fluids, vanilla_frog_variants,
    vanilla_game_events, vanilla_game_rules, vanilla_instrument_tags, vanilla_instruments,
    vanilla_item_tags, vanilla_items, vanilla_jukebox_songs, vanilla_map_decoration_types,
    vanilla_menu_types, vanilla_mob_effects, vanilla_painting_variant_tags,
    vanilla_painting_variants, vanilla_particle_types, vanilla_pig_sound_variants,
    vanilla_pig_variants, vanilla_placed_features, vanilla_poi_type_tags, vanilla_poi_types,
    vanilla_position_source_types, vanilla_potion_tags, vanilla_potions, vanilla_recipes,
    vanilla_structure_processors, vanilla_structure_tags, vanilla_structures,
    vanilla_template_pools, vanilla_ticket_types, vanilla_timeline_tags, vanilla_timelines,
    vanilla_trim_materials, vanilla_trim_patterns, vanilla_villager_professions,
    vanilla_villager_types, vanilla_wolf_sound_variants, vanilla_wolf_variants,
    vanilla_world_clocks, vanilla_zombie_nautilus_variants,
    villager_profession::VillagerProfessionRegistry,
    villager_type::VillagerTypeRegistry,
    wolf_sound_variant::WolfSoundVariantRegistry,
    wolf_variant::WolfVariantRegistry,
    zombie_nautilus_variant::ZombieNautilusVariantRegistry,
};
pub use holder::{RegistryHolder, RegistryHolderEntry};
pub use holder_set::{RegistryHolderSet, RegistryHolderSetEntry};
pub use reference::{RegistryReference, RegistryReferenceEntry};
pub use tags::{RegistryTags, Tag, TagQuery, TagRef};

pub struct RegistryLock(OnceLock<Registry>);

impl RegistryLock {
    #[expect(clippy::result_large_err)]
    pub fn init(&self, value: Registry) -> Result<(), Registry> {
        self.0.set(value)
    }

    #[must_use]
    pub fn get(&self) -> Option<&Registry> {
        self.0.get()
    }
}

/// Returns `false` if the registry was already published.
pub fn init_vanilla_registry() -> bool {
    static INIT: Once = Once::new();

    let mut published = false;
    INIT.call_once(|| {
        let mut registry = Registry::new_vanilla();
        registry.freeze();
        published = REGISTRY.init(registry).is_ok();
    });
    published
}

impl Deref for RegistryLock {
    type Target = Registry;

    fn deref(&self) -> &Self::Target {
        self.0.get().expect("Registry not init")
    }
}

pub static REGISTRY: RegistryLock = RegistryLock(OnceLock::new());

/// Trait for types stored in a registry, allowing self-lookup of their numeric ID.
pub trait RegistryEntry: PartialEq + 'static {
    fn key(&self) -> &Identifier;
    fn try_id(&self) -> Option<usize>;

    /// # Panics
    /// Panics if the entry is not registered.
    fn id(&self) -> usize {
        self.try_id().expect("entry not found in registry")
    }
}

/// Generic trait for registries with a typed entry.
///
/// `Entry` is the concrete type (e.g. `Block`); all lookups return `&'static Entry`
/// to enforce cheap pointer copies and prevent expensive clones.
pub trait RegistryExt {
    type Entry: RegistryEntry;

    fn freeze(&mut self);
    fn by_id(&self, id: usize) -> Option<&'static Self::Entry>;
    fn by_key(&self, key: &Identifier) -> Option<&'static Self::Entry>;
    fn id_from_key(&self, key: &Identifier) -> Option<usize>;
    fn len(&self) -> usize;
    fn is_empty(&self) -> bool;
}

/// Registries of mob variants chosen by spawn conditions, such as the biome
/// (vanilla `VariantUtils.selectVariantToSpawn`).
pub trait SpawnVariantRegistry: RegistryExt {
    /// Picks the variant for a mob spawning in `biome`.
    fn select_spawn_variant(
        &self,
        biome: crate::biome::BiomeRef,
        random: &mut impl steel_utils::random::Random,
    ) -> Option<&'static Self::Entry>;
}

/// Registries of mob sound variants picked at random when the mob spawns.
pub trait SoundVariantRegistry: RegistryExt {
    /// Picks a random sound variant.
    fn pick_random(
        &self,
        random: &mut impl steel_utils::random::Random,
    ) -> Option<&'static Self::Entry> {
        let bound = i32::try_from(self.len()).ok()?;
        if bound == 0 {
            return None;
        }
        self.by_id(random.next_i32_bounded(bound) as usize)
    }
}

/// Trait for registries that support tagging entries.
pub trait TaggedRegistryExt: RegistryExt {
    fn register_tag(&mut self, tag: TagRef<Self::Entry>, keys: &[&'static str]);
    fn modify_tag(&mut self, tag: &Identifier, f: impl FnOnce(Vec<Identifier>) -> Vec<Identifier>);
    fn is_in_tag(
        &self,
        entry: &'static Self::Entry,
        tag: &(impl TagQuery<Self::Entry> + ?Sized),
    ) -> bool;
    fn get_tag(
        &self,
        tag: &(impl TagQuery<Self::Entry> + ?Sized),
    ) -> Option<Vec<&'static Self::Entry>>;
    fn iter_tag(
        &self,
        tag: &(impl TagQuery<Self::Entry> + ?Sized),
    ) -> impl Iterator<Item = &'static Self::Entry> + '_;
    fn tag_keys(&self) -> impl Iterator<Item = &Identifier> + '_;
}

pub const ADVANCEMENT_REGISTRY: Identifier = Identifier::vanilla_static("advancement");
pub const BLOCKS_REGISTRY: Identifier = Identifier::vanilla_static("block");
pub const ITEMS_REGISTRY: Identifier = Identifier::vanilla_static("item");
pub const BIOMES_REGISTRY: Identifier = Identifier::vanilla_static("worldgen/biome");
pub const CHAT_TYPE_REGISTRY: Identifier = Identifier::vanilla_static("chat_type");
pub const TRIM_PATTERN_REGISTRY: Identifier = Identifier::vanilla_static("trim_pattern");
pub const TRIM_MATERIAL_REGISTRY: Identifier = Identifier::vanilla_static("trim_material");
pub const DECORATED_POT_PATTERN_REGISTRY: Identifier =
    Identifier::vanilla_static("decorated_pot_pattern");
pub const WOLF_VARIANT_REGISTRY: Identifier = Identifier::vanilla_static("wolf_variant");
pub const WOLF_SOUND_VARIANT_REGISTRY: Identifier =
    Identifier::vanilla_static("wolf_sound_variant");
pub const PIG_VARIANT_REGISTRY: Identifier = Identifier::vanilla_static("pig_variant");
pub const PIG_SOUND_VARIANT_REGISTRY: Identifier = Identifier::vanilla_static("pig_sound_variant");
pub const CHICKEN_SOUND_VARIANT_REGISTRY: Identifier =
    Identifier::vanilla_static("chicken_sound_variant");
pub const CAT_SOUND_VARIANT_REGISTRY: Identifier = Identifier::vanilla_static("cat_sound_variant");
pub const COW_SOUND_VARIANT_REGISTRY: Identifier = Identifier::vanilla_static("cow_sound_variant");
pub const FROG_VARIANT_REGISTRY: Identifier = Identifier::vanilla_static("frog_variant");
pub const CAT_VARIANT_REGISTRY: Identifier = Identifier::vanilla_static("cat_variant");
pub const COW_VARIANT_REGISTRY: Identifier = Identifier::vanilla_static("cow_variant");
pub const CHICKEN_VARIANT_REGISTRY: Identifier = Identifier::vanilla_static("chicken_variant");
pub const PAINTING_VARIANT_REGISTRY: Identifier = Identifier::vanilla_static("painting_variant");
pub const PARTICLE_TYPE_REGISTRY: Identifier = Identifier::vanilla_static("particle_type");
pub const POSITION_SOURCE_TYPE_REGISTRY: Identifier =
    Identifier::vanilla_static("position_source_type");
pub const VILLAGER_TYPE_REGISTRY: Identifier = Identifier::vanilla_static("villager_type");
pub const VILLAGER_PROFESSION_REGISTRY: Identifier =
    Identifier::vanilla_static("villager_profession");
pub const DIMENSION_TYPE_REGISTRY: Identifier = Identifier::vanilla_static("dimension_type");
pub const DAMAGE_TYPE_REGISTRY: Identifier = Identifier::vanilla_static("damage_type");
pub const BANNER_PATTERN_REGISTRY: Identifier = Identifier::vanilla_static("banner_pattern");
pub const ENCHANTMENT_REGISTRY: Identifier = Identifier::vanilla_static("enchantment");
pub const JUKEBOX_SONG_REGISTRY: Identifier = Identifier::vanilla_static("jukebox_song");
pub const INSTRUMENT_REGISTRY: Identifier = Identifier::vanilla_static("instrument");
pub const DIALOG_REGISTRY: Identifier = Identifier::vanilla_static("dialog");
pub const MENU_TYPE_REGISTRY: Identifier = Identifier::vanilla_static("menu");
pub const MOB_EFFECT_REGISTRY: Identifier = Identifier::vanilla_static("mob_effect");
pub const MAP_DECORATION_TYPE_REGISTRY: Identifier =
    Identifier::vanilla_static("map_decoration_type");
pub const ZOMBIE_NAUTILUS_VARIANT_REGISTRY: Identifier =
    Identifier::vanilla_static("zombie_nautilus_variant");
pub const TIMELINE_REGISTRY: Identifier = Identifier::vanilla_static("timeline");
pub const BLOCK_ENTITY_TYPE_REGISTRY: Identifier = Identifier::vanilla_static("block_entity_type");
pub const FLUID_REGISTRY: Identifier = Identifier::vanilla_static("fluid");
pub const ENTITY_TYPE_REGISTRY: Identifier = Identifier::vanilla_static("entity_type");
pub const SOUND_EVENT_REGISTRY: Identifier = Identifier::vanilla_static("sound_event");
pub const POI_TYPE_REGISTRY: Identifier = Identifier::vanilla_static("point_of_interest_type");
pub const WORLD_CLOCK_REGISTRY: Identifier = Identifier::vanilla_static("world_clock");
pub const CONFIGURED_CARVER_REGISTRY: Identifier =
    Identifier::vanilla_static("worldgen/configured_carver");
pub const CONFIGURED_FEATURE_REGISTRY: Identifier =
    Identifier::vanilla_static("worldgen/configured_feature");
pub const PLACED_FEATURE_REGISTRY: Identifier =
    Identifier::vanilla_static("worldgen/placed_feature");
pub const BLOCK_STATE_PROVIDER_REGISTRY: Identifier =
    Identifier::vanilla_static("worldgen/block_state_provider");
pub const BLOCK_TRANSFORMER_REGISTRY: Identifier = Identifier::vanilla_static("block_transformer");
pub const BLOCK_SOUND_SET_REGISTRY: Identifier = Identifier::vanilla_static("block_sound_set");
pub const DISPENSE_BEHAVIOR_REGISTRY: Identifier = Identifier::vanilla_static("dispense_behavior");
pub const STRUCTURE_REGISTRY: Identifier = Identifier::vanilla_static("worldgen/structure");
pub const STRUCTURE_PROCESSOR_LIST_REGISTRY: Identifier =
    Identifier::vanilla_static("worldgen/processor_list");
pub const CUSTOM_STAT_REGISTRY: Identifier = Identifier::vanilla_static("custom_stat");
pub const STAT_TYPE_REGISTRY: Identifier = Identifier::vanilla_static("stat_type");
pub const TICKET_TYPE_REGISTRY: Identifier = Identifier::vanilla_static("ticket_type");

pub struct Registry {
    pub attributes: AttributeRegistry,
    pub blocks: BlockRegistry,
    pub items: ItemRegistry,
    pub data_components: DataComponentRegistry,
    pub data_component_predicate_types: DataComponentPredicateTypeRegistry,
    pub consume_effect_types: ConsumeEffectTypeRegistry,
    pub entity_data_serializers: EntityDataSerializerRegistry,
    pub biomes: BiomeRegistry,
    pub chat_types: ChatTypeRegistry,
    pub trim_patterns: TrimPatternRegistry,
    pub trim_materials: TrimMaterialRegistry,
    pub decorated_pot_patterns: DecoratedPotPatternRegistry,
    pub wolf_variants: WolfVariantRegistry,
    pub wolf_sound_variants: WolfSoundVariantRegistry,
    pub pig_sound_variants: PigSoundVariantRegistry,
    pub chicken_sound_variants: ChickenSoundVariantRegistry,
    pub cat_sound_variants: CatSoundVariantRegistry,
    pub cow_sound_variants: CowSoundVariantRegistry,
    pub pig_variants: PigVariantRegistry,
    pub frog_variants: FrogVariantRegistry,
    pub cat_variants: CatVariantRegistry,
    pub cow_variants: CowVariantRegistry,
    pub chicken_variants: ChickenVariantRegistry,
    pub painting_variants: PaintingVariantRegistry,
    pub particle_types: ParticleTypeRegistry,
    pub position_source_types: PositionSourceTypeRegistry,
    pub villager_types: VillagerTypeRegistry,
    pub villager_professions: VillagerProfessionRegistry,
    pub dimension_types: DimensionTypeRegistry,
    pub damage_types: DamageTypeRegistry,
    pub block_transformers: BlockTransformerRegistry,
    pub block_sound_sets: BlockSoundSetRegistry,
    pub dispense_behaviors: DispenseBehaviorRegistry,
    pub banner_patterns: BannerPatternRegistry,
    pub jukebox_songs: JukeboxSongRegistry,
    pub instruments: InstrumentRegistry,
    pub dialogs: DialogRegistry,
    pub menu_types: MenuTypeRegistry,
    pub mob_effects: MobEffectRegistry,
    pub map_decoration_types: MapDecorationTypeRegistry,
    pub potions: PotionRegistry,
    pub zombie_nautilus_variants: ZombieNautilusVariantRegistry,
    pub timelines: TimelineRegistry,
    pub recipe_types: RecipeTypeRegistry,
    pub recipe_book_categories: RecipeBookCategoryRegistry,
    pub recipes: RecipeRegistry,
    pub recipe_property_sets: RecipePropertySets,
    pub stonecutter_recipes: StonecutterRecipeSet,
    pub recipe_displays: RecipeDisplaySet,
    pub entity_types: EntityTypeRegistry,
    pub block_entity_types: BlockEntityTypeRegistry,
    pub game_rules: GameRuleRegistry,
    pub game_events: GameEventRegistry,
    pub sound_events: SoundEventRegistry,
    pub fluids: FluidRegistry,
    pub poi_types: PoiTypeRegistry,
    pub enchantments: EnchantmentRegistry,
    pub world_clocks: WorldClockRegistry,
    pub configured_carvers: ConfiguredCarverRegistry,
    pub block_state_providers: BlockStateProviderRegistry,
    pub configured_features: ConfiguredFeatureRegistry,
    pub placed_features: PlacedFeatureRegistry,
    pub structures: StructureRegistry,
    pub structure_processors: StructureProcessorListRegistry,
    pub custom_stats: CustomStatRegistry,
    pub stat_types: StatTypeRegistry,
    pub ticket_types: TicketTypeRegistry,
    pub advancements: AdvancementRegistry,
}

impl Debug for Registry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Registry {")
            .and_then(|()| f.write_fmt(format_args!("Blocks Loaded: {}", self.blocks.len())))
            .and_then(|()| f.write_str("}"))
    }
}

impl Registry {
    #[must_use]
    pub fn new_vanilla() -> Self {
        let mut registry = Self::new_empty();
        vanilla_advancements::register_advancements(&registry.advancements);
        vanilla_attributes::register_attributes(&mut registry.attributes);

        vanilla_blocks::register_blocks(&mut registry.blocks);
        vanilla_block_tags::BlockTag::register_block_tags(&mut registry.blocks);

        vanilla_components::register_vanilla_data_components(&mut registry.data_components);

        data_component_predicate::vanilla_data_component_predicate_types::register_data_component_predicate_types(
            &mut registry.data_component_predicate_types,
        );

        consume_effect::vanilla_consume_effect_types::register_consume_effect_types(
            &mut registry.consume_effect_types,
        );

        register_vanilla_entity_data_serializers(&mut registry.entity_data_serializers);

        vanilla_items::register_items(&mut registry.items);
        vanilla_item_tags::ItemTag::register_item_tags(&mut registry.items);

        vanilla_biomes::register_biomes(&mut registry.biomes);
        vanilla_biome_tags::BiomeTag::register_biome_tags(&mut registry.biomes);
        vanilla_chat_types::register_chat_types(&mut registry.chat_types);
        vanilla_trim_patterns::register_trim_patterns(&mut registry.trim_patterns);
        vanilla_trim_materials::register_trim_materials(&mut registry.trim_materials);
        vanilla_decorated_pot_patterns::register_decorated_pot_patterns(
            &mut registry.decorated_pot_patterns,
        );
        vanilla_wolf_variants::register_wolf_variants(&mut registry.wolf_variants);
        vanilla_wolf_sound_variants::register_wolf_sound_variants(
            &mut registry.wolf_sound_variants,
        );
        vanilla_pig_variants::register_pig_variants(&mut registry.pig_variants);
        vanilla_pig_sound_variants::register_pig_sound_variants(&mut registry.pig_sound_variants);
        vanilla_chicken_sound_variants::register_chicken_sound_variants(
            &mut registry.chicken_sound_variants,
        );
        vanilla_cat_sound_variants::register_cat_sound_variants(&mut registry.cat_sound_variants);
        vanilla_cow_sound_variants::register_cow_sound_variants(&mut registry.cow_sound_variants);
        vanilla_frog_variants::register_frog_variants(&mut registry.frog_variants);
        vanilla_cat_variants::register_cat_variants(&mut registry.cat_variants);
        vanilla_cow_variants::register_cow_variants(&mut registry.cow_variants);
        vanilla_chicken_variants::register_chicken_variants(&mut registry.chicken_variants);
        vanilla_painting_variants::register_painting_variants(&mut registry.painting_variants);
        vanilla_particle_types::register_particle_types(&mut registry.particle_types);
        vanilla_position_source_types::register_position_source_types(
            &mut registry.position_source_types,
        );
        vanilla_villager_types::register_villager_types(&mut registry.villager_types);
        vanilla_villager_professions::register_villager_professions(
            &mut registry.villager_professions,
        );
        vanilla_painting_variant_tags::PaintingVariantTag::register_painting_variant_tags(
            &mut registry.painting_variants,
        );
        vanilla_dimension_types::register_dimension_types(&mut registry.dimension_types);
        vanilla_damage_types::register_damage_types(&mut registry.damage_types);
        vanilla_damage_type_tags::DamageTypeTag::register_damage_type_tags(
            &mut registry.damage_types,
        );
        vanilla_block_transformers::register_block_transformers(&mut registry.block_transformers);
        vanilla_block_sound_sets::register_block_sound_sets(&mut registry.block_sound_sets);
        vanilla_block_sound_set_tags::BlockSoundSetTag::register_block_sound_set_tags(
            &mut registry.block_sound_sets,
        );
        vanilla_dispense_behaviors::register_dispense_behaviors(&mut registry.dispense_behaviors);
        vanilla_banner_patterns::register_banner_patterns(&mut registry.banner_patterns);
        vanilla_banner_pattern_tags::BannerPatternTag::register_banner_pattern_tags(
            &mut registry.banner_patterns,
        );
        vanilla_jukebox_songs::register_jukebox_songs(&mut registry.jukebox_songs);
        vanilla_instruments::register_instruments(&mut registry.instruments);
        vanilla_instrument_tags::InstrumentTag::register_instrument_tags(&mut registry.instruments);
        vanilla_dialogs::register_dialogs(&mut registry.dialogs);
        vanilla_dialog_tags::DialogTag::register_dialog_tags(&mut registry.dialogs);
        vanilla_menu_types::register_menu_types(&mut registry.menu_types);
        vanilla_mob_effects::register_mob_effects(&mut registry.mob_effects);
        vanilla_map_decoration_types::register_map_decoration_types(
            &mut registry.map_decoration_types,
        );
        vanilla_potions::register_potions(&mut registry.potions);
        vanilla_potion_tags::PotionTag::register_potion_tags(&mut registry.potions);
        vanilla_zombie_nautilus_variants::register_zombie_nautilus_variants(
            &mut registry.zombie_nautilus_variants,
        );
        vanilla_timelines::register_timelines(&mut registry.timelines);
        vanilla_timeline_tags::TimelineTag::register_timeline_tags(&mut registry.timelines);
        vanilla_recipe_types::register(&mut registry.recipe_types);
        vanilla_recipe_book_categories::register(&mut registry.recipe_book_categories);
        vanilla_recipes::register_recipes(&mut registry.recipes);
        vanilla_entities::register_entity_types(&mut registry.entity_types);
        vanilla_entity_type_tags::EntityTypeTag::register_entity_type_tags(
            &mut registry.entity_types,
        );
        vanilla_block_entity_types::register_block_entity_types(&mut registry.block_entity_types);
        vanilla_game_rules::register_game_rules(&mut registry.game_rules);
        vanilla_game_events::register_game_events(&mut registry.game_events);
        sound_events::register_sound_events(&mut registry.sound_events);

        vanilla_fluids::register_fluids(&mut registry.fluids);
        vanilla_fluid_tags::FluidTag::register_fluid_tags(&mut registry.fluids);

        vanilla_poi_types::register_poi_types(&mut registry.poi_types);
        vanilla_poi_type_tags::PoiTag::register_poi_tags(&mut registry.poi_types);
        registry.poi_types.build_state_index(&registry.blocks);

        vanilla_enchantments::register_enchantments(&mut registry.enchantments);
        vanilla_enchantment_tags::EnchantmentTag::register_enchantment_tags(
            &mut registry.enchantments,
        );

        vanilla_world_clocks::register_world_clocks(&mut registry.world_clocks);
        vanilla_structures::register_structures(&mut registry.structures);
        vanilla_structure_tags::StructureTag::register_structure_tags(&mut registry.structures);
        vanilla_structure_processors::register_structure_processor_lists(
            &mut registry.structure_processors,
        );

        vanilla_block_state_providers::register_block_state_providers(
            &mut registry.block_state_providers,
        );

        vanilla_configured_carvers::register_configured_carvers(&mut registry.configured_carvers);
        vanilla_configured_features::register_configured_features(
            &mut registry.configured_features,
        );
        vanilla_placed_features::register_placed_features(&mut registry.placed_features);

        vanilla_custom_stats::register_custom_stats(&mut registry.custom_stats);
        vanilla_stat_types::register_vanilla_stat_types(&mut registry.stat_types);

        vanilla_ticket_types::register_vanilla_ticket_types(&mut registry.ticket_types);
        steel_ticket_types::register_steel_ticket_types(&mut registry.ticket_types);

        registry
    }

    pub fn freeze(&mut self) {
        self.validate_references();

        self.attributes.freeze();
        self.blocks.freeze();
        self.data_components.freeze();
        self.data_component_predicate_types.freeze();
        self.consume_effect_types.freeze();
        self.entity_data_serializers.freeze();
        self.items.freeze();
        self.biomes.freeze();
        self.chat_types.freeze();
        self.trim_patterns.freeze();
        self.trim_materials.freeze();
        self.decorated_pot_patterns.freeze();
        self.wolf_variants.freeze();
        self.wolf_sound_variants.freeze();
        self.pig_variants.freeze();
        self.pig_sound_variants.freeze();
        self.chicken_sound_variants.freeze();
        self.cat_sound_variants.freeze();
        self.cow_sound_variants.freeze();
        self.frog_variants.freeze();
        self.cat_variants.freeze();
        self.cow_variants.freeze();
        self.chicken_variants.freeze();
        self.painting_variants.freeze();
        self.particle_types.freeze();
        self.position_source_types.freeze();
        self.villager_types.freeze();
        self.villager_professions.freeze();
        self.dimension_types.freeze();
        self.damage_types.freeze();
        self.block_transformers.freeze();
        self.block_sound_sets.freeze();
        self.dispense_behaviors.freeze();
        self.banner_patterns.freeze();
        self.jukebox_songs.freeze();
        self.instruments.freeze();
        self.dialogs.freeze();
        self.menu_types.freeze();
        self.mob_effects.freeze();
        self.map_decoration_types.freeze();
        self.potions.freeze();
        self.zombie_nautilus_variants.freeze();
        self.timelines.freeze();
        self.recipe_types.freeze();
        self.recipe_book_categories.freeze();
        self.recipes.freeze(&self.recipe_types);
        self.recipe_property_sets = RecipePropertySets::from_recipes(&self.recipes, &self.items);
        self.stonecutter_recipes = StonecutterRecipeSet::from_recipes(&self.recipes, &self.items);
        self.recipe_displays = RecipeDisplaySet::from_recipes(&self.recipes, &self.items);
        self.entity_types.freeze();
        self.block_entity_types.freeze();
        self.game_rules.freeze();
        self.game_events.freeze();
        self.sound_events.freeze();
        self.fluids.freeze();
        self.poi_types.freeze();
        self.enchantments.freeze();
        self.world_clocks.freeze();
        self.configured_carvers.freeze();
        self.block_state_providers.freeze();
        self.configured_features.freeze();
        self.placed_features.freeze();
        self.structures.freeze();
        self.structure_processors.freeze();
        self.custom_stats.freeze();
        self.stat_types.freeze();
        self.ticket_types.freeze();
        self.advancements.update_tree();
    }

    fn validate_references(&self) {
        let mut time_markers = rustc_hash::FxHashSet::default();
        for (_, timeline) in self.timelines.iter() {
            assert!(
                self.world_clocks.by_key(&timeline.clock.key).is_some(),
                "timeline {} references unknown world clock {}",
                timeline.key,
                timeline.clock.key
            );
            if let Some(period_ticks) = timeline.period_ticks {
                assert!(
                    period_ticks > 0,
                    "timeline {} has invalid period_ticks {}",
                    timeline.key,
                    period_ticks
                );
            }
            for marker in timeline.time_markers {
                assert!(
                    marker.ticks >= 0,
                    "time marker {} has invalid tick {}",
                    marker.key,
                    marker.ticks
                );
                if let Some(period_ticks) = timeline.period_ticks {
                    assert!(
                        marker.ticks < period_ticks,
                        "time marker {} tick {} is outside timeline {} period {}",
                        marker.key,
                        marker.ticks,
                        timeline.key,
                        period_ticks
                    );
                }
                assert!(
                    time_markers.insert((timeline.clock.key.clone(), marker.key.clone())),
                    "time marker {} is defined multiple times for world clock {}",
                    marker.key,
                    timeline.clock.key
                );
            }
        }

        for (_, dimension_type) in self.dimension_types.iter() {
            if let Some(clock) = dimension_type.default_clock {
                assert!(
                    self.world_clocks.by_key(&clock.key).is_some(),
                    "dimension type {} references unknown default world clock {}",
                    dimension_type.key,
                    clock.key
                );
            }
        }

        for (_, biome) in self.biomes.iter() {
            for carver_key in &biome.carvers {
                assert!(
                    self.configured_carvers.by_key(carver_key).is_some(),
                    "biome {} references unknown configured carver {}",
                    biome.key,
                    carver_key
                );
            }

            for feature_stage in &biome.features {
                for placed_feature_key in feature_stage {
                    assert!(
                        self.placed_features.by_key(placed_feature_key).is_some(),
                        "biome {} references unknown placed feature {}",
                        biome.key,
                        placed_feature_key
                    );
                }
            }
        }

        for (_, placed_feature) in self.placed_features.iter() {
            self.validate_placed_feature_data(&placed_feature.data);
        }

        for (_, configured_feature) in self.configured_features.iter() {
            self.validate_configured_feature_kind(&configured_feature.kind);
        }

        if !self.placed_features.is_empty() {
            for pool in vanilla_template_pools::vanilla_template_pools() {
                for (element, _) in &pool.elements {
                    self.validate_template_pool_feature_refs(element);
                }
            }
        }
    }

    fn validate_placed_feature_ref(&self, feature: &PlacedFeatureRef) {
        match feature {
            PlacedFeatureRef::Reference(feature) => {
                let key = &feature.key;
                assert!(
                    self.placed_features.by_key(key).is_some(),
                    "unknown placed feature reference {key}"
                );
            }
            PlacedFeatureRef::Inline(data) => self.validate_placed_feature_data(data),
        }
    }

    fn validate_placed_feature_data(&self, feature: &PlacedFeatureData) {
        self.validate_configured_feature_ref(&feature.feature);
    }

    fn validate_configured_feature_ref(&self, feature: &ConfiguredFeatureRef) {
        match feature {
            ConfiguredFeatureRef::Reference(feature) => {
                let key = &feature.key;
                assert!(
                    self.configured_features.by_key(key).is_some(),
                    "unknown configured feature reference {key}"
                );
            }
            ConfiguredFeatureRef::Inline(kind) => self.validate_configured_feature_kind(kind),
        }
    }

    fn validate_configured_feature_kind(&self, kind: &ConfiguredFeatureKind) {
        match kind {
            ConfiguredFeatureKind::RandomBooleanSelector(config) => {
                self.validate_placed_feature_ref(&config.feature_true);
                self.validate_placed_feature_ref(&config.feature_false);
            }
            ConfiguredFeatureKind::RandomSelector(config) => {
                for feature in &config.features {
                    self.validate_placed_feature_ref(&feature.feature);
                }
                self.validate_placed_feature_ref(&config.default);
            }
            ConfiguredFeatureKind::WeightedRandomSelector(config) => {
                for feature in &config.features {
                    self.validate_placed_feature_ref(&feature.data);
                }
            }
            ConfiguredFeatureKind::RootSystem(config) => {
                self.validate_placed_feature_ref(&config.feature);
            }
            ConfiguredFeatureKind::Fossil(config) => {
                assert!(
                    self.structure_processors
                        .by_key(&config.fossil_processors)
                        .is_some(),
                    "fossil configured feature references unknown processor list {}",
                    config.fossil_processors
                );
                assert!(
                    self.structure_processors
                        .by_key(&config.overlay_processors)
                        .is_some(),
                    "fossil configured feature references unknown processor list {}",
                    config.overlay_processors
                );
            }
            ConfiguredFeatureKind::SimpleRandomSelector(config) => {
                for feature in &config.features {
                    self.validate_placed_feature_ref(feature);
                }
            }
            ConfiguredFeatureKind::Sequence(config) => {
                for feature in &config.features {
                    self.validate_placed_feature_ref(feature);
                }
            }
            ConfiguredFeatureKind::VegetationPatch(config)
            | ConfiguredFeatureKind::WaterloggedVegetationPatch(config) => {
                self.validate_placed_feature_ref(&config.vegetation_feature);
            }
            _ => {}
        }
    }

    fn validate_template_pool_feature_refs(&self, element: &template_pool::PoolElement) {
        match element {
            template_pool::PoolElement::Feature { feature, .. } => {
                assert!(
                    self.placed_features.by_key(feature).is_some(),
                    "template pool references unknown placed feature {feature}"
                );
            }
            template_pool::PoolElement::List { elements, .. } => {
                for element in elements {
                    self.validate_template_pool_feature_refs(element);
                }
            }
            template_pool::PoolElement::Single { .. }
            | template_pool::PoolElement::LegacySingle { .. }
            | template_pool::PoolElement::Empty => {}
        }
    }

    #[must_use]
    pub fn new_empty() -> Self {
        Self {
            attributes: AttributeRegistry::new(),
            blocks: BlockRegistry::new(),
            data_components: DataComponentRegistry::new(),
            data_component_predicate_types: DataComponentPredicateTypeRegistry::new(),
            consume_effect_types: ConsumeEffectTypeRegistry::new(),
            entity_data_serializers: EntityDataSerializerRegistry::new(),
            items: ItemRegistry::new(),
            biomes: BiomeRegistry::new(),
            chat_types: ChatTypeRegistry::new(),
            trim_patterns: TrimPatternRegistry::new(),
            trim_materials: TrimMaterialRegistry::new(),
            decorated_pot_patterns: DecoratedPotPatternRegistry::new(),
            wolf_variants: WolfVariantRegistry::new(),
            wolf_sound_variants: WolfSoundVariantRegistry::new(),
            pig_variants: PigVariantRegistry::new(),
            pig_sound_variants: PigSoundVariantRegistry::new(),
            chicken_sound_variants: ChickenSoundVariantRegistry::new(),
            cat_sound_variants: CatSoundVariantRegistry::new(),
            cow_sound_variants: CowSoundVariantRegistry::new(),
            frog_variants: FrogVariantRegistry::new(),
            cat_variants: CatVariantRegistry::new(),
            cow_variants: CowVariantRegistry::new(),
            chicken_variants: ChickenVariantRegistry::new(),
            painting_variants: PaintingVariantRegistry::new(),
            particle_types: ParticleTypeRegistry::new(),
            position_source_types: PositionSourceTypeRegistry::new(),
            villager_types: VillagerTypeRegistry::new(),
            villager_professions: VillagerProfessionRegistry::new(),
            dimension_types: DimensionTypeRegistry::new(),
            damage_types: DamageTypeRegistry::new(),
            block_transformers: BlockTransformerRegistry::new(),
            block_sound_sets: BlockSoundSetRegistry::new(),
            dispense_behaviors: DispenseBehaviorRegistry::new(),
            banner_patterns: BannerPatternRegistry::new(),
            jukebox_songs: JukeboxSongRegistry::new(),
            instruments: InstrumentRegistry::new(),
            dialogs: DialogRegistry::new(),
            menu_types: MenuTypeRegistry::new(),
            mob_effects: MobEffectRegistry::new(),
            map_decoration_types: MapDecorationTypeRegistry::new(),
            potions: PotionRegistry::new(),
            zombie_nautilus_variants: ZombieNautilusVariantRegistry::new(),
            timelines: TimelineRegistry::new(),
            recipe_types: RecipeTypeRegistry::new(),
            recipe_book_categories: RecipeBookCategoryRegistry::new(),
            recipes: RecipeRegistry::new(),
            recipe_property_sets: RecipePropertySets::default(),
            stonecutter_recipes: StonecutterRecipeSet::default(),
            recipe_displays: RecipeDisplaySet::default(),
            entity_types: EntityTypeRegistry::new(),
            block_entity_types: BlockEntityTypeRegistry::new(),
            game_rules: GameRuleRegistry::new(),
            game_events: GameEventRegistry::new(),
            sound_events: SoundEventRegistry::new(),
            fluids: FluidRegistry::new(),
            world_clocks: WorldClockRegistry::new(),
            poi_types: PoiTypeRegistry::new(),
            enchantments: EnchantmentRegistry::new(),
            configured_carvers: ConfiguredCarverRegistry::new(),
            block_state_providers: BlockStateProviderRegistry::new(),
            configured_features: ConfiguredFeatureRegistry::new(),
            placed_features: PlacedFeatureRegistry::new(),
            structures: StructureRegistry::new(),
            structure_processors: StructureProcessorListRegistry::new(),
            custom_stats: CustomStatRegistry::new(),
            stat_types: StatTypeRegistry::new(),
            ticket_types: TicketTypeRegistry::new(),
            advancements: AdvancementRegistry::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::OnceLock;

    use rustc_hash::FxHashMap;

    use steel_utils::Identifier;

    use super::{Registry, RegistryExt};
    use crate::biome::{Biome, BiomeEffects, GrassColorModifier, TemperatureModifier};

    fn biome_with_refs(carvers: Vec<Identifier>, features: Vec<Vec<Identifier>>) -> &'static Biome {
        Box::leak(Box::new(Biome {
            key: Identifier::new_static("test", "missing_carver_biome"),
            has_precipitation: false,
            temperature: 0.5,
            downfall: 0.0,
            temperature_modifier: TemperatureModifier::None,
            effects: BiomeEffects {
                fog_color: 0,
                sky_color: 0,
                water_color: 0,
                water_fog_color: 0,
                foliage_color: None,
                grass_color: None,
                dry_foliage_color: None,
                grass_color_modifier: GrassColorModifier::None,
                music: None,
                ambient_sound: None,
                additions_sound: None,
                mood_sound: None,
                particle: None,
            },
            creature_spawn_probability: 0.0,
            creature_world_gen_spawn_probability: None,
            spawners: FxHashMap::default(),
            spawn_costs: FxHashMap::default(),
            carvers,
            features,
            id: OnceLock::new(),
        }))
    }

    #[test]
    #[should_panic(expected = "references unknown configured carver")]
    fn freeze_rejects_missing_biome_carver_reference() {
        let mut registry = Registry::new_empty();
        registry.biomes.register(biome_with_refs(
            vec![Identifier::vanilla_static("missing_carver")],
            Vec::new(),
        ));

        registry.freeze();
    }

    #[test]
    #[should_panic(expected = "references unknown placed feature")]
    fn freeze_rejects_missing_biome_placed_feature_reference() {
        let mut registry = Registry::new_empty();
        registry.biomes.register(biome_with_refs(
            Vec::new(),
            vec![vec![Identifier::vanilla_static("missing_feature")]],
        ));

        registry.freeze();
    }

    #[test]
    fn vanilla_feature_registries_initialize_and_validate() {
        let mut registry = Registry::new_vanilla();
        registry.freeze();

        assert!(
            registry
                .configured_features
                .by_key(&Identifier::vanilla_static("ore_diamond_small"))
                .is_some()
        );
        assert!(
            registry
                .placed_features
                .by_key(&Identifier::vanilla_static("ore_diamond"))
                .is_some()
        );
    }

    #[test]
    fn vanilla_static_entity_data_registries_initialize_in_vanilla_order() {
        let registry = Registry::new_vanilla();
        let entity_effect = Identifier::vanilla_static("entity_effect");
        let dust = Identifier::vanilla_static("dust");
        let plains = Identifier::vanilla_static("plains");
        let none = Identifier::vanilla_static("none");
        let tabby = Identifier::vanilla_static("tabby");
        let angry = Identifier::vanilla_static("angry");
        let big = Identifier::vanilla_static("big");
        let earth = Identifier::vanilla_static("earth");

        assert_eq!(
            registry.particle_types.by_id(21).map(|entry| &entry.key),
            Some(&dust)
        );
        assert_eq!(
            registry.particle_types.by_id(28).map(|entry| &entry.key),
            Some(&entity_effect)
        );
        assert_eq!(
            registry.villager_types.by_id(2).map(|entry| &entry.key),
            Some(&plains)
        );
        assert_eq!(
            registry
                .villager_professions
                .by_id(0)
                .map(|entry| &entry.key),
            Some(&none)
        );
        assert_eq!(
            registry.cat_variants.by_id(9).map(|entry| &entry.key),
            Some(&tabby)
        );
        assert_eq!(
            registry
                .wolf_sound_variants
                .by_id(0)
                .map(|entry| &entry.key),
            Some(&angry)
        );
        assert_eq!(
            registry.pig_sound_variants.by_id(0).map(|entry| &entry.key),
            Some(&big)
        );
        assert_eq!(
            registry.painting_variants.by_id(16).map(|entry| &entry.key),
            Some(&earth)
        );
    }

    #[test]
    fn vanilla_game_events_initialize_in_vanilla_order() {
        let registry = Registry::new_vanilla();
        let block_activate = Identifier::vanilla_static("block_activate");
        let unequip = Identifier::vanilla_static("unequip");
        let resonate_1 = Identifier::vanilla_static("resonate_1");
        let resonate_10 = Identifier::vanilla_static("resonate_10");

        assert_eq!(
            registry.game_events.by_id(0).map(|event| &event.key),
            Some(&block_activate)
        );
        assert_eq!(
            registry.game_events.by_id(45).map(|event| &event.key),
            Some(&unequip)
        );
        assert_eq!(
            registry.game_events.by_id(46).map(|event| &event.key),
            Some(&resonate_1)
        );
        assert_eq!(
            registry.game_events.by_id(55).map(|event| &event.key),
            Some(&resonate_10)
        );
    }
}
