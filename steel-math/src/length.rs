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
