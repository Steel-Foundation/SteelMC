use std::ops::{Add, Mul};

use glam::{DVec3, IVec3};

/// Returns `x * x + y * y`, for example over horizontal `x`/`z` deltas.
///
/// Integer inputs are not widened, so callers must pick a type that cannot overflow.
#[inline]
#[must_use]
pub fn length_squared_2d<T>(x: T, y: T) -> T
where
    T: Copy + Add<Output = T> + Mul<Output = T>,
{
    x * x + y * y
}

/// Returns `x * x + y * y + z * z`, summed left to right.
///
/// Integer inputs are not widened, so callers must pick a type that cannot overflow.
#[inline]
#[must_use]
pub fn length_squared<T>(x: T, y: T, z: T) -> T
where
    T: Copy + Add<Output = T> + Mul<Output = T>,
{
    x * x + y * y + z * z
}

/// Returns the exact squared distance between two block positions.
#[inline]
#[must_use]
pub fn squared_distance(a: IVec3, b: IVec3) -> i64 {
    a.as_i64vec3().distance_squared(b.as_i64vec3())
}

/// Returns the squared distance from the center of `block` to `point`.
#[inline]
#[must_use]
pub fn squared_distance_center(block: IVec3, point: DVec3) -> f64 {
    (block.as_dvec3() + DVec3::splat(0.5)).distance_squared(point)
}
