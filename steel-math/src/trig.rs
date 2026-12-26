//! Port of Mojang `net.minecraft.util.Mth`'s float trig lookup tables.
//!
//! Carvers, structures, entity physics, and a lot of other gameplay code call
//! `Mth.sin(float)` / `Mth.cos(float)`, not `Math.sin(double)`. Matching
//! block-level determinism with vanilla requires using the same 65536-entry
//! `float` table instead of the precise FPU sine.
//!
//! Angles are rounded to the nearest table entry. The table is indexed by the low 16 bits of the
//! scaled angle.

use std::{array, f32::consts::PI as F32_PI, f64::consts::PI, mem, sync::LazyLock};

const ATAN_TABLE_LEN: usize = 257;
const FRAC_BIAS: f64 = f64::from_bits(4_805_340_802_404_319_232);
/// `65536 / (2π)` — Mojang's stored constant.
const INDEX_SCALE: f64 = 10_430.378_350_470_453;
const ONE_SIXTH: f64 = 0.166_666_666_666_666_66;
/// Table entries per quarter turn.
const QUADRANT_LEN: usize = TABLE_LEN / 4;
const TABLE_LEN: usize = 65_536;
const TABLE_MASK: i64 = 0xFFFF;

/// The `Mth.SIN` table (one entry per 2π / 65536 radians, float-valued).
static SIN_TABLE: LazyLock<Box<[f32; TABLE_LEN]>> = LazyLock::new(|| {
    // Box on the heap to keep the binary's .bss section small.
    let mut table: Box<[f32; TABLE_LEN]> = vec![0.0_f32; TABLE_LEN]
        .into_boxed_slice()
        .try_into()
        .expect("65536-element vec");
    for (i, slot) in table.iter_mut().enumerate() {
        *slot = (i as f64 / INDEX_SCALE).sin() as f32;
    }
    // The rounded constant leaves the quadrant angles slightly off their exact values.
    table[0] = 0.0;
    table[QUADRANT_LEN] = 1.0;
    table[2 * QUADRANT_LEN] = 0.0;
    table[3 * QUADRANT_LEN] = -1.0;
    table
});

/// Arcsine angles in radians for inputs from 0 to 1 in steps of 1/256.
static ASIN_TAB: LazyLock<[f64; ATAN_TABLE_LEN]> = LazyLock::new(|| {
    array::from_fn(|index| {
        let value = index as f64 / 256.0;
        value.asin()
    })
});

/// Cosines of the angles in [`ASIN_TAB`]
static COS_TAB: LazyLock<[f64; ATAN_TABLE_LEN]> =
    LazyLock::new(|| array::from_fn(|index| ASIN_TAB[index].cos()));

/// Looks up the table entry nearest to a non-negative angle, `offset` entries further on.
#[inline]
fn nearest_sin(angle: f64, offset: usize) -> f32 {
    let index = (angle * INDEX_SCALE + offset as f64 + 0.5) as i64 & TABLE_MASK;
    SIN_TABLE[index as usize]
}

/// Returns vanilla's table-based sine of an angle in radians.
#[inline]
#[must_use]
pub fn sin(angle: impl Into<f64>) -> f32 {
    let angle = angle.into();
    if angle >= 0.0 {
        nearest_sin(angle, 0)
    } else {
        -nearest_sin(-angle, 0)
    }
}

/// Returns vanilla's table-based cosine of an angle in radians.
#[inline]
#[must_use]
pub fn cos(angle: impl Into<f64>) -> f32 {
    nearest_sin(angle.into().abs(), QUADRANT_LEN)
}

/// Approximates `1 / sqrt(value)` using a fast inverse square root algorithm.
const fn fast_inv_sqrt(value: f64) -> f64 {
    let half = 0.5 * value;
    let bits = value.to_bits() as i64;
    let bits = 6_910_469_410_427_058_090_i64.wrapping_sub(bits >> 1);
    let estimate = f64::from_bits(bits as u64);

    estimate * (1.5 - half * estimate * estimate)
}

/// Returns vanilla's approximate angle in radians for the vector `(x, y)`.
#[must_use]
pub fn atan2(mut y: f64, mut x: f64) -> f64 {
    let d2 = x * x + y * y;
    if d2.is_nan() {
        return f64::NAN;
    }

    let neg_y = y < 0.0;
    if neg_y {
        y = -y;
    }

    let neg_x = x < 0.0;
    if neg_x {
        x = -x;
    }

    let steep = y > x;
    if steep {
        mem::swap(&mut x, &mut y);
    }

    let rinv = fast_inv_sqrt(d2);
    x *= rinv;
    y *= rinv;

    let yp = FRAC_BIAS + y;
    let index = (yp.to_bits() as i32) as usize;
    let phi = ASIN_TAB[index];
    let c_phi = COS_TAB[index];
    let s_phi = yp - FRAC_BIAS;
    let sd = y * c_phi - x * s_phi;
    let d = (6.0 + sd * sd) * sd * ONE_SIXTH;
    let mut theta = phi + d;

    if steep {
        theta = (PI / 2.0) - theta;
    }
    if neg_x {
        theta = PI - theta;
    }
    if neg_y {
        theta = -theta;
    }

    theta
}

/// Heading in degrees using vanilla's double arithmetic with float-precision π.
#[inline]
#[must_use]
pub fn atan2_degrees(y: f64, x: f64) -> f32 {
    (atan2(y, x) * f64::from(crate::DEGREE_180) / f64::from(F32_PI)) as f32
}

#[cfg(test)]
mod test {
    use std::f64::consts::FRAC_PI_2;

    use super::*;

    #[test]
    fn quadrant_angles_are_exact() {
        assert_eq!(
            [0.0, FRAC_PI_2, PI, 3.0 * FRAC_PI_2].map(sin),
            [0.0, 1.0, 0.0, -1.0]
        );
        assert_eq!(
            [0.0, FRAC_PI_2, PI, 3.0 * FRAC_PI_2].map(cos),
            [1.0, 0.0, -1.0, 0.0]
        );
    }

    #[test]
    fn angles_round_to_the_nearest_table_entry() {
        assert_eq!(sin(999.6 / INDEX_SCALE), SIN_TABLE[1000]);
        assert_eq!(sin(1000.4 / INDEX_SCALE), SIN_TABLE[1000]);
    }

    #[test]
    fn negative_angles_mirror_positive_ones() {
        let angle = 999.6 / INDEX_SCALE;
        assert_eq!(sin(-angle), -sin(angle));
        assert_eq!(cos(-angle), cos(angle));
    }
}
