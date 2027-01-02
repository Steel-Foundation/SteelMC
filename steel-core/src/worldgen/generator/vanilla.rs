mod terrain;

use std::marker::PhantomData;
use std::path::Path;
use std::sync::Arc;

use glam::IVec3;
use rustc_hash::FxHashSet;

use steel_registry::biome::BiomeRef;
use steel_registry::blocks::block_state_ext::BlockStateExt;
use steel_registry::carver::ConfiguredCarver;
use steel_registry::{REGISTRY, RegistryEntry, RegistryExt, vanilla_biomes};
use steel_utils::random::{
    Random, RandomSource, RandomSplitter, legacy_random::LegacyRandom, xoroshiro::Xoroshiro,
};
use steel_utils::{BlockPos, ChunkPos, Identifier};
use steel_worldgen::biomes::{BiomeSourceKind, OverworldClimateSampler};
use steel_worldgen::density::{DimensionNoises, NoiseSettings};
use steel_worldgen::density_functions::{
    end::EndNoises, nether::NetherNoises, overworld::OverworldNoises,
};
use steel_worldgen::noise::{
    Beardifier, CornerColumnStore, LazyAquifer, OreVeinMaterial, OreVeinifier,
    PreliminarySurfaceStore,
};
use steel_worldgen::noise_parameters::get_noise_parameters;
use steel_worldgen::structure::GenerationContext;

use self::terrain::{ChunkTerrainBuilder, NoiseTerrain};
use crate::chunk::Chunk;
use crate::chunk::noise_biomes::NoiseBiomeChunk;
use crate::chunk::paletted_container::NoiseBiomePalette;
use crate::worldgen::carver::{CarveRun, CarvingContext, CarvingMask, SourceChunk};
use crate::worldgen::feature::FeatureDecorationRunner;
use crate::worldgen::generator::surface_biomes::SurfaceBiomeClasses;
use crate::worldgen::generator::{
    ChunkGenerator, GenerationChunk, TerrainPhase, worldgen_region_random_from_splitter,
};
use crate::worldgen::region::WorldGenRegion;
use crate::worldgen::structure::{StructureGenerator, create_structures};
use crate::worldgen::surface::SurfaceSystem;

/// How many chunks away carvers can start and still reach a chunk.
const CARVER_CHUNK_RADIUS: i32 = 8;

/// Where a dimension's spawn search starts: vanilla's `NoiseBasedChunkGenerator.getOrigin`,
/// which reads the noise settings' spawn target rather than the biome source.
pub trait NoiseSpawnTarget {
    /// Defaults to the origin, for settings without a spawn target.
    #[must_use]
    fn initial_spawn_search_origin(_biome_source: &BiomeSourceKind, _seed: u64) -> BlockPos {
        BlockPos::new(0, 0, 0)
    }
}

impl NoiseSpawnTarget for OverworldNoises {
    fn initial_spawn_search_origin(biome_source: &BiomeSourceKind, seed: u64) -> BlockPos {
        match biome_source {
            BiomeSourceKind::Overworld(source) => source.climate_sampler().find_spawn_position(),
            _ => OverworldClimateSampler::new(seed).find_spawn_position(),
        }
    }
}

impl NoiseSpawnTarget for NetherNoises {}

impl NoiseSpawnTarget for EndNoises {}

