//! Surface rule context types used by both generated code and runtime.

use std::cell::Cell;

use crate::BlockStateId;
use crate::noise::OreVeinMaterial;

/// Context data passed to transpiled surface rule functions.
///
/// This is a flat struct holding all the values a surface rule condition might need.
/// The `SurfaceContext` in steel-core populates this and passes it to the generated
/// `try_apply_surface_rule()` function.
pub struct SurfaceRuleContext<'a> {
    /// World X coordinate.
    pub block_x: i32,
    /// World Z coordinate.
    pub block_z: i32,
    /// Noise-based surface layer thickness (typically 3-6 blocks).
    pub surface_depth: i32,
    /// Lazily populated column cache for surface secondary noise (`NaN` = uninitialized).
    surface_secondary: &'a Cell<f64>,
    /// Minimum surface level from preliminary surface interpolation.
    pub min_surface_level: i32,
    /// Whether this column has a steep slope.
    pub steep: bool,
    /// World Y coordinate.
    pub block_y: i32,
    /// How many solid blocks above the current position.
    pub stone_depth_above: i32,
    /// How many solid blocks below until the next cavity.
    pub stone_depth_below: i32,
    /// Y of water surface above this block, or `i32::MIN` if no water.
    pub water_height: i32,
    /// Numeric biome ID at the current position, if the dimension's rule reads it.
    biome_id: Option<u16>,
    /// Reference to the surface system for noise lookups and band generation.
    pub system: &'a dyn SurfaceNoiseProvider,
    /// Lazily populated column cache for surface condition noise values.
    condition_noises: &'a SurfaceConditionNoiseCache<'a>,
    /// Pre-resolved block states returned by generated surface rules.
    block_states: &'a [BlockStateId],
    /// Packed 2-bit material ore-vein decisions at this exact block position.
    ore_vein_decisions: u32,
    /// Lazily computed temperature condition value.
    cold_enough_to_snow: Option<bool>,
    /// Which of the dimension's `surface_rule_biome_sets` contain the current biome.
    biome_set_mask: Option<u64>,
}

impl<'a> SurfaceRuleContext<'a> {
    /// Creates a surface rule context for one block position.
    #[expect(
        clippy::too_many_arguments,
        reason = "surface rule context mirrors vanilla's flat condition input"
    )]
    pub fn new(
        block_x: i32,
        block_z: i32,
        surface_depth: i32,
        surface_secondary: &'a Cell<f64>,
        min_surface_level: i32,
        steep: bool,
        block_y: i32,
        stone_depth_above: i32,
        stone_depth_below: i32,
        water_height: i32,
        biome_id: Option<u16>,
        system: &'a dyn SurfaceNoiseProvider,
        condition_noises: &'a SurfaceConditionNoiseCache<'a>,
        block_states: &'a [BlockStateId],
    ) -> Self {
        Self {
            block_x,
            block_z,
            surface_depth,
            surface_secondary,
            min_surface_level,
            steep,
            block_y,
            stone_depth_above,
            stone_depth_below,
            water_height,
            biome_id,
            system,
            condition_noises,
            block_states,
            ore_vein_decisions: 0,
            cold_enough_to_snow: None,
            biome_set_mask: None,
        }
    }

    /// Supplies the precomputed `surface_rule_biome_sets` memberships of the current biome.
    #[inline]
    #[must_use]
    pub const fn with_biome_set_mask(mut self, mask: Option<u64>) -> Self {
        self.biome_set_mask = mask;
        self
    }

    /// Returns the biome-set memberships, if the caller supplied them.
    #[inline]
    #[must_use]
    pub const fn biome_set_mask(&self) -> Option<u64> {
        self.biome_set_mask
    }

    /// Supplies the already-evaluated packed ore-vein decisions for this material-rule evaluation.
    #[inline]
    #[must_use]
    pub const fn with_ore_vein_decisions(mut self, decisions: u32) -> Self {
        self.ore_vein_decisions = decisions;
        self
    }

    /// Returns the lazily cached surface secondary noise value for this column.
    #[inline]
    #[must_use]
    pub fn surface_secondary(&self) -> f64 {
        let value = self.surface_secondary.get();
        if !value.is_nan() {
            return value;
        }
        let computed = self.system.surface_secondary(self.block_x, self.block_z);
        self.surface_secondary.set(computed);
        computed
    }

    /// Returns a column-cached surface condition noise value.
    #[must_use]
    pub fn condition_noise(&self, noise_index: usize) -> f64 {
        self.condition_noises
            .get(noise_index, self.system, self.block_x, self.block_z)
    }

    /// Returns an uncached surface condition noise value sampled at this block.
    #[must_use]
    pub fn condition_noise_3d(&self, noise_index: usize) -> f64 {
        self.system
            .condition_noise_3d(noise_index, self.block_x, self.block_y, self.block_z)
    }

    /// Returns a pre-resolved block state emitted by the generated surface rule.
    #[must_use]
    pub const fn block_state(&self, block_state_index: usize) -> BlockStateId {
        self.block_states[block_state_index]
    }

    /// Returns the decision of an ore-vein node, if that node matched.
    #[inline]
    #[must_use]
    pub const fn ore_vein_decision(&self, ore_vein_index: usize) -> Option<OreVeinMaterial> {
        let shift = ore_vein_index * 2;
        if shift >= u32::BITS as usize {
            return None;
        }
        OreVeinMaterial::from_bits((self.ore_vein_decisions >> shift) & 0b11)
    }

    /// Returns the current biome ID if this context was built with one.
    #[must_use]
    pub const fn biome_id(&self) -> Option<u16> {
        self.biome_id
    }

    /// Evaluates a vertical gradient condition, short-circuiting outside the
    /// gradient band before dispatching to the provider's positional random.
    #[inline]
    #[must_use]
    pub fn vertical_gradient(
        &self,
        gradient_index: usize,
        true_at_and_below: i32,
        false_at_and_above: i32,
    ) -> bool {
        if self.block_y <= true_at_and_below {
            return true;
        }
        if self.block_y >= false_at_and_above {
            return false;
        }
        self.system.vertical_gradient(
            gradient_index,
            self.block_x,
            self.block_y,
            self.block_z,
            true_at_and_below,
            false_at_and_above,
        )
    }

    /// Lazily evaluates the vanilla temperature surface condition.
    #[must_use]
    pub fn cold_enough_to_snow(&mut self) -> bool {
        if let Some(value) = self.cold_enough_to_snow {
            return value;
        }

        let Some(biome_id) = self.biome_id() else {
            return false;
        };

        let value =
            self.system
                .cold_enough_to_snow(biome_id, self.block_x, self.block_y, self.block_z);
        self.cold_enough_to_snow = Some(value);
        value
    }
}

