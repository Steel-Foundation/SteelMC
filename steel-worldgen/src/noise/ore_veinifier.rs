//! Ore vein generation during terrain fill.
//!
//! Matches vanilla's `OreVeinifier`. Evaluates the three vein density functions
//! (`vein_toggle`, `vein_ridged`, `vein_gap`) per solid block to decide whether
//! to replace stone with copper/iron ore, raw ore blocks, or filler (granite/tuff).

use steel_math::map_clamped;
use steel_registry::{REGISTRY, vanilla_blocks};
use steel_utils::BlockStateId;
use steel_utils::random::name_hash::NameHash;
use steel_utils::random::{PositionalRandom, Random, RandomSplitter};
use steel_worldgen::density::{ColumnCache, DimensionNoises};

/// Veininess magnitude must exceed this (after edge roundoff) to place any vein block.
const VEININESS_THRESHOLD: f32 = 0.4;
/// Within this many blocks of the vein type's Y boundary, the threshold tightens.
const EDGE_ROUNDOFF_BEGIN: f32 = 20.0;
/// Maximum tightening applied at the very edge of the Y range.
const MAX_EDGE_ROUNDOFF: f32 = -0.2;
/// Probability of NOT skipping a vein block (nextFloat must be <= this).
const VEIN_SOLIDNESS: f32 = 0.7;
/// Minimum richness (at veininess = 0.4).
const MIN_RICHNESS: f32 = 0.1;
/// Maximum richness (at veininess >= 0.6).
const MAX_RICHNESS: f32 = 0.3;
/// Probability of placing a raw ore block instead of ore.
const CHANCE_OF_RAW_ORE_BLOCK: f32 = 0.02;
/// Vein gap noise must be above this to place ore (otherwise filler).
const SKIP_ORE_IF_GAP_BELOW: f32 = -0.3;

/// A vein type with its Y range and block variants.
struct VeinType {
    ore: BlockStateId,
    raw_ore_block: BlockStateId,
    filler: BlockStateId,
    min_y: i32,
    max_y: i32,
}

/// A successful material ore rule's choice within its three block states.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum OreVeinMaterial {
    /// Regular ore.
    Ore = 0,
    /// Raw ore block.
    RawOre = 1,
    /// The vein's bulk filler.
    Filler = 2,
}

impl OreVeinMaterial {
    /// Encodes this choice as a non-zero 2-bit code (`1..=3`).
    #[inline]
    #[must_use]
    pub const fn to_bits(self) -> u32 {
        self as u32 + 1
    }

    /// Decodes a 2-bit code (`0` = none, `1` = ore, `2` = raw ore, `3` = filler).
    #[inline]
    #[must_use]
    pub const fn from_bits(bits: u32) -> Option<Self> {
        match bits {
            1 => Some(Self::Ore),
            2 => Some(Self::RawOre),
            3 => Some(Self::Filler),
            _ => None,
        }
    }
}

/// Ore vein generator. Holds cached block state IDs and the positional random
/// splitter used for per-block randomness.
pub struct OreVeinifier {
    ore_splitter: RandomSplitter,
    copper: VeinType,
    iron: VeinType,
}

impl OreVeinifier {
    /// Create a new ore veinifier from the seed's positional splitter.
    ///
    /// The `splitter` should be the same one used to create `OverworldNoises`
    /// (i.e. from `Xoroshiro::from_seed(seed).next_positional()`).
    #[must_use]
    pub fn new(splitter: &RandomSplitter) -> Self {
        const ORE_HASH: NameHash = NameHash::new("minecraft:ore");
        let mut ore_rng = splitter.with_hash_of(&ORE_HASH);
        let ore_splitter = ore_rng.next_positional();

        let copper = VeinType {
            ore: REGISTRY
                .blocks
                .get_default_state_id(&vanilla_blocks::COPPER_ORE),
            raw_ore_block: REGISTRY
                .blocks
                .get_default_state_id(&vanilla_blocks::RAW_COPPER_BLOCK),
            filler: REGISTRY
                .blocks
                .get_default_state_id(&vanilla_blocks::GRANITE),
            min_y: 0,
            max_y: 50,
        };

        let iron = VeinType {
            ore: REGISTRY
                .blocks
                .get_default_state_id(&vanilla_blocks::DEEPSLATE_IRON_ORE),
            raw_ore_block: REGISTRY
                .blocks
                .get_default_state_id(&vanilla_blocks::RAW_IRON_BLOCK),
            filler: REGISTRY.blocks.get_default_state_id(&vanilla_blocks::TUFF),
            min_y: -60,
            max_y: -8,
        };

        Self {
            ore_splitter,
            copper,
            iron,
        }
    }

