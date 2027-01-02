//! Traits for dimension-specific noise generation.
//!
//! These traits abstract over dimension-specific types (overworld, nether, etc.)
//! allowing generic chunk generation code to work with any dimension's transpiled
//! density functions.

use rustc_hash::FxHashMap;

use super::NoiseParameters;
use crate::BlockStateId;
use crate::noise::{OreVeinMaterial, OreVeinifier};
use crate::random::RandomSplitter;
use crate::surface::SurfaceRuleContext;
use crate::surface_partial::PartialSurfaceRule;

/// Noise settings for a dimension, parsed from the datapack.
///
/// These are compile-time constants generated from `noise_settings` JSON files.
pub trait NoiseSettings: Send + Sync {
    /// Minimum Y coordinate for this dimension.
    const MIN_Y: i32;
    /// Total height of the world in blocks.
    const HEIGHT: i32;
    /// Sea level Y coordinate.
    const SEA_LEVEL: i32;
    /// Cell width in blocks (XZ direction).
    const CELL_WIDTH: i32;
    /// Cell height in blocks (Y direction).
    const CELL_HEIGHT: i32;
    /// Whether aquifers are enabled for this dimension.
    const AQUIFERS_ENABLED: bool;
    /// Whether ore veins are enabled for this dimension.
    const ORE_VEINS_ENABLED: bool;
    /// Whether this dimension's material rule contains ore veins.
    const MATERIAL_ORE_VEINS_ENABLED: bool;
    /// Whether this dimension uses Java's LCG random (true) or Xoroshiro (false).
    const LEGACY_RANDOM_SOURCE: bool;
    /// whether the generator skips original mob spawning
    const DISABLE_MOB_GENERATION: bool;

    /// Get the default fluid state ID for this dimension.
    fn default_fluid_id() -> BlockStateId;
}

/// Column cache for a dimension's flat-cached density function results.
///
/// Stores Y-independent values that only need to be computed once per (x, z) column.
pub trait ColumnCache: Clone + Default + Send + Sync {
    /// The associated noises type for this cache.
    type Noises: DimensionNoises<ColumnCache = Self>;

    /// Ensure the cache is populated for the given block coordinates.
    ///
    /// If the cache already holds values for this column, this is a no-op.
    fn ensure(&mut self, x: i32, z: i32, noises: &Self::Noises);

    /// Ensure only biome-router flat values are populated for `(x, z)`.
    fn ensure_biomes(&mut self, x: i32, z: i32, noises: &Self::Noises) {
        self.ensure(x, z, noises);
    }

    /// Evaluates the quart-quantized preliminary surface level at `(x, z)`,
    /// reusing the precomputed grid when present and skipping unrelated flat noises.
    fn preliminary_surface_level(&mut self, x: i32, z: i32, noises: &Self::Noises) -> i32 {
        let qx = (x >> 2) << 2;
        let qz = (z >> 2) << 2;
        self.ensure(qx, qz, noises);
        noises
            .router_preliminary_surface_level(self, qx, 0, qz)
            .floor() as i32
    }

    /// Evaluates four quart-quantized preliminary surface levels in a single batch.
    fn preliminary_surface_levels_4(
        &mut self,
        xs: [i32; 4],
        zs: [i32; 4],
        noises: &Self::Noises,
    ) -> [i32; 4] {
        [
            self.preliminary_surface_level(xs[0], zs[0], noises),
            self.preliminary_surface_level(xs[1], zs[1], noises),
            self.preliminary_surface_level(xs[2], zs[2], noises),
            self.preliminary_surface_level(xs[3], zs[3], noises),
        ]
    }

    /// Pre-compute flat-cached values for all quart positions in a chunk.
    ///
    /// Matches vanilla's `NoiseChunk.FlatCache`: eagerly fills a 2D grid of
    /// `(quart_size+1)²` entries (size baked in per dimension at compile time).
    /// After this call, `ensure()` for in-bounds positions is an O(1) grid
    /// lookup. Out-of-bounds positions fall back to on-the-fly evaluation at
    /// raw (non-quantized) coordinates.
    fn init_grid(&mut self, chunk_block_x: i32, chunk_block_z: i32, noises: &Self::Noises);

    /// Pre-compute only the 4×4 in-chunk biome-router grid entries.
    fn init_biome_grid(&mut self, chunk_block_x: i32, chunk_block_z: i32, noises: &Self::Noises) {
        self.init_grid(chunk_block_x, chunk_block_z, noises);
    }