/// A chunk generator for vanilla (normal) world generation.
///
/// Matches vanilla's `NoiseBasedChunkGenerator`. The biome source is pluggable
/// per-dimension — overworld, nether, and end each provide a different
/// [`BiomeSourceKind`] variant.
///
/// Generic over `N: DimensionNoises` to support different dimensions with
/// their own transpiled density functions and noise settings.
pub struct VanillaGenerator<N: DimensionNoises> {
    /// Biome source for this dimension. Determines biomes at each quart position.
    biome_source: BiomeSourceKind,
    /// Pre-resolved carvers when every possible biome shares one carver list.
    /// `None` retains vanilla's per-source biome lookup.
    uniform_carvers: Option<Box<[&'static ConfiguredCarver]>>,
    /// Noise generators for this dimension's density functions.
    /// Boxed because noise structs can be large.
    noises: Box<N>,
    /// Seed positional splitter for per-chunk construction of aquifers.
    splitter: RandomSplitter,
    /// Preliminary surface levels shared by every aquifer this generator builds.
    preliminary_surface: Arc<PreliminarySurfaceStore>,
    /// boundary corner columns shared with neighbors
    corner_columns: CornerColumnStore,
    /// Ore vein generator for replacing stone with ore blocks.
    ore_veinifier: Option<OreVeinifier>,
    /// Surface system for biome-specific block replacement.
    surface_system: SurfaceSystem,
    /// Which vanilla surface extension biomes this source can produce.
    surface_extension_biomes: SurfaceExtensionBiomes,
    /// Biome classes the surface rule cannot tell apart.
    surface_biome_classes: Option<SurfaceBiomeClasses>,
    /// Whether any block state this dimension's surface rules can place carries a fluid.
    surface_rules_have_fluid: bool,
    /// World seed as i64 (matching Java's long), used for structures and carver seeding.
    seed: i64,
    /// Shared structure placement/selection engine.
    structure_generator: StructureGenerator,
    /// Cached placed-feature order for biome decoration.
    feature_runner: FeatureDecorationRunner,
    _phantom: PhantomData<N>,
}

#[derive(Clone, Copy)]
struct SurfaceExtensionBiomes {
    eroded_badlands: bool,
    frozen_ocean: bool,
}

impl SurfaceExtensionBiomes {
    fn from_possible(possible_biomes: &FxHashSet<Identifier>) -> Self {
        Self {
            eroded_badlands: possible_biomes.contains(&vanilla_biomes::ERODED_BADLANDS.key),
            frozen_ocean: possible_biomes.contains(&vanilla_biomes::FROZEN_OCEAN.key)
                || possible_biomes.contains(&vanilla_biomes::DEEP_FROZEN_OCEAN.key),
        }
    }

    const fn needs_surface_biome(self) -> bool {
        self.eroded_badlands || self.frozen_ocean
    }
}

impl<N: DimensionNoises> VanillaGenerator<N> {
    /// Creates a new `VanillaGenerator` with the given biome source and seed.
    ///
    /// # Panics
    /// Panics if SHA-256 hash output is shorter than 8 bytes (cannot happen).
    #[must_use]
    pub fn new(
        world_path: Option<&Path>,
        biome_source: BiomeSourceKind,
        seed: u64,
        thread_pool: &rayon::ThreadPool,
    ) -> Self {
        // Nether uses Java's LCG; overworld/end use Xoroshiro.
        let splitter = if N::Settings::LEGACY_RANDOM_SOURCE {
            LegacyRandom::from_seed(seed).next_positional()
        } else {
            Xoroshiro::from_seed(seed).next_positional()
        };
        let noise_params = get_noise_parameters();
        let noises = N::create(seed, &splitter, &noise_params);

        let ore_veinifier = if N::Settings::MATERIAL_ORE_VEINS_ENABLED {
            Some(OreVeinifier::new(&splitter))
        } else {
            None
        };

        let surface_system = SurfaceSystem::new(
            &splitter,
            &noise_params,
            N::surface_noise_ids(),
            N::surface_gradient_ids(),
            N::Settings::SEA_LEVEL,
        );

        // Force the lazy parameter-list R-tree inside the configured generation
        // pool so its parallel construction does not initialize Rayon's global pool.
        let possible_biome_refs = thread_pool.install(|| biome_source.possible_biome_refs());
        let possible_biomes = biome_source.possible_biomes();
        let surface_extension_biomes = SurfaceExtensionBiomes::from_possible(&possible_biomes);
        let structure_generator =
            StructureGenerator::vanilla(seed as i64, world_path, &biome_source, thread_pool);
        let feature_runner = FeatureDecorationRunner::new(&possible_biome_refs, &REGISTRY);
        let uniform_carvers = Self::uniform_carver_biome(&possible_biomes).map(|biome| {
            biome
                .carvers
                .iter()
                .map(|key| {
                    REGISTRY.configured_carvers.by_key(key).unwrap_or_else(|| {
                        panic!(
                            "biome {} references unknown configured carver {key}",
                            biome.key
                        )
                    })
                })
                .collect::<Box<[_]>>()
        });
        let surface_rules_have_fluid = N::surface_rule_block_states()
            .iter()
            .any(BlockStateExt::has_fluid)
            || surface_system.clay_bands_have_fluid()
            || (0..N::material_ore_vein_count()).any(|rule| {
                [
                    OreVeinMaterial::Filler,
                    OreVeinMaterial::Ore,
                    OreVeinMaterial::RawOre,
                ]
                .into_iter()
                .any(|material| N::material_ore_vein_state(rule, material).has_fluid())
            });

        Self {
            biome_source,
            uniform_carvers,
            noises: Box::new(noises),
            splitter,
            preliminary_surface: Arc::default(),
            corner_columns: CornerColumnStore::default(),
            ore_veinifier,
            surface_system,
            surface_extension_biomes,
            surface_biome_classes: SurfaceBiomeClasses::new::<N>(),
            surface_rules_have_fluid,
            seed: seed as i64,
            structure_generator,
            feature_runner,
            _phantom: PhantomData,
        }
    }