    /// Applies one `OreVeinRule` from the material-rule datapack.
    #[expect(
        clippy::too_many_arguments,
        reason = "matches the Vanilla ore-vein rule inputs"
    )]
    #[must_use]
    pub fn try_apply_material_rule<C>(
        &self,
        x: i32,
        y: i32,
        z: i32,
        density: f32,
        cache: &mut C,
        richness: impl FnOnce(&mut C) -> f32,
        filler_gap: impl FnOnce(&mut C) -> f32,
        raw_ore_chance: f32,
    ) -> Option<OreVeinMaterial> {
        if density <= 0.0 {
            return None;
        }

        let mut random = self.ore_splitter.at(x, y, z);
        if random.next_f32() > density {
            return None;
        }

        let richness = richness(cache);
        if random.next_f32() < richness && filler_gap(cache) < 0.0 {
            if random.next_f32() < raw_ore_chance {
                Some(OreVeinMaterial::RawOre)
            } else {
                Some(OreVeinMaterial::Ore)
            }
        } else {
            Some(OreVeinMaterial::Filler)
        }
    }

    /// Check if this solid block should be replaced with an ore vein block,
    /// using trilinearly interpolated vein density values.
    ///
    /// `interpolated` contains all interpolated channel values from the noise
    /// chunk. `combine_vein_toggle` and `combine_vein_ridged` extract the
    /// vein-specific channels and apply outer operations.
    ///
    /// `vein_gap` has no `Interpolated` marker so is evaluated directly.
    pub fn compute_interpolated<N: DimensionNoises>(
        &self,
        noises: &N,
        cache: &mut N::ColumnCache,
        interpolated: &[f32],
        world_x: i32,
        world_y: i32,
        world_z: i32,
    ) -> Option<BlockStateId> {
        let vein_toggle = if N::vein_interp_enabled() {
            noises.combine_vein_toggle(cache, interpolated, 0, world_y, 0)
        } else {
            cache.ensure(world_x, world_z, noises);
            noises.router_vein_toggle(cache, world_x, world_y, world_z)
        };

        // Select vein type based on sign of vein_toggle
        let vein_type = if vein_toggle > 0.0 {
            &self.copper
        } else {
            &self.iron
        };

        let veininess = vein_toggle.abs();

        // Check Y range
        let dist_from_top = vein_type.max_y - world_y;
        let dist_from_bottom = world_y - vein_type.min_y;
        if dist_from_bottom < 0 || dist_from_top < 0 {
            return None;
        }

        // Edge roundoff: tighten threshold near Y boundaries
        let dist_from_edge = dist_from_top.min(dist_from_bottom);
        let edge_roundoff = map_clamped(
            dist_from_edge as f32,
            0.0,
            EDGE_ROUNDOFF_BEGIN,
            MAX_EDGE_ROUNDOFF,
            0.0,
        );

        if veininess + edge_roundoff < VEININESS_THRESHOLD {
            return None;
        }

        // Per-block positional random
        let mut rng = self.ore_splitter.at(world_x, world_y, world_z);

        // Random solidness skip (30% chance to skip)
        if rng.next_f32() > VEIN_SOLIDNESS {
            return None;
        }

        // Ridged noise: uses interpolation if available
        let vein_ridged = if N::vein_interp_enabled() {
            noises.combine_vein_ridged(cache, interpolated, 0, world_y, 0)
        } else {
            cache.ensure(world_x, world_z, noises);
            noises.router_vein_ridged(cache, world_x, world_y, world_z)
        };
        if vein_ridged >= 0.0 {
            return None;
        }

        // Compute richness from veininess
        let richness = map_clamped(
            veininess,
            VEININESS_THRESHOLD,
            0.6,
            MIN_RICHNESS,
            MAX_RICHNESS,
        );

        if rng.next_f32() < richness {
            // vein_gap has no Interpolated marker — evaluate directly
            cache.ensure(world_x, world_z, noises);
            let vein_gap = noises.router_vein_gap(cache, world_x, world_y, world_z);
            if vein_gap > SKIP_ORE_IF_GAP_BELOW {
                // Place ore (2% chance of raw ore block)
                if rng.next_f32() < CHANCE_OF_RAW_ORE_BLOCK {
                    Some(vein_type.raw_ore_block)
                } else {
                    Some(vein_type.ore)
                }
            } else {
                // Below gap threshold: filler block
                Some(vein_type.filler)
            }
        } else {
            // Below richness threshold: filler block
            Some(vein_type.filler)
        }
    }
}

#[cfg(test)]
mod tests {
    use steel_registry::init_vanilla_registry;
    use steel_utils::random::{PositionalRandom, Random, xoroshiro::Xoroshiro};

    use super::{OreVeinMaterial, OreVeinifier};

    #[test]
    fn material_rules_sample_richness_and_gap_only_after_their_gates() {
        init_vanilla_registry();
        let splitter = Xoroshiro::from_seed(13579).next_positional();
        let veinifier = OreVeinifier::new(&splitter);
        let (x, y, z) = (12, 20, -34);
        let first = veinifier.ore_splitter.at(x, y, z).next_f32();
        for density in [0.0, first / 2.0] {
            assert_eq!(
                veinifier.try_apply_material_rule(
                    x,
                    y,
                    z,
                    density,
                    &mut (),
                    |()| panic!("density rejects before richness"),
                    |()| panic!("density rejects before gap"),
                    0.02,
                ),
                None,
            );
        }
        assert_eq!(
            veinifier.try_apply_material_rule(
                x,
                y,
                z,
                1.0,
                &mut (),
                |()| 0.0,
                |()| panic!("richness rejects before gap"),
                0.02,
            ),
            Some(OreVeinMaterial::Filler),
        );
    }
}