    /// Pre-compute only terrain/aquifer/ore grid entries (skipping biome-only noises).
    fn init_terrain_grid(&mut self, chunk_block_x: i32, chunk_block_z: i32, noises: &Self::Noises) {
        self.init_grid(chunk_block_x, chunk_block_z, noises);
    }
}

/// Static channel-dependency metadata for tiered Overworld-style noise evaluation.
///
/// Allows `NoiseChunk` to skip evaluating gated noise channels (noodle ridges,
/// ore vein A/B) and provably-air sky corners (entrances + upper blended noise)
/// while remaining bit-identical to evaluating all channels eagerly.
#[derive(Debug, Clone, Copy)]
pub struct ChannelDependencyGates {
    /// Exclusive upper Y above which channel 0 is constant and never reads blended noise.
    pub blended_y_max_exclusive: i32,
    /// Minimum Y at which channel 0's sloped-cheese upper bound is valid for air culling.
    pub min_air_cull_y: i32,
    /// Interpolation channel gating noodle cave ridge channels (`2..=4`).
    pub noodle_gate_channel: usize,
    /// Inclusive lower bound of the inactive noodle range (`[-1e6, 0)` with rounding margin).
    pub noodle_inactive_min: f32,
    /// Inclusive upper bound of the inactive noodle range (`[-1e6, 0)` with rounding margin).
    pub noodle_inactive_max: f32,
    /// Interpolation channel gating ore vein ridge channels (`6..=7`).
    pub ore_vein_gate_channel: usize,
    /// Absolute-value threshold below which ore vein ridge channels cannot activate.
    pub ore_vein_inactive_abs: f32,
    /// Lower iron ore-vein Y range `[iron_y_min, iron_y_max_exclusive)`.
    pub iron_y_min: i32,
    /// Exclusive upper Y of iron ore veins.
    pub iron_y_max_exclusive: i32,
    /// Lower copper ore-vein Y range `[copper_y_min, copper_y_max_exclusive)`.
    pub copper_y_min: i32,
    /// Exclusive upper Y of copper ore veins.
    pub copper_y_max_exclusive: i32,
}

/// All noise generators and density functions for a dimension.
///
/// This trait abstracts over dimension-specific noise types (`OverworldNoises`,
/// `NetherNoises`, etc.) allowing generic code to work with any dimension.
pub trait DimensionNoises: Sized + Send + Sync {
    /// The column cache type for this dimension.
    type ColumnCache: ColumnCache<Noises = Self>;
    /// The noise settings type for this dimension.
    type Settings: NoiseSettings;

    /// Create all noise generators from a world seed and its positional splitter.
    fn create(
        seed: u64,
        splitter: &RandomSplitter,
        params: &FxHashMap<String, NoiseParameters>,
    ) -> Self;

    // ── Router functions ────────────────────────────────────────────────────

    /// Final density for terrain generation (positive = solid, negative = air).
    fn router_final_density(&self, cache: &mut Self::ColumnCache, x: i32, y: i32, z: i32) -> f32;

    /// Depth from surface (used for terrain shaping).
    fn router_depth(&self, cache: &mut Self::ColumnCache, x: i32, y: i32, z: i32) -> f32;

    // ── Aquifer router functions ────────────────────────────────────────────

    /// Whether aquifer noise lookups require a prepared column cache.
    ///
    /// Returning `false` promises that barrier, floodedness, spread and lava
    /// all use their explicit coordinates without reading prepared cache values.
    /// Custom implementations retain column-cache preparation by default.
    #[must_use]
    fn aquifer_needs_column_cache() -> bool {
        true
    }

    /// Barrier noise for aquifer boundaries.
    fn router_barrier(&self, cache: &mut Self::ColumnCache, x: i32, y: i32, z: i32) -> f32;

    /// Fluid level floodedness for aquifers.
    fn router_fluid_level_floodedness(
        &self,
        cache: &mut Self::ColumnCache,
        x: i32,
        y: i32,
        z: i32,
    ) -> f32;

    /// Fluid level spread for aquifers.
    fn router_fluid_level_spread(
        &self,
        cache: &mut Self::ColumnCache,
        x: i32,
        y: i32,
        z: i32,
    ) -> f32;

    /// Lava placement noise for aquifers.
    fn router_lava(&self, cache: &mut Self::ColumnCache, x: i32, y: i32, z: i32) -> f32;

    // ── Ore vein router functions ───────────────────────────────────────────

    /// Vein toggle (sign determines copper vs iron).
    fn router_vein_toggle(&self, cache: &mut Self::ColumnCache, x: i32, y: i32, z: i32) -> f32;

