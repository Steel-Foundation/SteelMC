use glam::DVec3;
use simdnbt::owned::NbtTag;

use steel_registry::biome::BiomeRef;
use steel_registry::dimension_type::{DimensionType, DimensionTypeRef};
use steel_registry::entity_type::MobCategory;
use steel_registry::environment_attribute::{
    AttributeModifierEntry, AttributeNbt, AttributeRange, AttributeType, BiomeSource,
    ConstantLayer, EnvironmentAttribute, EnvironmentAttributeFlags, EnvironmentAttributeLayer,
    EnvironmentAttributeMap, EnvironmentAttributeMapEntry, EnvironmentSampleContext, FLOAT,
    LazyValue, OverrideModifier,
};
use steel_registry::environment_attribute::{MoonPhase, TriState};
use steel_registry::init_vanilla_registry;
use steel_registry::vanilla_dimension_types::{OVERWORLD, THE_NETHER};
use steel_registry::vanilla_entities;
use steel_registry::vanilla_environment_attributes::{
    EYEBLOSSOM_OPEN, FAST_LAVA, INCREASED_FIRE_BURNOUT, MONSTERS_BURN, MOON_PHASE,
    NATURAL_MOB_SPAWNS, SKY_LIGHT_LEVEL, SUN_ANGLE,
};
use steel_registry::{vanilla_biomes, vanilla_world_clocks};
use steel_utils::value_providers::IntProvider;
use steel_utils::{BlockPos, DowncastType, DowncastTypeKey, Identifier};

use super::EnvironmentAttributeSystem;
use crate::world::clock::WorldClockManager;

const F32_CLOSE_EPSILON: f32 = 0.000_001;
const OVERWORLD_WAKE_UP_TICKS: i64 = 0;
const OVERWORLD_DAY_TICKS: i64 = 1_000;
const OVERWORLD_NOON_TICKS: i64 = 6_000;
const OVERWORLD_SUNSET_TICKS: i64 = 12_000;
const OVERWORLD_SUNSET_INTERPOLATION_TICKS: i64 = 12_768;
const OVERWORLD_MIDNIGHT_TICKS: i64 = 18_000;
const ORIGIN: DVec3 = DVec3::new(0.5, 64.0, 0.5);

/// Resolves every position to one biome, or to none.
struct FixedBiome(Option<BiomeRef>);

impl BiomeSource for FixedBiome {
    fn noise_biome(&self, _quart_x: i32, _quart_y: i32, _quart_z: i32) -> Option<BiomeRef> {
        self.0
    }

    fn biome(&self, _pos: BlockPos) -> Option<BiomeRef> {
        self.0
    }
}

const NO_BIOME: FixedBiome = FixedBiome(None);

struct Fixture {
    system: EnvironmentAttributeSystem,
    clocks: WorldClockManager,
}

impl Fixture {
    fn new(dimension_type: DimensionTypeRef, can_have_weather: bool, ticks: i64) -> Self {
        init_vanilla_registry();
        let mut clocks = WorldClockManager::new();
        assert_eq!(
            clocks.set_total_ticks(&vanilla_world_clocks::OVERWORLD, ticks),
            Some(())
        );
        Self {
            system: EnvironmentAttributeSystem::builder()
                .add_default_layers(dimension_type, can_have_weather)
                .build(),
            clocks,
        }
    }

    fn overworld(ticks: i64) -> Self {
        Self::new(&OVERWORLD, true, ticks)
    }

    fn context<'a>(
        &'a self,
        rain_level: f32,
        thunder_level: f32,
        biomes: &'a dyn BiomeSource,
    ) -> EnvironmentSampleContext<'a> {
        EnvironmentSampleContext {
            clocks: &self.clocks,
            rain_level,
            thunder_level,
            biomes,
        }
    }

    fn sky_light_level(&self, rain_level: f32, thunder_level: f32) -> f32 {
        self.system.get_dimension_value(
            &SKY_LIGHT_LEVEL,
            &self.context(rain_level, thunder_level, &NO_BIOME),
        )
    }

    fn monsters_burn(&self) -> bool {
        self.system
            .get_value(&MONSTERS_BURN, ORIGIN, &self.context(0.0, 0.0, &NO_BIOME))
    }
}

fn assert_f32_close(left: f32, right: f32) {
    assert!(
        (left - right).abs() < F32_CLOSE_EPSILON,
        "left={left}, right={right}"
    );
}

#[test]
fn overworld_sky_light_uses_generated_day_timeline() {
    assert_f32_close(
        Fixture::overworld(OVERWORLD_DAY_TICKS).sky_light_level(0.0, 0.0),
        15.0,
    );
    assert_f32_close(
        Fixture::overworld(OVERWORLD_NOON_TICKS).sky_light_level(0.0, 0.0),
        15.0,
    );
    assert_f32_close(
        Fixture::overworld(OVERWORLD_MIDNIGHT_TICKS).sky_light_level(0.0, 0.0),
        4.0,
    );
}