    fn uniform_carver_biome(possible_biomes: &FxHashSet<Identifier>) -> Option<BiomeRef> {
        let mut possible_biomes = possible_biomes.iter();
        let first_key = possible_biomes.next()?;
        let first = REGISTRY.biomes.by_key(first_key)?;

        possible_biomes
            .all(|key| {
                REGISTRY
                    .biomes
                    .by_key(key)
                    .is_some_and(|biome| biome.carvers == first.carvers)
            })
            .then_some(first)
    }
}

impl<N: DimensionNoises> VanillaGenerator<N> {
    /// Marks everything that carvers starting in nearby chunks remove from the chunk.
    fn carving_mask(&self, chunk: GenerationChunk<'_, TerrainPhase>) -> Option<CarvingMask> {
        if self.uniform_carvers.as_deref().is_some_and(<[_]>::is_empty) {
            return None;
        }

        let pos = chunk.pos();
        let ctx = CarvingContext {
            min_y: N::Settings::MIN_Y,
            gen_depth: N::Settings::HEIGHT,
            sea_level: N::Settings::SEA_LEVEL,
        };
        let mut mask = CarvingMask::for_worldgen_context(
            chunk.min_y().max(ctx.min_y),
            chunk.height().min(ctx.gen_depth),
        );

        let mut run = CarveRun {
            ctx,
            chunk_min_x: pos.0.x * 16,
            chunk_min_z: pos.0.y * 16,
            mask: &mut mask,
        };
        if let Some(carvers) = self.uniform_carvers.as_deref() {
            let sources = (-CARVER_CHUNK_RADIUS..=CARVER_CHUNK_RADIUS)
                .flat_map(|dx| (-CARVER_CHUNK_RADIUS..=CARVER_CHUNK_RADIUS).map(move |dz| (dx, dz)))
                .map(|(dx, dz)| ChunkPos::new(pos.0.x + dx, pos.0.y + dz));
            run.run_uniform(carvers, sources, self.seed);
        } else {
            let mut biome_sampler = self.biome_source.chunk_sampler();
            let sources = (-CARVER_CHUNK_RADIUS..=CARVER_CHUNK_RADIUS)
                .flat_map(|dx| (-CARVER_CHUNK_RADIUS..=CARVER_CHUNK_RADIUS).map(move |dz| (dx, dz)))
                .map(|(dx, dz)| {
                    let source = ChunkPos::new(pos.0.x + dx, pos.0.y + dz);
                    let biome = biome_sampler.sample(source.0.x * 4, 0, source.0.y * 4);
                    SourceChunk { pos: source, biome }
                });
            run.run_all(sources, self.seed);
        }

        (!mask.is_empty()).then_some(mask)
    }
}

impl<N: DimensionNoises + NoiseSpawnTarget> ChunkGenerator for VanillaGenerator<N> {
    fn min_y(&self) -> i32 {
        N::Settings::MIN_Y
    }

    fn gen_depth(&self) -> i32 {
        N::Settings::HEIGHT
    }

    fn noise_biome(&self, quart_x: i32, quart_y: i32, quart_z: i32) -> BiomeRef {
        self.biome_source
            .chunk_sampler()
            .sample(quart_x, quart_y, quart_z)
    }

    fn noise_biomes(&self, positions: &[IVec3]) -> Vec<BiomeRef> {
        let mut sampler = self.biome_source.chunk_sampler();
        positions
            .iter()
            .map(|pos| sampler.sample(pos.x, pos.y, pos.z))
            .collect()
    }

    fn find_closest_biome_3d(
        &self,
        origin: BlockPos,
        search_radius: i32,
        sample_resolution_horizontal: i32,
        sample_resolution_vertical: i32,
        allowed: &dyn Fn(BiomeRef) -> bool,
    ) -> Option<(BlockPos, BiomeRef)> {
        self.biome_source.find_closest_biome_3d(
            origin,
            search_radius,
            sample_resolution_horizontal,
            sample_resolution_vertical,
            N::Settings::MIN_Y,
            N::Settings::MIN_Y + N::Settings::HEIGHT - 1,
            allowed,
        )
    }

    fn initial_spawn_search_origin(&self) -> BlockPos {
        N::initial_spawn_search_origin(&self.biome_source, self.seed as u64)
    }

    fn structure_generator(&self) -> Option<&StructureGenerator> {
        Some(&self.structure_generator)
    }

