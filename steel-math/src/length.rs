use std::ops::{Add, Mul};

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
