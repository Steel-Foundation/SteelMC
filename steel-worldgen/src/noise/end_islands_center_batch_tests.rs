//! Source-prepared batch/scalar comparisons using actual EndIslands instances.

use std::array::from_fn;

use super::EndIslands;
use crate::density_functions::end::EndNoiseSettings;

fn assert_batch<const N: usize>(noise: &EndIslands, points: [(f64, f64); N]) -> bool {
    let actual = noise.sample_batch(points);
    let expected = points.map(|(x, z)| noise.sample(x, f64::NAN, z));
    let saw_effective_contribution = expected
        .iter()
        .any(|value| value.is_finite() && *value > -0.84375_f64);
    assert_eq!(actual.map(f64::to_bits), expected.map(f64::to_bits));
    saw_effective_contribution
}

#[test]
fn end_center_batch_matches_scalar_real_corner_grids() {
    let mut saw_effective_contribution = false;
    let width = EndNoiseSettings::CELL_WIDTH;
    let side = (16 / width + 1) as usize;
    assert_eq!(
        side * side,
        9,
        "this N9 case covers the current extracted End grid"
    );
    for seed in [13_579, 2_965_282_071_327_931_563] {
        let noise = EndIslands::new(seed);
        for (x0, z0) in [
            (0_i32, 0_i32),
            (-16, 0),
            (16, -32),
            (4096, -2048),
            (-4112, 2064),
            (29_999_984, -30_000_000),
            (i32::MAX - 15, i32::MIN),
        ] {
            let points: [(f64, f64); 9] = from_fn(|index| {
                let x = x0.wrapping_add((index / side) as i32 * width);
                let z = z0.wrapping_add((index % side) as i32 * width);
                (f64::from(x), f64::from(z))
            });
            saw_effective_contribution |= assert_batch(&noise, points);
        }
    }
    assert!(
        saw_effective_contribution,
        "real seeded batch fixtures must exercise contribution FP updates"
    );
}