    /// Vein ridged noise for ore placement.
    fn router_vein_ridged(&self, cache: &mut Self::ColumnCache, x: i32, y: i32, z: i32) -> f32;

    /// Vein gap noise for ore vs filler placement.
    fn router_vein_gap(&self, cache: &mut Self::ColumnCache, x: i32, y: i32, z: i32) -> f32;

    // ── Climate/biome router functions (Y-independent, cached) ──────────────

    /// Erosion value (cached in column cache).
    fn router_erosion(&self, cache: &mut Self::ColumnCache, x: i32, y: i32, z: i32) -> f32;

    /// Continentalness value (cached in column cache).
    fn router_continentalness(&self, cache: &mut Self::ColumnCache, x: i32, y: i32, z: i32) -> f32;

    /// Temperature value (cached in column cache).
    fn router_temperature(&self, cache: &mut Self::ColumnCache, x: i32, y: i32, z: i32) -> f32;

    /// Vegetation/humidity value (cached in column cache).
    fn router_vegetation(&self, cache: &mut Self::ColumnCache, x: i32, y: i32, z: i32) -> f32;

    /// Ridges/weirdness value (cached in column cache).
    fn router_ridges(&self, cache: &mut Self::ColumnCache, x: i32, y: i32, z: i32) -> f32;

    /// Preliminary surface level (cached in column cache).
    fn router_preliminary_surface_level(
        &self,
        cache: &mut Self::ColumnCache,
        x: i32,
        y: i32,
        z: i32,
    ) -> f32;

    // ── Interpolation functions ─────────────────────────────────────────────

    /// Total number of distinct interpolation channels across all router entries.
    fn interpolated_count() -> usize;

    /// Whether vein functions have interpolation channels.
    fn vein_interp_enabled() -> bool;

    /// Interpolated channels that, when `<= 0` at a block, prove its combined
    /// final density is not positive. Cell corners alone are insufficient for
    /// Vanilla's repeated-addition interpolation.
    /// Derived by the transpiler from the final-density tree; `None` when no
    /// such proof exists.
    fn final_density_nonpositive_channels() -> Option<&'static [usize]>;

    /// Compute blended noise for an entire column of Y values.
    ///
    /// Called by `NoiseChunk::fill_slice` before iterating over Y corners.
    /// Dimensions that use `BlendedNoise` (e.g. overworld) should override this
    /// to SIMD-batch the blended noise computation.
    ///
    /// Default: no-op (fills `out` with zeros).
    fn compute_noise_column(&self, _x: i32, _block_ys: &[i32], _z: i32, out: &mut [f32]) {
        out.fill(0.0);
    }

    /// Evaluate the inner functions of all `Interpolated` markers at a cell corner.
    ///
    /// `out` must have length [`interpolated_count()`]. Each element receives
    /// the value of one `Interpolated` marker's inner function at `(x, y, z)`.
    /// `blended_noise_value` is the precomputed blended noise for this Y level.
    fn fill_cell_corner_densities(
        &self,
        cache: &mut Self::ColumnCache,
        x: i32,
        y: i32,
        z: i32,
        blended_noise_value: f32,
        out: &mut [f32],
    );

    /// Evaluate a batch of Y corners at the same X/Z position.
    ///
    /// The generated dimension implementations use the best SIMD width for
    /// the target. The default keeps the same lane-major output layout while
    /// providing a scalar fallback for dimensions without generated SIMD code.
    fn fill_cell_corner_densities_y_simd<const N: usize>(
        &self,
        cache: &mut Self::ColumnCache,
        x: i32,
        ys: [i32; N],
        z: i32,
        blended_noise_values: [f32; N],
        out: &mut [f32],
    ) {
        let count = Self::interpolated_count();
        for lane in 0..N {
            self.fill_cell_corner_densities(
                cache,
                x,
                ys[lane],
                z,
                blended_noise_values[lane],
                &mut out[lane * count..(lane + 1) * count],
            );
        }
    }

    /// Optional tiered channel-dependency gates enabling lazy evaluation of
    /// conditionally-used noise channels and air-culled sky corners.
    #[must_use]
    fn channel_dependency_gates() -> Option<ChannelDependencyGates> {
        None
    }

    /// Computes channel-0's pre-blended sloped-cheese base density across `block_ys`
    /// without evaluating any 3D noise. Returns `false` if unsupported.
    fn fill_sloped_cheese_base_column(
        &self,
        _cache: &Self::ColumnCache,
        _block_ys: &[i32],
        _out: &mut [f32],
    ) -> bool {
        false
    }

