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

/// Floating-point types accepted by [`length`] and [`length_2d`].
pub trait Sqrt: Copy + Add<Output = Self> + Mul<Output = Self> {
    /// Returns the square root of `self`.
    #[must_use]
    fn sqrt(self) -> Self;
}

impl Sqrt for f32 {
    #[inline]
    fn sqrt(self) -> Self {
        self.sqrt()
    }
}

impl Sqrt for f64 {
    #[inline]
    fn sqrt(self) -> Self {
        self.sqrt()
    }
}

/// Returns the length of the vector `(x, y)`.
#[inline]
#[must_use]
pub fn length_2d<T: Sqrt>(x: T, y: T) -> T {
    length_squared_2d(x, y).sqrt()
}

/// Returns the length of the vector `(x, y, z)`.
#[inline]
#[must_use]
pub fn length<T: Sqrt>(x: T, y: T, z: T) -> T {
    length_squared(x, y, z).sqrt()
}

/// Returns the Chebyshev distance between `(xa, za)` and `(xb, zb)`, the larger of the
/// two per-axis distances.
///
/// Vanilla calls this the checkerboard or chessboard distance.
#[inline]
#[must_use]
pub const fn chebyshev_distance(xa: i32, za: i32, xb: i32, zb: i32) -> i32 {
    let dx = (xa - xb).abs();
    let dz = (za - zb).abs();
    if dx > dz { dx } else { dz }
}

#[cfg(test)]
mod tests {
    use super::chebyshev_distance;

    #[test]
    fn chebyshev_distance_uses_larger_axis() {
        assert_eq!(chebyshev_distance(0, 0, 0, 0), 0);
        assert_eq!(chebyshev_distance(0, 0, 1, -1), 1);
        assert_eq!(chebyshev_distance(-2, 3, 4, 1), 6);
        assert_eq!(chebyshev_distance(1, 4, 3, -3), 7);
    }
}
