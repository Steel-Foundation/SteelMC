use std::array;
use std::simd::cmp::SimdPartialOrd;
use std::simd::num::SimdFloat;
use std::simd::{Mask, Select, f32x8};

/// Finds the block lanes whose material ore density is positive.
///
/// The two endpoint samples must bound every toggle lane. The noise fill adds
/// the same rounded step between Y lanes in a cell column, which gives this
/// bound directly.
/// `minimum_toggle` must be a lower bound on the active lane thresholds after
/// any toggle negation. An inactive lane has an empty threshold range.
#[inline]
#[must_use]
pub fn material_ore_mask<
    const CHANNELS: usize,
    const TOGGLE: usize,
    const RIDGE_A: usize,
    const RIDGE_B: usize,
    const NEGATE: bool,
>(
    interpolated: &[[f32; CHANNELS]; 8],
    lower: [f32; 8],
    upper: [f32; 8],
    minimum_toggle: f32,
    ridge_limit: f32,
) -> Mask<i32, 8> {
    let [first, .., last] = interpolated;
    let below_minimum = |toggle: f32| {
        let toggle = if NEGATE { -toggle } else { toggle };
        toggle < minimum_toggle
    };
    if below_minimum(first[TOGGLE]) && below_minimum(last[TOGGLE]) {
        return Mask::splat(false);
    }

    let toggle = f32x8::from_array(array::from_fn(|lane| interpolated[lane][TOGGLE]));
    let toggle = if NEGATE { -toggle } else { toggle };
    let candidates =
        toggle.simd_ge(f32x8::from_array(lower)) & toggle.simd_lt(f32x8::from_array(upper));
    if !candidates.any() {
        return candidates;
    }

    let ridge_a = f32x8::from_array(array::from_fn(|lane| interpolated[lane][RIDGE_A])).abs();
    let ridge_b = f32x8::from_array(array::from_fn(|lane| interpolated[lane][RIDGE_B])).abs();
    // The scalar MAX selects the right operand on unordered comparisons.
    let ridge = ridge_a.simd_gt(ridge_b).select(ridge_a, ridge_b);
    candidates & ridge.simd_le(f32x8::splat(ridge_limit))
}

#[cfg(test)]
mod tests {
    use super::material_ore_mask;

    #[test]
    fn preserves_float_boundaries_and_unordered_ridges() {
        let lower = [0.4; 8];
        let upper = [0.65; 8];
        let ridge_limit = 0.08_f32;
        let mut values = [
            [0.399, 0.0, 0.0],
            [0.4, -ridge_limit, ridge_limit],
            [0.45, f32::NAN, ridge_limit],
            [0.55, ridge_limit, f32::NAN],
            [0.6, ridge_limit.next_up(), ridge_limit],
            [0.65, 0.0, 0.0],
            [0.7, 0.0, 0.0],
            [0.75, 0.0, 0.0],
        ];
        let expected = [false, true, true, false, false, false, false, false];
        let mask =
            material_ore_mask::<3, 0, 1, 2, false>(&values, lower, upper, lower[0], ridge_limit);
        assert_eq!(mask.to_array(), expected);

        for value in &mut values {
            value[0] = -value[0];
        }
        let mask =
            material_ore_mask::<3, 0, 1, 2, true>(&values, lower, upper, lower[0], ridge_limit);
        assert_eq!(mask.to_array(), expected);
    }

    #[test]
    fn keeps_an_endpoint_equal_to_the_minimum_threshold() {
        let minimum = 0.4_f32;
        let mut values = [[minimum.next_down(), 0.0, 0.0]; 8];
        let [.., last] = &mut values;
        last[0] = minimum;
        let mask =
            material_ore_mask::<3, 0, 1, 2, false>(&values, [minimum; 8], [0.65; 8], minimum, 0.08);
        assert_eq!(mask.to_bitmask(), 0b1000_0000);
    }
}