    /// Evaluate the subset of `Interpolated` marker channels selected by `CHANNEL_MASK`.
    ///
    /// Channels whose bit is `0` in `CHANNEL_MASK` are left untouched in `out`.
    fn fill_cell_corner_densities_masked<const CHANNEL_MASK: u16>(
        &self,
        cache: &mut Self::ColumnCache,
        x: i32,
        y: i32,
        z: i32,
        blended_noise_value: f32,
        out: &mut [f32],
    ) {
        self.fill_cell_corner_densities(cache, x, y, z, blended_noise_value, out);
    }

    /// SIMD form of [`Self::fill_cell_corner_densities_masked`].
    fn fill_cell_corner_densities_masked_y_simd<const N: usize, const CHANNEL_MASK: u16>(
        &self,
        cache: &mut Self::ColumnCache,
        x: i32,
        ys: [i32; N],
        z: i32,
        blended_noise_values: [f32; N],
        out: &mut [f32],
    ) {
        self.fill_cell_corner_densities_y_simd(cache, x, ys, z, blended_noise_values, out);
    }

    /// Combine trilinearly interpolated values for `final_density`.
    fn combine_interpolated(
        &self,
        cache: &mut Self::ColumnCache,
        interpolated: &[f32],
        x: i32,
        y: i32,
        z: i32,
    ) -> f32;

    /// Combine trilinearly interpolated values for `vein_toggle`.
    fn combine_vein_toggle(
        &self,
        cache: &mut Self::ColumnCache,
        interpolated: &[f32],
        x: i32,
        y: i32,
        z: i32,
    ) -> f32;

    /// Combine trilinearly interpolated values for `vein_ridged`.
    fn combine_vein_ridged(
        &self,
        cache: &mut Self::ColumnCache,
        interpolated: &[f32],
        x: i32,
        y: i32,
        z: i32,
    ) -> f32;

    // ── Surface rules ───────────────────────────────────────────────────────

    /// Noise IDs referenced by this dimension's surface rule `NoiseThreshold`
    /// conditions. Used to construct the `SurfaceSystem`'s condition noises.
    fn surface_noise_ids() -> &'static [&'static str];

    /// Random IDs referenced by this dimension's surface rule `VerticalGradient`
    /// conditions. Used to construct reusable positional random factories.
    fn surface_gradient_ids() -> &'static [&'static str];

    /// Block states returned by this dimension's generated surface rules.
    fn surface_rule_block_states() -> &'static [BlockStateId];

    /// Whether the generated surface rule reads biome-dependent context.
    fn surface_rule_uses_biome() -> bool;

    /// Distinct `biome_is` sets the generated surface rule tests, as biome
    /// registry ids. Together with a biome's temperature parameters these are
    /// everything the rule can observe about a biome.
    fn surface_rule_biome_sets() -> &'static [Box<[u16]>];

    /// The surface rule reduced to what is decidable from Y and biome below the
    /// preliminary surface.
    fn surface_rule_below_preliminary_surface() -> &'static PartialSurfaceRule;

    /// Whether the generated surface rule reads preliminary surface level.
    fn surface_rule_uses_preliminary_surface() -> bool;

    /// Whether the generated surface rule reads surface secondary noise.
    fn surface_rule_uses_surface_secondary() -> bool;

    /// Whether the generated surface rule reads steep-column context.
    fn surface_rule_uses_steep() -> bool;

    /// Apply the transpiled surface rule at the given context position.
    fn try_apply_surface_rule(ctx: &mut SurfaceRuleContext<'_>) -> Option<BlockStateId>;

    /// Number of ore-vein nodes in this dimension's material rule.
    fn material_ore_vein_count() -> usize;

    /// Height of the active Y prefix, starting at [`NoiseSettings::MIN_Y`].
    /// Keep it within `HEIGHT`; every omitted ore density must be `<= 0.0`.
    #[must_use]
    fn material_ore_vein_height() -> usize {
        Self::Settings::HEIGHT as usize
    }

    /// Evaluates each ore-vein node for one block and packs non-empty decisions
    /// as 2-bit [`OreVeinMaterial`] codes (`rule * 2` bit offset).
    fn eval_material_ore_vein_decisions(
        &self,
        cache: &mut Self::ColumnCache,
        ore_veinifier: &OreVeinifier,
        interpolated: &[f32],
        x: i32,
        y: i32,
        z: i32,
    ) -> u32;

    /// Resolves a selected material to the rule's configured block state.
    fn material_ore_vein_state(rule: usize, material: OreVeinMaterial) -> BlockStateId;
}
