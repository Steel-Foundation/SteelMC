//! share preliminary surface levels across chunks
//!
//! quart-aligned lookups agree on cached and raw paths, so neighbors can reuse them

use std::sync::atomic::{AtomicU64, Ordering};

use crate::density::{ColumnCache as _, DimensionNoises};
use crate::noise::aquifer::preliminary_surface_level;

/// 512 quarts per axis, enough for a 128-chunk span without slot collisions
const AXIS_BITS: u32 = 9;
const AXIS_MASK: i32 = (1 << AXIS_BITS) - 1;

/// Packed slot layout: `valid (1) | quart_x (24) | quart_z (24) | level (15)`.
const COORD_BITS: u32 = 24;
const LEVEL_BITS: u32 = 15;
const COORD_MASK: u64 = (1 << COORD_BITS) - 1;
const LEVEL_MASK: u64 = (1 << LEVEL_BITS) - 1;
const VALID: u64 = 1 << (u64::BITS - 1);
const COORD_MIN: i32 = -(1 << (COORD_BITS - 1));
const COORD_MAX: i32 = (1 << (COORD_BITS - 1)) - 1;
const LEVEL_MIN: i32 = -(1 << (LEVEL_BITS - 1));
const LEVEL_MAX: i32 = (1 << (LEVEL_BITS - 1)) - 1;

/// shared surface levels, one atomic word per entry
/// reads see a complete entry or miss; collisions just mean recomputing
pub struct PreliminarySurfaceStore {
    slots: Box<[AtomicU64]>,
}

impl Default for PreliminarySurfaceStore {
    fn default() -> Self {
        Self {
            slots: (0..1usize << (2 * AXIS_BITS))
                .map(|_| AtomicU64::new(0))
                .collect(),
        }
    }
}

impl PreliminarySurfaceStore {
    /// Preliminary surface level of the quart column containing block
    /// `(x, z)`, evaluated through `cache` on a miss.
    #[inline]
    pub fn level<N: DimensionNoises>(
        &self,
        noises: &N,
        cache: &mut N::ColumnCache,
        x: i32,
        z: i32,
    ) -> i32 {
        let quart_x = x >> 2;
        let quart_z = z >> 2;
        let Some(tag) = Self::tag(quart_x, quart_z) else {
            return preliminary_surface_level(noises, cache, x, z);
        };

        let slot =
            &self.slots[(((quart_x & AXIS_MASK) << AXIS_BITS) | (quart_z & AXIS_MASK)) as usize];

        let packed = slot.load(Ordering::Relaxed);
        if packed & !LEVEL_MASK == tag {
            return unpack_level(packed);
        }

        let level = preliminary_surface_level(noises, cache, x, z);
        if let Some(level_bits) = pack_level(level) {
            slot.store(tag | level_bits, Ordering::Relaxed);
        }

        level
    }

    /// Maximum preliminary surface level across the quart-aligned grid
    /// `[min_x..=max_x] × [min_z..=max_z]` (step 4), batching store misses
    /// in 4-wide SIMD via [`ColumnCache::preliminary_surface_levels_4`].
    pub fn max_level_in_rect<N: DimensionNoises>(
        &self,
        noises: &N,
        cache: &mut N::ColumnCache,
        min_x: i32,
        min_z: i32,
        max_x: i32,
        max_z: i32,
    ) -> i32 {
        let mut max_level = i32::MIN;
        let mut miss_x = [0_i32; 4];
        let mut miss_z = [0_i32; 4];
        let mut miss_tag = [0_u64; 4];
        let mut miss_slot = [0_usize; 4];
        let mut miss_len = 0_usize;

        let mut z = min_z;
        while z <= max_z {
            let quart_z = z >> 2;
            let mut x = min_x;
            while x <= max_x {
                let quart_x = x >> 2;
                let Some(tag) = Self::tag(quart_x, quart_z) else {
                    let level = cache.preliminary_surface_level(x, z, noises);
                    if level > max_level {
                        max_level = level;
                    }
                    x += 4;
                    continue;
                };

                let slot_idx =
                    (((quart_x & AXIS_MASK) << AXIS_BITS) | (quart_z & AXIS_MASK)) as usize;
                let packed = self.slots[slot_idx].load(Ordering::Relaxed);
                if packed & !LEVEL_MASK == tag {
                    let level = unpack_level(packed);
                    if level > max_level {
                        max_level = level;
                    }
                } else {
                    miss_x[miss_len] = x;
                    miss_z[miss_len] = z;
                    miss_tag[miss_len] = tag;
                    miss_slot[miss_len] = slot_idx;
                    miss_len += 1;
                    if miss_len == 4 {
                        let levels = cache.preliminary_surface_levels_4(miss_x, miss_z, noises);
                        for i in 0..4 {
                            let level = levels[i];
                            if let Some(level_bits) = pack_level(level) {
                                self.slots[miss_slot[i]]
                                    .store(miss_tag[i] | level_bits, Ordering::Relaxed);
                            }
                            if level > max_level {
                                max_level = level;
                            }
                        }
                        miss_len = 0;
                    }
                }
                x += 4;
            }
            z += 4;
        }

        for i in 0..miss_len {
            let level = cache.preliminary_surface_level(miss_x[i], miss_z[i], noises);
            if let Some(level_bits) = pack_level(level) {
                self.slots[miss_slot[i]].store(miss_tag[i] | level_bits, Ordering::Relaxed);
            }
            if level > max_level {
                max_level = level;
            }
        }

        max_level
    }

