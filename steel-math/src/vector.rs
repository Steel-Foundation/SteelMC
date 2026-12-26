//! `DVec3` helpers with vanilla `net.minecraft.world.phys.Vec3` semantics.
//!
//! The axis rotations use Steel's trig lookup table, with X and Z rotating in
//! a different direction than `glam`'s builtin methods.

use glam::DVec3;

use crate::{lerp, trig};

/// Component-wise `Mth.lerp`; unlike `DVec3::lerp`, it preserves vanilla's rounding.
#[inline]
#[must_use]
pub fn lerp_vec3(alpha: f64, start: DVec3, end: DVec3) -> DVec3 {
    DVec3::new(
        lerp(alpha, start.x, end.x),
        lerp(alpha, start.y, end.y),
        lerp(alpha, start.z, end.z),
    )
}

/// length below which mc normalization returns zero
pub const NORMALIZE_EPSILON: f64 = 1.0e-5_f32 as f64;

/// Returns the table-backed cosine and sine vanilla's rotations index.
fn cos_sin(radians: f32) -> (f64, f64) {
    let angle = f64::from(radians);
    (f64::from(trig::cos(angle)), f64::from(trig::sin(angle)))
}

/// Rotates the vector around the X axis and positive angles rotate +Y toward -Z
#[inline]
#[must_use]
pub fn x_rot(vector: DVec3, radians: f32) -> DVec3 {
    let (cos, sin) = cos_sin(radians);
    DVec3::new(
        vector.x,
        vector.y * cos + vector.z * sin,
        vector.z * cos - vector.y * sin,
    )
}

/// Rotates the vector around the Y axis and positive angles rotate +X toward -Z
#[inline]
#[must_use]
pub fn y_rot(vector: DVec3, radians: f32) -> DVec3 {
    let (cos, sin) = cos_sin(radians);
    DVec3::new(
        vector.x * cos + vector.z * sin,
        vector.y,
        vector.z * cos - vector.x * sin,
    )
}

/// Rotates the vector around the Z axis and positive angles rotate +X toward -Y
#[inline]
#[must_use]
pub fn z_rot(vector: DVec3, radians: f32) -> DVec3 {
    let (cos, sin) = cos_sin(radians);
    DVec3::new(
        vector.x * cos + vector.y * sin,
        vector.y * cos - vector.x * sin,
        vector.z,
    )
}

/// Vanilla `Vec3.normalize`: the zero vector below a length of `1.0E-5F`, where
/// `glam`'s `normalize` would return NaN for zero.
#[inline]
#[must_use]
pub fn normalize(vector: DVec3) -> DVec3 {
    let length = vector.length();
    if length < NORMALIZE_EPSILON {
        DVec3::ZERO
    } else {
        vector / length
    }
}

#[cfg(test)]
mod tests {
    use std::f32::consts::FRAC_PI_2;

    use super::*;

    /// The sine table steps by 2π / 65536, bounding the error on a unit vector.
    const TABLE_EPSILON: f64 = 1e-4;

    fn assert_close(actual: DVec3, expected: DVec3) {
        assert!(
            (actual - expected).length() < TABLE_EPSILON,
            "expected {expected:?}, got {actual:?}"
        );
    }

    #[test]
    fn rotating_by_zero_returns_the_input() {
        let vector = DVec3::new(1.0, 2.0, 3.0);

        assert_eq!(x_rot(vector, 0.0).to_array(), vector.to_array());
        assert_eq!(y_rot(vector, 0.0).to_array(), vector.to_array());
        assert_eq!(z_rot(vector, 0.0).to_array(), vector.to_array());
    }

    #[test]
    fn quarter_turns_match_vanilla_axis_mapping() {
        assert_close(x_rot(DVec3::Y, FRAC_PI_2), DVec3::new(0.0, 0.0, -1.0));
        assert_close(y_rot(DVec3::X, FRAC_PI_2), DVec3::new(0.0, 0.0, -1.0));
        assert_close(z_rot(DVec3::X, FRAC_PI_2), DVec3::new(0.0, -1.0, 0.0));
    }

    /// Pins the sign convention that reaching for `DVec3::rotate_x` breaks.
    #[test]
    fn x_rot_opposes_glam_rotate_x_while_y_rot_agrees() {
        let down = DVec3::new(0.0, -1.0, 0.0);
        let radians = 30.0_f32.to_radians();

        assert_close(x_rot(down, radians), DVec3::new(0.0, -0.866_025, 0.5));
        assert_close(
            down.rotate_x(f64::from(radians)),
            DVec3::new(0.0, -0.866_025, -0.5),
        );

        let vector = DVec3::new(1.0, 0.0, 0.5);
        assert_close(y_rot(vector, radians), vector.rotate_y(f64::from(radians)));
    }
}