/// Lazily caches x/z-only surface condition noise values for one column.
pub struct SurfaceConditionNoiseCache<'a> {
    values: &'a [Cell<f64>],
    initialized: &'a [Cell<bool>],
}

impl<'a> SurfaceConditionNoiseCache<'a> {
    /// Creates a cache backed by caller-owned reusable storage.
    #[must_use]
    pub fn new(values: &'a [Cell<f64>], initialized: &'a [Cell<bool>]) -> Self {
        debug_assert_eq!(values.len(), initialized.len());
        Self {
            values,
            initialized,
        }
    }

    /// Clears populated markers before reusing the cache for another column.
    pub fn reset(&self) {
        for initialized in self.initialized {
            initialized.set(false);
        }
    }

    /// Returns a cached noise value, computing it if this column has not used it yet.
    #[must_use]
    pub fn get(
        &self,
        noise_index: usize,
        system: &(impl SurfaceNoiseProvider + ?Sized),
        x: i32,
        z: i32,
    ) -> f64 {
        if self.initialized[noise_index].get() {
            return self.values[noise_index].get();
        }

        let value = system.condition_noise(noise_index, x, z);
        self.values[noise_index].set(value);
        self.initialized[noise_index].set(true);
        value
    }
}

/// Trait for providing noise values and clay band data to surface rules.
///
/// Implemented by `SurfaceSystem` in steel-core. The transpiled code calls these
/// methods through the `SurfaceRuleContext.system` field.
pub trait SurfaceNoiseProvider {
    /// Sample the surface secondary noise at (x, z).
    fn surface_secondary(&self, x: i32, z: i32) -> f64;

    /// Sample a surface condition noise at (x, z). The noise is identified by
    /// its index in the dimension's `surface_noise_ids()` list.
    fn condition_noise(&self, noise_index: usize, x: i32, z: i32) -> f64;

    /// Sample a surface condition noise at (x, y, z). The noise is identified by
    /// its index in the dimension's `surface_noise_ids()` list.
    fn condition_noise_3d(&self, noise_index: usize, x: i32, y: i32, z: i32) -> f64;

    /// Get the badlands clay band block at position (x, y, z).
    fn get_band(&self, x: i32, y: i32, z: i32) -> BlockStateId;

    /// Evaluates whether the biome temperature is cold enough for snow.
    fn cold_enough_to_snow(&self, biome_id: u16, block_x: i32, block_y: i32, block_z: i32) -> bool;

    /// Evaluate a vertical gradient condition using positional random.
    ///
    /// Returns true if the random value at `(block_x, block_y, block_z)` falls
    /// within the gradient between `true_at_and_below` and `false_at_and_above`.
    fn vertical_gradient(
        &self,
        gradient_index: usize,
        block_x: i32,
        block_y: i32,
        block_z: i32,
        true_at_and_below: i32,
        false_at_and_above: i32,
    ) -> bool;
}