    /// Valid bit plus both coordinates, or `None` if a coordinate does not fit.
    #[inline]
    fn tag(quart_x: i32, quart_z: i32) -> Option<u64> {
        if !(COORD_MIN..=COORD_MAX).contains(&quart_x)
            || !(COORD_MIN..=COORD_MAX).contains(&quart_z)
        {
            return None;
        }

        Some(
            VALID
                | ((quart_x as u64 & COORD_MASK) << (COORD_BITS + LEVEL_BITS))
                | ((quart_z as u64 & COORD_MASK) << LEVEL_BITS),
        )
    }
}

/// pack the level if it fits
#[inline]
fn pack_level(level: i32) -> Option<u64> {
    (LEVEL_MIN..=LEVEL_MAX)
        .contains(&level)
        .then_some(level as u64 & LEVEL_MASK)
}

/// unpack the level, keeping its sign
#[inline]
const fn unpack_level(packed: u64) -> i32 {
    (((packed & LEVEL_MASK) as i32) << (i32::BITS - LEVEL_BITS)) >> (i32::BITS - LEVEL_BITS)
}

#[cfg(test)]
mod tests {
    use steel_utils::random::{Random, xoroshiro::Xoroshiro};

    use super::{
        AXIS_BITS, LEVEL_MAX, LEVEL_MIN, PreliminarySurfaceStore, pack_level, unpack_level,
    };
    use crate::density_functions::overworld::{OverworldColumnCache, OverworldNoises};
    use crate::noise::aquifer::preliminary_surface_level;
    use crate::noise_parameters::get_noise_parameters;

    #[test]
    fn packed_levels_round_trip_through_colliding_slots() {
        let seed = 1;
        let splitter = Xoroshiro::from_seed(seed).next_positional();
        let noises = OverworldNoises::create(seed, &splitter, &get_noise_parameters());
        let store = PreliminarySurfaceStore::default();
        let mut cache = OverworldColumnCache::default();

        // Same slot, `1 << AXIS_BITS` quarts apart on each axis.
        let wrap = 4 << AXIS_BITS;
        let mut columns = vec![(0, 0), (wrap, 0), (0, -wrap), (-wrap, wrap)];
        // Negative and unaligned block coordinates.
        for x in (-3_000..3_000).step_by(373) {
            for z in (-3_000..3_000).step_by(419) {
                columns.push((x, z));
            }
        }

        // second pass hits unless another column took the slot
        for _ in 0..2 {
            for &(x, z) in &columns {
                let expected = preliminary_surface_level(&noises, &mut cache, x, z);
                assert_eq!(
                    store.level(&noises, &mut cache, x, z),
                    expected,
                    "column ({x}, {z})"
                );
            }
        }
    }

    #[test]
    fn levels_keep_sign_and_reject_out_of_range() {
        for level in [LEVEL_MIN, -64, -1, 0, 63, 320, LEVEL_MAX] {
            let packed = pack_level(level).expect("in range");
            assert_eq!(unpack_level(packed), level);
        }
        assert_eq!(pack_level(LEVEL_MIN - 1), None);
        assert_eq!(pack_level(LEVEL_MAX + 1), None);
    }

    #[test]
    fn simd_preliminary_surface_and_ensure_biomes_match_full_ensure() {
        use crate::density::DimensionNoises;

        let seed = 424_242;
        let splitter = Xoroshiro::from_seed(seed).next_positional();
        let noises = OverworldNoises::create(seed, &splitter, &get_noise_parameters());
        let mut full_cache = OverworldColumnCache::default();
        let mut fast_cache = OverworldColumnCache::default();
        let store = PreliminarySurfaceStore::default();

        // Check batched SIMD preliminary surface levels against full ensure() + router.
        let min_x = -64;
        let max_x = 64;
        let min_z = -48;
        let max_z = 48;
        let mut expected_max = i32::MIN;
        for qx in (min_x >> 2)..=(max_x >> 2) {
            for qz in (min_z >> 2)..=(max_z >> 2) {
                let x = qx << 2;
                let z = qz << 2;
                full_cache.ensure(x, z, &noises);
                let expected = noises
                    .router_preliminary_surface_level(&mut full_cache, x, 0, z)
                    .floor() as i32;
                assert_eq!(
                    fast_cache.preliminary_surface_level(x, z, &noises),
                    expected,
                    "scalar preliminary_surface_level mismatch at ({x}, {z})"
                );
                expected_max = expected_max.max(expected);
            }
        }
        assert_eq!(
            store.max_level_in_rect(&noises, &mut fast_cache, min_x, min_z, max_x, max_z),
            expected_max
        );

        // Check ensure_biomes matches full ensure across climate channels (including grid/miss).
        for &(x, z) in &[(-128, -64), (0, 0), (12, 28), (1000, -777)] {
            full_cache.ensure(x, z, &noises);
            fast_cache.ensure_biomes(x, z, &noises);
            assert_eq!(
                noises.router_temperature(&mut fast_cache, x, 0, z),
                noises.router_temperature(&mut full_cache, x, 0, z),
            );
            assert_eq!(
                noises.router_vegetation(&mut fast_cache, x, 0, z),
                noises.router_vegetation(&mut full_cache, x, 0, z),
            );
            assert_eq!(
                noises.router_continentalness(&mut fast_cache, x, 0, z),
                noises.router_continentalness(&mut full_cache, x, 0, z),
            );
            assert_eq!(
                noises.router_erosion(&mut fast_cache, x, 0, z),
                noises.router_erosion(&mut full_cache, x, 0, z),
            );
            assert_eq!(
                noises.router_ridges(&mut fast_cache, x, 0, z),
                noises.router_ridges(&mut full_cache, x, 0, z),
            );
        }
    }
}
