//! Vanilla `EnvironmentAttributeSystem`: layered sampling of environment
//! attributes for one world.
//!
//! Each read starts from the attribute's default and applies its layers in
//! registration order: dimension constants, biome layers, timeline tracks,
//! then weather.
//!
//! Differences from vanilla:
//! Layers read world state from an [`EnvironmentSampleContext`] snapshot
//! passed per read instead of capturing the level. Samplers of every value
//! type share one map, so each read downcasts once. Nothing is cached per
//! tick; every read recomputes from the layers.
//!
//! Vanilla caches each sampled value until `invalidateTickCache`, which runs
//! at the start of `ServerLevel.tick` and on every clock change. Recomputing
//! matches it only because nothing a layer reads changes after the first read
//! of a tick: weather changes in `World::tick_weather` and clocks change in
//! `World::tick_time`, both before any read. A read added before those calls,
//! or a weather change during a tick, would break that equivalence.
//!
//! Spatial biome interpolation is client side and not implemented; the
//! server never passes one.

mod weather_attributes;

#[cfg(test)]
mod tests;

use glam::DVec3;
use rustc_hash::FxHashMap;

use steel_math::keyframe_track::lerp_float;
use steel_registry::biome::BiomeRef;
use steel_registry::dimension_type::{DimensionType, DimensionTypeRef};
use steel_registry::environment_attribute::{
    AttributeValue, BiomeSource, ClockSource, EnvironmentAttribute, EnvironmentAttributeLayer,
    EnvironmentAttributeMap, EnvironmentSampleContext, ErasedEnvironmentAttribute,
    ErasedEnvironmentAttributeRef, ErasedValueSampler, LayerValueTypeMismatch, ValueSampler,
};
use steel_registry::world_clock::WorldClockRef;
use steel_registry::{REGISTRY, RegistryExt as _, vanilla_environment_attributes};
use steel_utils::{BlockPos, Downcast as _, ErasedType, Identifier};

use super::World;
use super::clock::WorldClockManager;
use super::obfuscate_biome_seed;
pub use weather_attributes::WeatherLayer;

/// Samples every layered environment attribute of a world.
pub struct EnvironmentAttributeSystem {
    samplers: FxHashMap<Identifier, Box<dyn ErasedValueSampler>>,
}

impl EnvironmentAttributeSystem {
    /// Starts a system with no layers.
    #[must_use]
    pub fn builder() -> EnvironmentAttributeSystemBuilder {
        EnvironmentAttributeSystemBuilder::default()
    }

    /// Builds the layers vanilla gives a server level of `dimension_type`.
    #[must_use]
    pub(super) fn for_level(dimension_type: DimensionTypeRef) -> Self {
        Self::builder()
            .add_default_layers(
                dimension_type,
                World::dimension_can_have_weather(dimension_type),
            )
            .build()
    }

    /// Returns whether any layer modifies `attribute`.
    #[must_use]
    pub fn has_layers(&self, attribute: &(impl ErasedEnvironmentAttribute + ?Sized)) -> bool {
        self.samplers.contains_key(attribute.key())
    }

    /// Samples `attribute` ignoring positional layers.
    ///
    /// Vanilla rejects positional attributes here in development builds;
    /// Steel asserts the same in debug builds.
    #[must_use]
    pub fn get_dimension_value<V: AttributeValue>(
        &self,
        attribute: &EnvironmentAttribute<V>,
        context: &EnvironmentSampleContext<'_>,
    ) -> V {
        debug_assert!(
            !attribute.is_positional(),
            "Position must always be provided for positional attribute {}",
            attribute.key()
        );
        self.sample(attribute, None, context)
    }

    /// Samples `attribute` at `pos`.
    #[must_use]
    pub fn get_value<V: AttributeValue>(
        &self,
        attribute: &EnvironmentAttribute<V>,
        pos: DVec3,
        context: &EnvironmentSampleContext<'_>,
    ) -> V {
        self.sample(attribute, Some(pos), context)
    }

    fn sample<V: AttributeValue>(
        &self,
        attribute: &EnvironmentAttribute<V>,
        pos: Option<DVec3>,
        context: &EnvironmentSampleContext<'_>,
    ) -> V {
        let value = attribute.default_value().clone();
        let Some(sampler) = self.samplers.get(attribute.key()) else {
            return value;
        };
        let sampler: &dyn ErasedType = sampler.as_ref();
        let Some(sampler) = sampler.downcast_ref::<ValueSampler<V>>() else {
            // The builder keeps one value type per key, so only an
            // unregistered attribute reusing a registered key gets here.
            debug_assert!(
                false,
                "attribute {} is read with another value type than its layers",
                attribute.key()
            );
            return value;
        };
        attribute.sanitize_value(sampler.sample(value, pos, context))
    }
}