    fn create_structures(&self, chunk: &Chunk) {
        let pos = chunk.pos();
        let chunk_x = pos.0.x;
        let chunk_z = pos.0.y;

        let mut sampler = self.biome_source.chunk_sampler();
        let chunk_min_x = chunk_x * 16;
        let chunk_min_z = chunk_z * 16;

        let mut height_cache = N::ColumnCache::default();
        let sea_level = N::Settings::SEA_LEVEL;

        // No eager `init_grid`: most chunks' structures (mineshaft, village)
        // use their own caches, and the 1–4 column probes of the remainder
        // hit this cache's lazy single-entry mode cheaply. Eager 5×5 quart
        // init cost ~36µs per chunk with no payoff.
        let mut aquifer = LazyAquifer::new(
            chunk_min_x,
            chunk_min_z,
            &self.splitter,
            &*self.noises,
            &self.preliminary_surface,
        );
        let mut surface_y_cache: Option<i32> = None;
        let mut height_cache_grid_ready = false;
        let mut ctx = GenerationContext::<'_, '_, N>::new(
            self.seed,
            chunk_x,
            chunk_z,
            sea_level,
            &self.noises,
            &self.splitter,
            &self.preliminary_surface,
            self.structure_generator.template_pools(),
            self.structure_generator.templates(),
            &mut sampler,
            &mut height_cache,
            &mut aquifer,
            &mut surface_y_cache,
            &mut height_cache_grid_ready,
        );

        create_structures(&self.structure_generator, chunk, &mut ctx);
    }

    #[expect(
        clippy::needless_range_loop,
        reason = "the sampling order differs from the storage order"
    )]
    fn create_noise_biomes(&self, chunk: &Chunk) -> NoiseBiomeChunk {
        let pos = chunk.pos();
        let min_y = chunk.min_y();
        let min_quart = IVec3::new(pos.0.x * 4, min_y >> 2, pos.0.y * 4);

        let mut sampler = self.biome_source.chunk_sampler();
        // Climate noise that ignores Y is shared by every sample of a column.
        sampler.init_grid(pos.0.x * 16, pos.0.y * 16);

        // The biome lookup resolves ties by its previous result, so the sampling order must
        // stay section, X, Y, Z.
        let sections = (0..chunk.sections().sections.len())
            .map(|section_index| {
                let section_quart_y =
                    min_quart.y + (section_index * NoiseBiomePalette::SIZE) as i32;
                let mut cube = Box::new(
                    [[[0; NoiseBiomePalette::SIZE]; NoiseBiomePalette::SIZE];
                        NoiseBiomePalette::SIZE],
                );
                for x in 0..NoiseBiomePalette::SIZE {
                    for y in 0..NoiseBiomePalette::SIZE {
                        for z in 0..NoiseBiomePalette::SIZE {
                            let biome = sampler.sample(
                                min_quart.x + x as i32,
                                section_quart_y + y as i32,
                                min_quart.z + z as i32,
                            );
                            cube[y][z][x] = biome.id() as u16;
                        }
                    }
                }
                NoiseBiomePalette::from_cube(cube)
            })
            .collect();
        NoiseBiomeChunk::new(min_y, sections)
    }

    fn build_terrain(
        &self,
        chunk: GenerationChunk<'_, TerrainPhase>,
        beardifier: Option<&Beardifier>,
    ) {
        let mut noise = NoiseTerrain::generate(self, chunk.pos(), beardifier);
        let carving_mask = self.carving_mask(chunk);
        ChunkTerrainBuilder::new(self, chunk, carving_mask).fill_chunk(&mut noise);
    }

    fn create_worldgen_region_random(&self, _world_seed: i64, center: ChunkPos) -> RandomSource {
        worldgen_region_random_from_splitter(&self.splitter, center)
    }

    fn spawns_original_mobs(&self) -> bool {
        !N::Settings::DISABLE_MOB_GENERATION
    }

    fn apply_biome_decorations(&self, region: &mut WorldGenRegion<'_>) {
        self.feature_runner.decorate(region, &REGISTRY, self.seed);
    }
}

#[cfg(test)]
mod tests {
    use steel_registry::vanilla_biomes;
    use steel_worldgen::biomes::BiomeSourceKind;

    use super::{NoiseSpawnTarget as _, OverworldNoises};

    #[test]
    fn fixed_biome_overworld_keeps_climate_spawn_origin() {
        let seed = 12_345;
        assert_eq!(
            OverworldNoises::initial_spawn_search_origin(
                &BiomeSourceKind::fixed(&vanilla_biomes::LUSH_CAVES),
                seed
            ),
            OverworldNoises::initial_spawn_search_origin(&BiomeSourceKind::overworld(seed), seed),
        );
    }
}
