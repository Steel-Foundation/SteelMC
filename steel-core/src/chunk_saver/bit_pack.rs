//! Bit packing utilities for chunk persistence.
//!
//! Uses only power-of-2 bit widths (1, 2, 4, 8, 16) to avoid entries spanning
//! u64 boundaries, which simplifies encoding/decoding and improves performance.

/// Calculates the number of bits needed to represent indices into a palette.
/// Only returns power-of-2 values: 1, 2, 4, 8, or 16.
///
/// Returns `None` for homogeneous containers (palette length 0 or 1).
#[must_use]
pub const fn bits_for_palette_len(palette_len: usize) -> Option<u8> {
    match palette_len {
        0..=1 => None, // Homogeneous, no bit array needed
        2 => Some(1),
        3..=4 => Some(2),
        5..=16 => Some(4),
        17..=256 => Some(8),
        _ => Some(16),
    }
}

/// Returns whether every packed index is below `limit`.
///
/// `bits` must be 1, 2, 4, 8, or 16, and `data` must have no unused high bits set.
#[must_use]
pub fn indices_below(data: &[u64], bits: u8, limit: usize) -> bool {
    debug_assert!(
        bits.is_power_of_two() && bits <= 16,
        "bits must be 1, 2, 4, 8, or 16"
    );
    let index_range = 1u64 << bits;
    let limit = limit as u64;
    if limit >= index_range {
        return true;
    }
    // Spreading every other index into a lane of twice its width leaves room for a carry, which
    // adding `index_range - limit` produces exactly when the index is `limit` or more.
    let lane_ones = u64::MAX / ((1u64 << (2 * bits)) - 1);
    let lane_indices = lane_ones * (index_range - 1);
    let offset = lane_ones * (index_range - limit);
    let carries = data.iter().fold(0, |carries, &word| {
        carries | ((word & lane_indices) + offset) | (((word >> bits) & lane_indices) + offset)
    });
    carries & (lane_ones << bits) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indices_below_finds_an_index_at_the_limit_in_any_slot() {
        for bits in [1_u8, 2, 4, 8, 16] {
            let max_index = (1_usize << bits) - 1;
            for limit in [1, max_index.div_ceil(2), max_index] {
                for slot in 0..u64::BITS / u32::from(bits) {
                    let word = |index: usize| (index as u64) << (slot * u32::from(bits));
                    assert!(indices_below(&[0, word(limit - 1)], bits, limit));
                    assert!(!indices_below(&[0, word(limit)], bits, limit));
                    assert!(!indices_below(&[word(max_index), 0], bits, limit));
                }
            }
            assert!(indices_below(&[u64::MAX], bits, max_index + 1));
        }
    }
}
