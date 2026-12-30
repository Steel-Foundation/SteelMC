//! Per-chunk bitset marking which block positions carvers remove.

use std::cell::RefCell;
use std::mem;

thread_local! {
    static CARVING_MASK_WORDS: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
}

/// A `16 × height × 16` bitset of local block positions in a chunk.
#[derive(Debug, Clone)]
pub struct CarvingMask {
    min_y: i32,
    height: i32,
    bits: Vec<u64>,
}

impl CarvingMask {
    /// Creates an empty mask covering the inclusive range `[min_y, max_y]`.
    ///
    /// # Panics
    ///
    /// Panics if `min_y` is greater than `max_y`.
    #[must_use]
    pub fn new(min_y: i32, max_y: i32) -> Self {
        assert!(min_y <= max_y, "carving mask range must not be empty");
        let height = max_y - min_y + 1;
        let total_bits = (256 * height) as usize;
        let lanes = total_bits.div_ceil(64);
        let mut bits = CARVING_MASK_WORDS.with(|cache| mem::take(&mut *cache.borrow_mut()));
        bits.resize(lanes, 0);
        Self {
            min_y,
            height,
            bits,
        }
    }

    /// Creates the range used by `NoiseBasedChunkGenerator.generateCarvers`.
    ///
    /// The bottom block and the top seven blocks are protected for normal
    /// generation, matching vanilla's non-upgrading chunk path.
    #[must_use]
    pub fn for_worldgen_context(min_y: i32, height: i32) -> Self {
        Self::new(min_y + 1, min_y + height - 8)
    }

    /// Vanilla's `getIndex`: `y - min_y + (z + (x << 4)) * height`.
    #[inline]
    const fn index(&self, x: i32, y: i32, z: i32) -> usize {
        let column = ((z & 15) + ((x & 15) << 4)) as usize;
        (y - self.min_y) as usize + column * self.height as usize
    }

    /// Marks `(x, y, z)` as carved.
    #[inline]
    pub fn set(&mut self, x: i32, y: i32, z: i32) {
        let idx = self.index(x, y, z);
        let lane = idx / 64;
        let bit = idx % 64;
        self.bits[lane] |= 1u64 << bit;
    }

    /// Returns whether `(x, y, z)` has been carved. Protected heights never are.
    #[inline]
    #[must_use]
    pub fn get(&self, x: i32, y: i32, z: i32) -> bool {
        if y < self.min_y() || y > self.max_y() {
            return false;
        }
        let idx = self.index(x, y, z);
        let lane = idx / 64;
        let bit = idx % 64;
        (self.bits[lane] >> bit) & 1 != 0
    }

    /// Returns whether no carver marked any position.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.bits.iter().all(|&word| word == 0)
    }

    /// Returns whether no carver marked any position in column `(x, z)` within
    /// the inclusive world-Y range `[y_min, y_max]`.
    #[inline]
    #[must_use]
    pub fn column_range_is_empty(&self, x: i32, z: i32, y_min: i32, y_max: i32) -> bool {
        let lo = y_min.max(self.min_y);
        let hi = y_max.min(self.max_y());
        if lo > hi {
            return true;
        }
        let start_bit = self.index(x, lo, z);
        let end_bit = start_bit + (hi - lo + 1) as usize;
        let first_word = start_bit / 64;
        let last_word = (end_bit - 1) / 64;
        let first_mask = u64::MAX << (start_bit % 64);
        let end_rem = end_bit % 64;
        let last_mask = if end_rem == 0 {
            u64::MAX
        } else {
            (1_u64 << end_rem) - 1
        };

        if first_word == last_word {
            (self.bits[first_word] & first_mask & last_mask) == 0
        } else {
            (self.bits[first_word] & first_mask) == 0
                && self.bits[first_word + 1..last_word]
                    .iter()
                    .all(|&word| word == 0)
                && (self.bits[last_word] & last_mask) == 0
        }
    }

    /// Returns whether no carver marked any position in column `(x, z)`.
    #[inline]
    #[must_use]
    pub fn column_is_empty(&self, x: i32, z: i32) -> bool {
        self.column_range_is_empty(x, z, self.min_y, self.max_y())
    }

    /// Y range bound at construction.
    #[must_use]
    pub const fn min_y(&self) -> i32 {
        self.min_y
    }

    /// Inclusive upper Y bound.
    #[must_use]
    pub const fn max_y(&self) -> i32 {
        self.min_y + self.height - 1
    }
}

impl Drop for CarvingMask {
    fn drop(&mut self) {
        CARVING_MASK_WORDS.with(|cache| {
            let mut cached = cache.borrow_mut();
            if self.bits.capacity() > cached.capacity() {
                self.bits.clear();
                mem::swap(&mut self.bits, &mut *cached);
            }
        });
    }
}

#[cfg(test)]
mod test {
    use steel_worldgen::density_functions::{
        nether::NetherNoiseSettings, overworld::OverworldNoiseSettings,
    };

    use super::*;

    const OVERWORLD_CARVER_MIN_Y: i32 = OverworldNoiseSettings::MIN_Y + 1;
    const OVERWORLD_CARVER_MAX_Y: i32 =
        OverworldNoiseSettings::MIN_Y + OverworldNoiseSettings::HEIGHT - 8;
    const OVERWORLD_CARVER_HEIGHT: usize = OverworldNoiseSettings::HEIGHT as usize - 8;