/// Collects layers per attribute, as vanilla's `EnvironmentAttributeSystem.Builder`.
///
/// Attribute keys are unique, so every layer added for one key must share its
/// value type. Adding a layer of another value type panics, like registering a
/// duplicate registry key.
#[derive(Default)]
pub struct EnvironmentAttributeSystemBuilder {
    samplers: FxHashMap<Identifier, Box<dyn ErasedValueSampler>>,
}

impl EnvironmentAttributeSystemBuilder {
    /// Adds the static and dynamic layers vanilla gives a server level.
    #[must_use]
    pub fn add_default_layers(
        self,
        dimension_type: DimensionTypeRef,
        can_have_weather: bool,
    ) -> Self {
        self.add_static_layers(dimension_type)
            .add_dynamic_layers(dimension_type, can_have_weather)
    }

    /// Adds the dimension's constant layer and a biome layer for every
    /// attribute any biome provides.
    #[must_use]
    pub fn add_static_layers(mut self, dimension_type: DimensionTypeRef) -> Self {
        self = self.add_constant_layer_map(dimension_type.attributes);

        let mut biome_attributes: Vec<ErasedEnvironmentAttributeRef> = Vec::new();
        for (_, biome) in REGISTRY.biomes.iter() {
            for attribute in biome.attributes.attributes() {
                if !biome_attributes
                    .iter()
                    .any(|known| known.key() == attribute.key())
                {
                    biome_attributes.push(attribute);
                }
            }
        }
        for attribute in biome_attributes {
            self.sampler_mut(attribute).add_biome_layer();
        }
        self
    }

    /// Adds the dimension's timeline tracks and, when the dimension has
    /// weather, the built-in weather layers.
    #[must_use]
    pub fn add_dynamic_layers(
        mut self,
        dimension_type: DimensionTypeRef,
        can_have_weather: bool,
    ) -> Self {
        for timeline in dimension_type.timelines() {
            for &track in timeline.attribute_tracks {
                let added = self
                    .sampler_mut(track.attribute())
                    .add_timeline_track_layer(timeline, track);
                Self::expect_value_type(added);
            }
        }
        if can_have_weather {
            self = weather_attributes::add_builtin_layers(self);
        }
        self
    }

    /// Adds one constant layer per entry of `map`.
    #[must_use]
    pub fn add_constant_layer_map(mut self, map: EnvironmentAttributeMap) -> Self {
        for entry in map.entries() {
            let added = self
                .sampler_mut(entry.attribute())
                .add_dimension_layer(entry.modifier());
            Self::expect_value_type(added);
        }
        self
    }

    /// Appends `layer` to `attribute`'s sampling chain.
    ///
    /// # Panics
    ///
    /// Panics if a layer of another value type was added under the same
    /// attribute key.
    #[must_use]
    pub fn add_layer<V: AttributeValue>(
        mut self,
        attribute: &'static EnvironmentAttribute<V>,
        layer: EnvironmentAttributeLayer<V>,
    ) -> Self {
        let sampler = self.sampler_mut(attribute);
        let found = sampler.attribute().value_type_key();
        let sampler: &mut dyn ErasedType = sampler;
        let Some(sampler) = sampler.downcast_mut::<ValueSampler<V>>() else {
            Self::expect_value_type(Err(LayerValueTypeMismatch {
                attribute: attribute.key().clone(),
                expected: found,
                found: attribute.value_type_key(),
            }));
            return self;
        };
        sampler.add_layer(layer);
        self
    }

    /// Finishes the system.
    #[must_use]
    pub fn build(self) -> EnvironmentAttributeSystem {
        EnvironmentAttributeSystem {
            samplers: self.samplers,
        }
    }

    /// Returns `attribute`'s sampler, creating it with the attribute's value
    /// type on first use.
    fn sampler_mut(
        &mut self,
        attribute: ErasedEnvironmentAttributeRef,
    ) -> &mut dyn ErasedValueSampler {
        self.samplers
            .entry(attribute.key().clone())
            .or_insert_with(|| attribute.new_value_sampler())
            .as_mut()
    }

    /// Panics on a layer whose value type differs from its attribute key's
    /// earlier layers; see the type docs.
    #[expect(
        clippy::panic,
        reason = "two value types under one attribute key is a fatal setup error, like a duplicate registry key"
    )]
    fn expect_value_type(added: Result<(), LayerValueTypeMismatch>) {
        if let Err(mismatch) = added {
            panic!("{mismatch}");
        }
    }
}

/// Reads a world's environment attributes, as vanilla's
/// `level.environmentAttributes()`.
///
/// Each read takes the world's `level_data` read lock and `weather` lock;
/// calling it while holding either deadlocks.
pub struct EnvironmentAttributeReader<'a> {
    world: &'a World,
}

