//! Surface rule context types used by both generated code and runtime.

use std::cell::Cell;

use steel_registry::blocks::block_state_ext::BlockStateExt as _;

use crate::{BlockStateId, surface_partial::PartialSurfaceOutcome};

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
    /// Surface secondary noise value for depth variation.
    pub surface_secondary: f64,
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
    /// Cached numeric biome ID at the current position, if already known.
    biome_id: Option<u16>,
    /// Lazy biome lookup for rules that need the biome at this Y position.
    biome_provider: Option<&'a mut dyn SurfaceBiomeProvider>,
    /// Reference to the surface system for noise lookups and band generation.
    pub system: &'a dyn SurfaceNoiseProvider,
    /// Lazily populated column cache for surface condition noise values.
    condition_noises: &'a SurfaceConditionNoiseCache<'a>,
    /// Pre-resolved block states returned by generated surface rules.
    block_states: &'a [BlockStateId],
    /// Results of material ore-vein rules at this exact block position.
    ore_vein_results: &'a [Option<BlockStateId>],
    /// Optional reusable mutable buffer for per-Y material ore-vein results.
    ore_vein_buf: Option<&'a mut [Option<BlockStateId>]>,
    /// Whether `ore_vein_buf` holds active results for the current Y block.
    ore_vein_buf_active: bool,
    /// Lazily computed temperature condition value.
    cold_enough_to_snow: Option<bool>,
    /// Optional per-biome bitmask of `surface_rule_biome_sets` memberships.
    biome_set_masks: &'a [u64],
    /// Cached bitmask for the current block's biome ID.
    biome_set_mask: Option<u64>,
    /// Optional column slice for lazy bounded `stone_depth_below_le` checks.
    /// When empty, `stone_depth_below` is used directly.
    column_blocks: &'a [BlockStateId],
    /// Minimum Y corresponding to `column_blocks[0]`.
    column_min_y: i32,
    /// Dimension default solid block (skipped without block-config lookup during ceiling scan).
    column_default_block: BlockStateId,
    /// Whether `column_default_block` is known solid (non-air, non-liquid).
    column_default_is_solid: bool,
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
        surface_secondary: f64,
        min_surface_level: i32,
        steep: bool,
        block_y: i32,
        stone_depth_above: i32,
        stone_depth_below: i32,
        water_height: i32,
        biome_id: Option<u16>,
        biome_provider: Option<&'a mut dyn SurfaceBiomeProvider>,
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
            biome_provider,
            system,
            condition_noises,
            block_states,
            ore_vein_results: &[],
            ore_vein_buf: None,
            ore_vein_buf_active: false,
            cold_enough_to_snow: None,
            biome_set_masks: &[],
            biome_set_mask: None,
            column_blocks: &[],
            column_min_y: 0,
            column_default_block: BlockStateId(0),
            column_default_is_solid: false,
        }
    }

    /// Attaches precomputed per-biome bitmasks for `surface_rule_biome_sets`.
    #[inline]
    #[must_use]
    pub fn with_biome_set_masks(mut self, masks: &'a [u64]) -> Self {
        self.biome_set_masks = masks;
        self.biome_set_mask = self
            .biome_id
            .and_then(|id| masks.get(usize::from(id)).copied());
        self
    }

    /// Attaches a column slice so ceiling `stone_depth_below_le` checks scan lazily and boundedly.
    #[inline]
    #[must_use]
    pub const fn with_column_blocks(
        mut self,
        column_blocks: &'a [BlockStateId],
        column_min_y: i32,
        column_default_block: BlockStateId,
        column_default_is_solid: bool,
    ) -> Self {
        self.column_blocks = column_blocks;
        self.column_min_y = column_min_y;
        self.column_default_block = column_default_block;
        self.column_default_is_solid = column_default_is_solid;
        self
    }

    /// Attaches a reusable mutable buffer for per-Y material ore-vein results.
    #[inline]
    #[must_use]
    pub const fn with_ore_vein_buf(mut self, buf: &'a mut [Option<BlockStateId>]) -> Self {
        self.ore_vein_buf = Some(buf);
        self.ore_vein_buf_active = false;
        self
    }

    /// Clears and activates the reusable ore-vein buffer for the current block position.
    #[inline]
    pub fn prepare_ore_vein_buf(&mut self) -> &mut [Option<BlockStateId>] {
        self.ore_vein_buf_active = true;
        if let Some(buf) = self.ore_vein_buf.as_deref_mut() {
            buf.fill(None);
            buf
        } else {
            &mut []
        }
    }

    /// Updates per-Y fields in place so one context can be reused across an entire column.
    #[inline]
    pub const fn set_block(
        &mut self,
        block_y: i32,
        stone_depth_above: i32,
        water_height: i32,
        biome_id: Option<u16>,
        biome_set_mask: Option<u64>,
    ) {
        self.block_y = block_y;
        self.stone_depth_above = stone_depth_above;
        self.water_height = water_height;
        self.biome_id = biome_id;
        self.biome_set_mask = biome_set_mask;
        self.ore_vein_buf_active = false;
        self.cold_enough_to_snow = None;
    }

    /// Resolves and caches the biome-set bitmask for the current block position.
    #[inline]
    #[must_use]
    pub fn biome_set_mask(&mut self) -> Option<u64> {
        if self.biome_set_mask.is_some() {
            return self.biome_set_mask;
        }
        if self.biome_set_masks.is_empty() {
            return None;
        }
        let id = self.biome_id()?;
        let mask = self.biome_set_masks.get(usize::from(id)).copied()?;
        self.biome_set_mask = Some(mask);
        Some(mask)
    }

    /// Resolves the below-preliminary-surface shortcut through the attached biome provider.
    #[inline]
    #[must_use]
    pub fn below_preliminary_outcome(&mut self, block_y: i32) -> PartialSurfaceOutcome {
        self.biome_provider
            .as_mut()
            .map_or(PartialSurfaceOutcome::Evaluate, |provider| {
                provider.below_preliminary_outcome(block_y)
            })
    }

    /// Returns whether `stone_depth_below <= limit`.
    ///
    /// When column blocks are attached, scans at most `limit` blocks downward instead of
    /// scanning to `min_y` on every solid block.
    #[inline]
    #[must_use]
    pub fn stone_depth_below_le(&self, limit: i32) -> bool {
        if self.column_blocks.is_empty() {
            return self.stone_depth_below <= limit;
        }
        if limit <= 0 {
            return false;
        }
        let rel_y = self.block_y - self.column_min_y;
        if rel_y < limit {
            return true;
        }
        let default_block = self.column_default_block;
        let skip_default = self.column_default_is_solid;
        for step in 1..=limit {
            let state = self.column_blocks[(rel_y - step) as usize];
            if (!skip_default || state != default_block)
                && (state.is_air() || state.get_block().config.liquid)
            {
                return true;
            }
        }
        false
    }

    /// Supplies the already-evaluated ore-vein nodes for this material-rule evaluation.
    #[must_use]
    pub const fn with_ore_vein_results(mut self, results: &'a [Option<BlockStateId>]) -> Self {
        self.ore_vein_results = results;
        self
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

    /// Returns the result of an ore-vein node, if that node matched.
    #[inline]
    #[must_use]
    pub fn ore_vein_result(&self, ore_vein_index: usize) -> Option<BlockStateId> {
        let slice: &[Option<BlockStateId>] = if self.ore_vein_buf_active {
            self.ore_vein_buf.as_deref().unwrap_or(&[])
        } else {
            self.ore_vein_results
        };
        slice.get(ore_vein_index).copied().flatten()
    }

    /// Returns a biome ID already supplied by the caller.
    #[must_use]
    pub const fn known_biome_id(&self) -> Option<u16> {
        self.biome_id
    }

    /// Returns the current biome ID if this context was built with one.
    #[must_use]
    pub fn biome_id(&mut self) -> Option<u16> {
        if self.biome_id.is_some() {
            return self.biome_id;
        }

        let provider = self.biome_provider.as_mut()?;
        let biome_id = provider.biome_id(self.block_y);
        self.biome_id = Some(biome_id);
        Some(biome_id)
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

/// Supplies vanilla-fuzzed biome IDs to generated surface rules on demand.
pub trait SurfaceBiomeProvider {
    /// Returns the biome ID for the given block Y in the current X/Z column.
    fn biome_id(&mut self, block_y: i32) -> u16;

    /// Optional below-preliminary-surface shortcut for this column at `block_y`.
    fn below_preliminary_outcome(&mut self, _block_y: i32) -> PartialSurfaceOutcome {
        PartialSurfaceOutcome::Evaluate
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