#[test]
fn overworld_moon_brightness_follows_moon_phase_timeline() {
    for (ticks, expected_phase, expected_brightness) in [
        (0, MoonPhase::FullMoon, 1.0),
        (24_000, MoonPhase::WaningGibbous, 0.75),
        (96_000, MoonPhase::NewMoon, 0.0),
    ] {
        let fixture = Fixture::overworld(ticks);
        let phase =
            fixture
                .system
                .get_value(&MOON_PHASE, ORIGIN, &fixture.context(0.0, 0.0, &NO_BIOME));
        assert_eq!(phase, expected_phase, "ticks={ticks}");
        assert_eq!(
            DimensionType::MOON_BRIGHTNESS_PER_PHASE[phase.index() as usize],
            expected_brightness,
            "ticks={ticks}"
        );
    }
}

#[test]
fn overworld_sky_light_interpolates_sunset_from_generated_keyframes() {
    assert_f32_close(
        Fixture::overworld(OVERWORLD_SUNSET_INTERPOLATION_TICKS).sky_light_level(0.0, 0.0),
        9.503_051,
    );
}

#[test]
fn overworld_sun_angle_uses_vanilla_cubic_bezier_easing() {
    let sun_angle = |ticks| {
        let fixture = Fixture::overworld(ticks);
        fixture
            .system
            .get_value(&SUN_ANGLE, ORIGIN, &fixture.context(0.0, 0.0, &NO_BIOME))
    };
    assert_f32_close(sun_angle(OVERWORLD_WAKE_UP_TICKS), 282.374_33);
    assert_f32_close(sun_angle(OVERWORLD_SUNSET_TICKS), 77.625_66);
    assert_f32_close(sun_angle(OVERWORLD_MIDNIGHT_TICKS), 180.0);
}

#[test]
fn sky_light_level_applies_vanilla_weather_alpha_layers() {
    let noon = Fixture::overworld(OVERWORLD_NOON_TICKS);
    assert_f32_close(noon.sky_light_level(1.0, 0.0), 11.5625);
    assert_f32_close(noon.sky_light_level(1.0, 1.0), 9.199_219);
}

#[test]
fn dimensions_without_weather_ignore_weather_levels() {
    let nether = Fixture::new(&THE_NETHER, false, OVERWORLD_NOON_TICKS);
    assert_f32_close(nether.sky_light_level(1.0, 1.0), 4.0);
}

#[test]
fn monsters_burn_follows_the_generated_daylight_window() {
    // Daylight spans the period wrap: sunrise at 23460, sunset at 12542.
    for ticks in [0, 6_000, 12_000, 12_541, 23_460, 23_999] {
        assert!(
            Fixture::overworld(ticks).monsters_burn(),
            "monsters_burn should hold at tick {ticks}"
        );
    }
    for ticks in [12_542, 18_000, 23_000, 23_459] {
        assert!(
            !Fixture::overworld(ticks).monsters_burn(),
            "monsters_burn should be off at tick {ticks}"
        );
    }
}

#[test]
fn monsters_burn_is_off_in_dimensions_without_the_day_timeline() {
    assert!(!Fixture::new(&THE_NETHER, false, OVERWORLD_NOON_TICKS).monsters_burn());
}

#[test]
fn dimension_constant_layer_sets_fast_lava() {
    let fast_lava = |dimension_type, can_have_weather| {
        let fixture = Fixture::new(dimension_type, can_have_weather, OVERWORLD_NOON_TICKS);
        fixture
            .system
            .get_dimension_value(&FAST_LAVA, &fixture.context(0.0, 0.0, &NO_BIOME))
    };
    assert!(fast_lava(&THE_NETHER, false));
    assert!(!fast_lava(&OVERWORLD, true));
}

#[test]
fn biome_layer_reads_the_biome_at_the_sampled_position() {
    let fixture = Fixture::overworld(OVERWORLD_NOON_TICKS);
    let burnout = |biome: Option<BiomeRef>| {
        fixture.system.get_value(
            &INCREASED_FIRE_BURNOUT,
            ORIGIN,
            &fixture.context(0.0, 0.0, &FixedBiome(biome)),
        )
    };
    assert!(burnout(Some(&vanilla_biomes::JUNGLE)));
    assert!(!burnout(Some(&vanilla_biomes::PLAINS)));
    assert!(!burnout(None));
}

