//! Fluid registry for Minecraft fluids.

use rustc_hash::FxHashMap;

use steel_utils::Identifier;

use crate::{
    RegistryTags, TagQuery, TaggedRegistryExt, vanilla_fluid_tags::FluidTag, vanilla_fluids,
};

/// A fluid type definition (e.g., water, lava, empty).
#[derive(Debug)]
pub struct Fluid {
    /// The identifier for this fluid (e.g., "minecraft:water").
    pub key: Identifier,
    /// Whether this fluid is empty (air).
    pub is_empty: bool,
    /// Whether this fluid receives random ticks.
    pub is_randomly_ticking: bool,
    /// The block this fluid places.
    pub block: Identifier,
    /// Tick delay for fluid updates.
    pub tick_delay: u32,
    /// Explosion resistance.
    pub explosion_resistance: f32,
    /// Factor kept each tick of the velocity of entities moving through this fluid.
    pub drag: f32,
    /// Factor kept each tick of the fall distance of entities touching this fluid.
    pub fall_distance_multiplier: f32,
}

impl Fluid {
    /// Returns `true` if this fluid is tagged with the given tag.
    #[must_use]
    pub fn has_tag(&'static self, tag: &(impl TagQuery<Self> + ?Sized)) -> bool {
        REGISTRY.fluids.is_in_tag(self, tag)
    }
}

pub type FluidRef = &'static Fluid;

/// A fluid state instance.
///
/// Registered block states cache this value in their immutable state metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FluidState {
    /// The fluid type (water, lava, empty).
    pub fluid_id: FluidRef,
    /// The fluid amount, up to [`Self::AMOUNT_FULL`].
    pub amount: u8,
    source: bool,
}

impl FluidState {
    /// The amount held by source and falling fluids.
    pub const AMOUNT_FULL: u8 = 8;

    /// The empty fluid state.
    pub const EMPTY: Self = Self {
        fluid_id: &vanilla_fluids::EMPTY,
        amount: 0,
        source: false,
    };

    /// Creates a source fluid state.
    #[must_use]
    pub const fn source(fluid: FluidRef) -> Self {
        Self::new(fluid, Self::AMOUNT_FULL, true)
    }

    /// Creates a flowing fluid state. A full flowing fluid is falling.
    #[must_use]
    pub const fn flowing(fluid: FluidRef, amount: u8) -> Self {
        Self::new(fluid, amount, false)
    }

    /// Creates a fluid state from its vanilla `level` and `source` properties.
    #[must_use]
    pub const fn new(fluid: FluidRef, amount: u8, source: bool) -> Self {
        Self {
            fluid_id: fluid,
            amount,
            source,
        }
    }

    /// Returns true if this is the empty fluid.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.fluid_id.is_empty || self.amount == 0
    }

    #[must_use]
    pub const fn is_source(&self) -> bool {
        self.source
    }

    /// Returns whether this is a source state of `fluid`.
    #[must_use]
    #[expect(
        clippy::missing_const_for_fn,
        reason = "false positive: `Fluid`'s `PartialEq` is not const"
    )]
    pub fn is_source_of_type(&self, fluid: FluidRef) -> bool {
        self.source && self.fluid_id == fluid
    }

    /// Returns whether this is a full flowing state, fed from above.
    #[must_use]
    pub const fn is_falling(&self) -> bool {
        !self.source && self.is_full()
    }

    /// Returns true if this fluid has vanilla's full amount (`8`).
    ///
    /// A falling fluid is full without being a source.
    #[must_use]
    pub const fn is_full(&self) -> bool {
        self.amount == Self::AMOUNT_FULL
    }

    /// Returns whether this fluid receives random ticks.
    #[must_use]
    pub const fn is_randomly_ticking(&self) -> bool {
        self.fluid_id.is_randomly_ticking
    }

    /// Returns the fluid's own height (0.0 to ~0.89).
    #[must_use]
    pub fn own_height(&self) -> f32 {
        if self.is_empty() {
            0.0
        } else {
            f32::from(self.amount) / 9.0
        }
    }

    /// Decodes a fluid state from a liquid block's LEVEL property (0-15).
    ///
    /// Level 0 is a source, 1-7 count down from amount 7, and 8-15 are all falling.
    #[must_use]
    pub const fn from_block_level(fluid: FluidRef, level: u8) -> Self {
        match level {
            0 => Self::source(fluid),
            1..Self::AMOUNT_FULL => Self::flowing(fluid, Self::AMOUNT_FULL - level),
            _ => Self::flowing(fluid, Self::AMOUNT_FULL),
        }
    }

    /// Encodes this fluid state to a liquid block's LEVEL property (0-15).
    #[must_use]
    pub const fn to_block_level(self) -> u8 {
        if self.is_source() {
            0
        } else if self.is_falling() {
            Self::AMOUNT_FULL
        } else {
            Self::AMOUNT_FULL - self.amount
        }
    }
}