    #[test]
    fn set_and_get_roundtrip() {
        let mut mask = CarvingMask::new(OVERWORLD_CARVER_MIN_Y, OVERWORLD_CARVER_MAX_Y);
        assert!(!mask.get(5, 10, 7));
        mask.set(5, 10, 7);
        assert!(mask.get(5, 10, 7));
        // Neighbors untouched
        assert!(!mask.get(4, 10, 7));
        assert!(!mask.get(5, 11, 7));
        assert!(!mask.get(5, 10, 8));
        assert!(!mask.get(5, OVERWORLD_CARVER_MIN_Y - 1, 7));
        assert!(!mask.get(5, OVERWORLD_CARVER_MAX_Y + 1, 7));
    }

    #[test]
    fn reused_mask_is_clear_across_height_ranges() {
        let mut first = CarvingMask::new(OVERWORLD_CARVER_MIN_Y, OVERWORLD_CARVER_MAX_Y);
        first.set(5, 10, 7);
        drop(first);

        let mut nether = CarvingMask::for_worldgen_context(
            NetherNoiseSettings::MIN_Y,
            NetherNoiseSettings::HEIGHT,
        );
        assert!(nether.is_empty());
        nether.set(5, 10, 7);
        drop(nether);

        let reused = CarvingMask::new(OVERWORLD_CARVER_MIN_Y, OVERWORLD_CARVER_MAX_Y);
        assert!(reused.is_empty());
        assert!(!reused.get(5, 10, 7));
    }

    #[test]
    fn indexing_matches_vanilla_layout() {
        let mask = CarvingMask::new(OVERWORLD_CARVER_MIN_Y, OVERWORLD_CARVER_MAX_Y);
        // x=0, z=0, y=min_y → index 0
        assert_eq!(mask.index(0, OVERWORLD_CARVER_MIN_Y, 0), 0);
        // x=15, z=0, y=min_y → 240 columns × mask height.
        assert_eq!(
            mask.index(15, OVERWORLD_CARVER_MIN_Y, 0),
            240 * OVERWORLD_CARVER_HEIGHT
        );
        // x=0, z=1, y=min_y → one column.
        assert_eq!(
            mask.index(0, OVERWORLD_CARVER_MIN_Y, 1),
            OVERWORLD_CARVER_HEIGHT
        );
        // x=0, z=0, y=min_y+1 → next row in the column.
        assert_eq!(mask.index(0, OVERWORLD_CARVER_MIN_Y + 1, 0), 1);
    }

    #[test]
    fn x_and_z_are_masked_to_chunk_local() {
        let mut mask = CarvingMask::new(OVERWORLD_CARVER_MIN_Y, OVERWORLD_CARVER_MAX_Y);
        // Chunk-local: 17 → 1, 18 → 2
        mask.set(17, 0, 18);
        assert!(mask.get(1, 0, 2));
        assert!(mask.get(17, 0, 18));
    }

    #[test]
    fn worldgen_context_excludes_protected_edges() {
        let mask = CarvingMask::for_worldgen_context(
            OverworldNoiseSettings::MIN_Y,
            OverworldNoiseSettings::HEIGHT,
        );
        assert_eq!(mask.min_y(), OverworldNoiseSettings::MIN_Y + 1);
        assert_eq!(mask.max_y(), OVERWORLD_CARVER_MAX_Y);

        let nether = CarvingMask::for_worldgen_context(
            NetherNoiseSettings::MIN_Y,
            NetherNoiseSettings::HEIGHT,
        );
        assert_eq!(nether.min_y(), NetherNoiseSettings::MIN_Y + 1);
        assert_eq!(
            nether.max_y(),
            NetherNoiseSettings::MIN_Y + NetherNoiseSettings::HEIGHT - 8
        );
    }

    #[test]
    fn column_range_is_empty_respects_word_and_column_boundaries() {
        let mut mask = CarvingMask::new(OVERWORLD_CARVER_MIN_Y, OVERWORLD_CARVER_MAX_Y);
        assert!(mask.column_is_empty(0, 0));
        assert!(mask.column_is_empty(0, 1));

        // Set the very last bit of column (0, 0) and first bit of column (0, 2);
        // column (0, 1) shares u64 words with both neighbors and must still read empty.
        mask.set(0, OVERWORLD_CARVER_MAX_Y, 0);
        mask.set(0, OVERWORLD_CARVER_MIN_Y, 2);
        assert!(!mask.column_is_empty(0, 0));
        assert!(mask.column_is_empty(0, 1));
        assert!(!mask.column_is_empty(0, 2));

        // Set a single mid-column bit in (0, 1) and test ranges around it.
        mask.set(0, 10, 1);
        assert!(!mask.column_is_empty(0, 1));
        assert!(mask.column_range_is_empty(0, 1, OVERWORLD_CARVER_MIN_Y, 9));
        assert!(!mask.column_range_is_empty(0, 1, 10, 10));
        assert!(!mask.column_range_is_empty(0, 1, -50, 50));
        assert!(mask.column_range_is_empty(0, 1, 11, OVERWORLD_CARVER_MAX_Y));
    }
}