#[test]
fn eyeblossom_open_holds_tri_state_keyframes_of_the_day_timeline() {
    let eyeblossom_open = |ticks| {
        let fixture = Fixture::overworld(ticks);
        fixture.system.get_value(
            &EYEBLOSSOM_OPEN,
            ORIGIN,
            &fixture.context(0.0, 0.0, &NO_BIOME),
        )
    };
    // Open from tick 12600, closed from tick 23401, wrapping over the day.
    assert_eq!(eyeblossom_open(OVERWORLD_NOON_TICKS), TriState::False);
    assert_eq!(eyeblossom_open(OVERWORLD_MIDNIGHT_TICKS), TriState::True);
    assert_eq!(eyeblossom_open(23_401), TriState::False);
}

#[test]
fn biome_natural_mob_spawns_overlay_the_empty_default() {
    let fixture = Fixture::overworld(OVERWORLD_NOON_TICKS);
    let spawns = fixture.system.get_value(
        &NATURAL_MOB_SPAWNS,
        ORIGIN,
        &fixture.context(0.0, 0.0, &FixedBiome(Some(&vanilla_biomes::PLAINS))),
    );

    let creatures = spawns.get_mobs_to_spawn(MobCategory::Creature);
    assert_eq!(
        creatures[0].value.entity_type().key,
        vanilla_entities::SHEEP.key
    );
    assert_eq!(creatures[0].weight, 12);
    assert!(matches!(
        creatures[0].value.count(),
        IntProvider::Constant(4)
    ));

    let glow_squid = &spawns.get_mobs_to_spawn(MobCategory::UndergroundWaterCreature)[0];
    assert!(matches!(
        glow_squid.value.count(),
        IntProvider::Uniform {
            min_inclusive: 4,
            max_inclusive: 6
        }
    ));
    assert!(spawns.get_mobs_in_category(MobCategory::Axolotls).is_none());
}

/// A value type a plugin would add, unknown to Steel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PluginValue(i32);

// SAFETY: Test-only key unique to `PluginValue`.
unsafe impl DowncastType for PluginValue {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:test/plugin_value");
}

impl AttributeNbt for PluginValue {
    fn to_nbt(&self) -> NbtTag {
        NbtTag::Int(self.0)
    }
}

static PLUGIN_VALUE_TYPE: AttributeType<PluginValue> =
    AttributeType::not_interpolated(Identifier::new_static("plugin", "value"));

static PLUGIN_ATTRIBUTE: EnvironmentAttribute<PluginValue> = EnvironmentAttribute::new(
    Identifier::new_static("plugin", "attribute"),
    &PLUGIN_VALUE_TYPE,
    LazyValue::new(PluginValue(1)),
    AttributeRange::Any,
    EnvironmentAttributeFlags::DEFAULT,
);

static PLUGIN_OVERRIDE: AttributeModifierEntry<PluginValue, OverrideModifier> =
    AttributeModifierEntry::new(OverrideModifier, PluginValue(10));

static PLUGIN_MAP: EnvironmentAttributeMap =
    EnvironmentAttributeMap::new(&[EnvironmentAttributeMapEntry::new(
        &PLUGIN_ATTRIBUTE,
        &PLUGIN_OVERRIDE,
    )]);

/// Shares `PLUGIN_ATTRIBUTE`'s key with another value type.
static CONFLICTING_ATTRIBUTE: EnvironmentAttribute<f32> = EnvironmentAttribute::new(
    Identifier::new_static("plugin", "attribute"),
    &FLOAT,
    LazyValue::new(0.0),
    AttributeRange::Any,
    EnvironmentAttributeFlags::DEFAULT,
);

struct AddOne;

impl ConstantLayer<PluginValue> for AddOne {
    fn apply_constant(&self, value: PluginValue) -> PluginValue {
        PluginValue(value.0 + 1)
    }
}

struct Identity;

impl ConstantLayer<f32> for Identity {
    fn apply_constant(&self, value: f32) -> f32 {
        value
    }
}

#[test]
fn plugin_value_types_sample_data_and_typed_layers() {
    init_vanilla_registry();
    let clocks = WorldClockManager::new();
    let system = EnvironmentAttributeSystem::builder()
        .add_constant_layer_map(PLUGIN_MAP)
        .add_layer(
            &PLUGIN_ATTRIBUTE,
            EnvironmentAttributeLayer::Constant(Box::new(AddOne)),
        )
        .build();
    let context = EnvironmentSampleContext {
        clocks: &clocks,
        rain_level: 0.0,
        thunder_level: 0.0,
        biomes: &NO_BIOME,
    };
    assert_eq!(
        system.get_value(&PLUGIN_ATTRIBUTE, ORIGIN, &context),
        PluginValue(11)
    );
}

#[test]
#[should_panic(expected = "cannot be added to attribute plugin:attribute")]
fn layers_of_another_value_type_under_one_key_are_rejected() {
    let _ = EnvironmentAttributeSystem::builder()
        .add_constant_layer_map(PLUGIN_MAP)
        .add_layer(
            &CONFLICTING_ATTRIBUTE,
            EnvironmentAttributeLayer::Constant(Box::new(Identity)),
        );
}