impl EnvironmentAttributeReader<'_> {
    /// Samples a non-positional `attribute`.
    #[must_use]
    pub fn get_dimension_value<V: AttributeValue>(&self, attribute: &EnvironmentAttribute<V>) -> V {
        self.sample(attribute, None)
    }

    /// Samples `attribute` at the center of `pos`.
    #[must_use]
    pub fn get_value<V: AttributeValue>(
        &self,
        attribute: &EnvironmentAttribute<V>,
        pos: BlockPos,
    ) -> V {
        self.get_value_at(attribute, pos.get_center())
    }

    /// Samples `attribute` at `pos`.
    #[must_use]
    pub fn get_value_at<V: AttributeValue>(
        &self,
        attribute: &EnvironmentAttribute<V>,
        pos: DVec3,
    ) -> V {
        self.sample(attribute, Some(pos))
    }

    fn sample<V: AttributeValue>(
        &self,
        attribute: &EnvironmentAttribute<V>,
        pos: Option<DVec3>,
    ) -> V {
        let system = &self.world.environment_attributes;
        if !system.has_layers(attribute) {
            return attribute.default_value().clone();
        }
        self.with_context(|context| match pos {
            Some(pos) => system.get_value(attribute, pos, context),
            None => system.get_dimension_value(attribute, context),
        })
    }

    fn with_context<R>(&self, sample: impl FnOnce(&EnvironmentSampleContext<'_>) -> R) -> R {
        let (rain_level, thunder_level) = self.world.weather_levels();
        let level_data = self.world.level_data.read();
        let biomes = LockedWorldBiomes {
            world: self.world,
            biome_zoom_seed: obfuscate_biome_seed(level_data.data().seed),
        };
        sample(&EnvironmentSampleContext {
            clocks: level_data.world_clocks(),
            rain_level,
            thunder_level,
            biomes: &biomes,
        })
    }
}

/// A world's biomes for sampling while its `level_data` read lock is held.
///
/// Takes the zoom seed from the held guard so full-resolution biome lookups
/// never read-lock `level_data` again, which deadlocks once a writer queues.
struct LockedWorldBiomes<'a> {
    world: &'a World,
    biome_zoom_seed: i64,
}

impl BiomeSource for LockedWorldBiomes<'_> {
    fn noise_biome(&self, quart_x: i32, quart_y: i32, quart_z: i32) -> Option<BiomeRef> {
        BiomeSource::noise_biome(self.world, quart_x, quart_y, quart_z)
    }

    fn biome(&self, pos: BlockPos) -> Option<BiomeRef> {
        self.world
            .biome_at_with_zoom_seed(self.biome_zoom_seed, pos)
    }
}

impl World {
    /// Returns read access to this world's environment attributes.
    #[must_use]
    pub const fn environment_attributes(&self) -> EnvironmentAttributeReader<'_> {
        EnvironmentAttributeReader { world: self }
    }

    /// Samples `attribute` at `pos`, using `biomes` for positional layers.
    ///
    /// Worldgen passes its region so sampling never touches the chunk map.
    #[must_use]
    pub fn environment_value_with_biomes<V: AttributeValue>(
        &self,
        attribute: &EnvironmentAttribute<V>,
        pos: DVec3,
        biomes: &dyn BiomeSource,
    ) -> V {
        let system = &self.environment_attributes;
        if !system.has_layers(attribute) {
            return attribute.default_value().clone();
        }
        let (rain_level, thunder_level) = self.weather_levels();
        let level_data = self.level_data.read();
        system.get_value(
            attribute,
            pos,
            &EnvironmentSampleContext {
                clocks: level_data.world_clocks(),
                rain_level,
                thunder_level,
                biomes,
            },
        )
    }

    /// `Level.getRainLevel(1.0F)` and `Level.getThunderLevel(1.0F)`.
    fn weather_levels(&self) -> (f32, f32) {
        let weather = self.weather.lock();
        let rain_level = lerp_float(1.0, &weather.previous_rain_level, &weather.rain_level);
        let thunder_level =
            lerp_float(1.0, &weather.previous_thunder_level, &weather.thunder_level) * rain_level;
        (rain_level, thunder_level)
    }

    /// Returns the moon brightness multiplier sampled at `pos`, used by local difficulty.
    #[must_use]
    pub fn moon_brightness(&self, pos: BlockPos) -> f32 {
        let phase = self
            .environment_attributes()
            .get_value(&vanilla_environment_attributes::MOON_PHASE, pos);
        DimensionType::MOON_BRIGHTNESS_PER_PHASE[phase.index() as usize]
    }
}

impl ClockSource for WorldClockManager {
    fn total_ticks(&self, clock: WorldClockRef) -> Option<i64> {
        Self::total_ticks(self, clock)
    }
}

impl BiomeSource for World {
    fn noise_biome(&self, quart_x: i32, quart_y: i32, quart_z: i32) -> Option<BiomeRef> {
        let biome_id = self.noise_biome_id(quart_x, quart_y, quart_z)?;
        REGISTRY.biomes.by_id(usize::from(biome_id))
    }

    fn biome(&self, pos: BlockPos) -> Option<BiomeRef> {
        self.biome_at(pos)
    }
}
