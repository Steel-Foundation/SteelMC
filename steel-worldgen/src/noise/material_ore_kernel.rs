use std::array;
use std::simd::cmp::SimdPartialOrd;
use std::simd::num::SimdFloat;
use std::simd::{Select, Simd};

use crate::material_ore_layout::MATERIAL_ORE_CELL_HEIGHT;

const SIMD_LANES: usize = MATERIAL_ORE_CELL_HEIGHT;

/// Returns a bitmask of the blocks whose material ore density is positive.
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
    interpolated: &[[f32; CHANNELS]; MATERIAL_ORE_CELL_HEIGHT],
    lower: [f32; MATERIAL_ORE_CELL_HEIGHT],
    upper: [f32; MATERIAL_ORE_CELL_HEIGHT],
    minimum_toggle: f32,
    ridge_limit: f32,
) -> u64 {
    let [first, .., last] = interpolated;
    let below_minimum = |toggle: f32| {
        let toggle = if NEGATE { -toggle } else { toggle };
        toggle < minimum_toggle
    };
    if below_minimum(first[TOGGLE]) && below_minimum(last[TOGGLE]) {
        return 0;
    }

    let toggle =
        Simd::<f32, SIMD_LANES>::from_array(array::from_fn(|lane| interpolated[lane][TOGGLE]));
    let toggle = if NEGATE { -toggle } else { toggle };
    let candidates = toggle.simd_ge(Simd::<f32, SIMD_LANES>::from_array(lower))
        & toggle.simd_lt(Simd::<f32, SIMD_LANES>::from_array(upper));
    if !candidates.any() {
        return 0;
    }

    let ridge_a =
        Simd::<f32, SIMD_LANES>::from_array(array::from_fn(|lane| interpolated[lane][RIDGE_A]))
            .abs();
    let ridge_b =
        Simd::<f32, SIMD_LANES>::from_array(array::from_fn(|lane| interpolated[lane][RIDGE_B]))
            .abs();
    // The scalar MAX selects the right operand on unordered comparisons.
    let ridge = ridge_a.simd_gt(ridge_b).select(ridge_a, ridge_b);
    (candidates & ridge.simd_le(Simd::<f32, SIMD_LANES>::splat(ridge_limit))).to_bitmask()
}

#[cfg(test)]
mod tests {
    use super::material_ore_mask;
    use crate::material_ore_layout::MATERIAL_ORE_CELL_HEIGHT;

    #[test]
    fn preserves_float_boundaries_and_unordered_ridges() {
        let lower = [0.4; MATERIAL_ORE_CELL_HEIGHT];
        let upper = [0.65; MATERIAL_ORE_CELL_HEIGHT];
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
        let expected = 0b0000_0110;
        let mask =
            material_ore_mask::<3, 0, 1, 2, false>(&values, lower, upper, lower[0], ridge_limit);
        assert_eq!(mask, expected);

        for value in &mut values {
            value[0] = -value[0];
        }
        let mask =
            material_ore_mask::<3, 0, 1, 2, true>(&values, lower, upper, lower[0], ridge_limit);
        assert_eq!(mask, expected);
    }

    #[test]
    fn keeps_an_endpoint_equal_to_the_minimum_threshold() {
        let minimum = 0.4_f32;
        let mut values = [[minimum.next_down(), 0.0, 0.0]; MATERIAL_ORE_CELL_HEIGHT];
        let [.., last] = &mut values;
        last[0] = minimum;
        let mask = material_ore_mask::<3, 0, 1, 2, false>(
            &values,
            [minimum; MATERIAL_ORE_CELL_HEIGHT],
            [0.65; MATERIAL_ORE_CELL_HEIGHT],
            minimum,
            0.08,
        );
        assert_eq!(mask, 0b1000_0000);
    }

    #[test]
    fn combines_candidates_with_lane_specific_thresholds_across_cell() {
        let values = [[0.5, 0.0, 0.0]; MATERIAL_ORE_CELL_HEIGHT];
        let lower = [0.4, 0.6, 0.4, 0.4, 0.6, 0.4, 0.4, 0.6];
        let upper = [0.6, 0.7, 0.5, 0.6, 0.7, 0.6, 0.5, 0.7];
        let mask = material_ore_mask::<3, 0, 1, 2, false>(&values, lower, upper, 0.4, 0.08);
        assert_eq!(mask, 0b0010_1001);
    }
}
