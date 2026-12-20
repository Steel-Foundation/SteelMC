//! quaternion operations with JOML floatingpoint semantics

use std::f64::consts::{FRAC_PI_2, PI, TAU};

use glam::{DVec3, Quat, Vec3, Vec3A};

const OFF_DIAGONAL_FACTOR: f32 = 2.0;

/// Builds an axisangle quaternion rounding to `f32` after the double precision calculation then the axis is used at its original length
#[must_use]
pub fn from_angle_axis(radians: f64, axis: DVec3) -> Quat {
    let half_angle = radians * 0.5;
    if half_angle == 0.0 {
        let Vec3 { x, y, z } = (axis * half_angle).as_vec3();

        return Quat::from_xyzw(x, y, z, 1.0);
    }

    let sin = half_angle.sin();

    let shifted_angle = half_angle + FRAC_PI_2;
    let wrapped_angle = shifted_angle - f64::from((shifted_angle / TAU) as i32) * TAU;
    let wrapped_angle = if wrapped_angle < 0.0 {
        wrapped_angle + TAU
    } else {
        wrapped_angle
    };

    let cos = (1.0 - sin * sin).sqrt();
    let w = if wrapped_angle >= PI { -cos } else { cos };
    let Vec3 { x, y, z } = (axis * sin).as_vec3();

    Quat::from_xyzw(x, y, z, w as f32)
}

/// rotates a vector using the quaternion squared norm and joml `f32` evaluation order
#[must_use]
pub fn transform_vector(rotation: Quat, vector: Vec3) -> Vec3 {
    let [x, y, z, w] = rotation.to_array();
    let xx = x * x;
    let yy = y * y;
    let zz = z * z;
    let ww = w * w;
    let xy = x * y;
    let xz = x * z;
    let yz = y * z;
    let xw = x * w;
    let yw = y * w;
    let zw = z * w;

    let inverse_squared_norm = (xx + yy + zz + ww).recip();

    let x_column = Vec3A::new(
        xx - yy - zz + ww,
        OFF_DIAGONAL_FACTOR * (xy + zw),
        OFF_DIAGONAL_FACTOR * (xz - yw),
    );

    let y_column = Vec3A::new(
        OFF_DIAGONAL_FACTOR * (xy - zw),
        yy - xx - zz + ww,
        OFF_DIAGONAL_FACTOR * (yz + xw),
    );

    let z_column = Vec3A::new(
        OFF_DIAGONAL_FACTOR * (xz + yw),
        OFF_DIAGONAL_FACTOR * (yz - xw),
        zz - xx - yy + ww,
    );

    let x_term = x_column * inverse_squared_norm * vector.x;
    let y_term = y_column * inverse_squared_norm * vector.y;
    let z_term = z_column * inverse_squared_norm * vector.z;

    Vec3::from(x_term + (y_term + z_term))
}