/// Registry for all fluids.
pub struct FluidRegistry {
    fluids_by_id: Vec<FluidRef>,
    fluids_by_key: FxHashMap<Identifier, usize>,
    tags: RegistryTags,
    allows_registering: bool,
}

impl Default for FluidRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl FluidRegistry {
    /// Creates a new, empty fluid registry.
    #[must_use]
    pub fn new() -> Self {
        Self {
            fluids_by_id: Vec::new(),
            fluids_by_key: FxHashMap::default(),
            tags: RegistryTags::default(),
            allows_registering: true,
        }
    }

    /// Registers a fluid and returns its ID.
    pub fn register(&mut self, fluid: FluidRef) -> usize {
        assert!(
            self.allows_registering,
            "Cannot register fluids after the registry has been frozen"
        );

        let id = self.fluids_by_id.len();
        self.fluids_by_key.insert(fluid.key.clone(), id);
        self.fluids_by_id.push(fluid);
        id
    }

    /// Iterates over all fluids with their IDs.
    pub fn iter(&self) -> impl Iterator<Item = (usize, FluidRef)> + '_ {
        self.fluids_by_id
            .iter()
            .enumerate()
            .map(|(id, &fluid)| (id, fluid))
    }
}

crate::impl_registry!(FluidRegistry, Fluid, fluids_by_id, fluids_by_key, fluids);
crate::impl_tagged_registry!(FluidRegistry, "fluid");

use crate::REGISTRY;

/// Returns true if the given `FluidRef` is water.
#[must_use]
pub fn is_water_fluid(fluid: FluidRef) -> bool {
    !fluid.is_empty && fluid.has_tag(FluidTag::WATER)
}

/// Returns true if the given `FluidRef` is lava.
#[must_use]
pub fn is_lava_fluid(fluid: FluidRef) -> bool {
    !fluid.is_empty && fluid.has_tag(FluidTag::LAVA)
}

/// Extension trait for `FluidState` type-checking methods.
pub trait FluidStateExt {
    /// Returns true if this fluid state contains water.
    fn is_water(&self) -> bool;
    /// Returns true if this fluid state contains lava.
    fn is_lava(&self) -> bool;
}

impl FluidStateExt for FluidState {
    fn is_water(&self) -> bool {
        is_water_fluid(self.fluid_id)
    }
    fn is_lava(&self) -> bool {
        is_lava_fluid(self.fluid_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_level_zero_is_a_source() {
        let water = FluidState::from_block_level(&vanilla_fluids::WATER, 0);

        assert_eq!(water, FluidState::source(&vanilla_fluids::WATER));
        assert!(!water.is_falling());
    }

    #[test]
    fn low_block_levels_count_down_from_seven() {
        for level in 1..=7 {
            let water = FluidState::from_block_level(&vanilla_fluids::WATER, level);

            assert_eq!(water.amount, 8 - level);
            assert!(!water.is_source());
            assert!(!water.is_falling());
            assert_eq!(water.to_block_level(), level);
        }
    }

    #[test]
    fn high_block_levels_clamp_to_the_falling_state() {
        for level in 8..=15 {
            let water = FluidState::from_block_level(&vanilla_fluids::WATER, level);

            assert!(water.is_full());
            assert!(water.is_falling());
            assert!(!water.is_source());
            assert_eq!(water.to_block_level(), 8);
        }
    }
}
