use std::ops::{Add, Mul, Neg, Sub};
use std::simd::Simd;
#[cfg(all(target_feature = "avx2", not(target_feature = "avx512f")))]
use std::simd::num::{SimdInt, SimdUint};
#[cfg(target_feature = "avx512f")]
use std::simd::{
    Select,
    cmp::{SimdPartialEq, SimdPartialOrd},
};

/// Gradient vectors shared by Perlin and simplex noise (`GradientNoise.GRADIENT`).
pub const GRADIENT: [[f64; 3]; 16] = [
    [1.0, 1.0, 0.0],
    [-1.0, 1.0, 0.0],
    [1.0, -1.0, 0.0],
    [-1.0, -1.0, 0.0],
    [1.0, 0.0, 1.0],
    [-1.0, 0.0, 1.0],
    [1.0, 0.0, -1.0],
    [-1.0, 0.0, -1.0],
    [0.0, 1.0, 1.0],
    [0.0, -1.0, 1.0],
    [0.0, 1.0, -1.0],
    [0.0, -1.0, -1.0],
    [1.0, 1.0, 0.0],
    [0.0, -1.0, 1.0],
    [-1.0, 1.0, 0.0],
    [0.0, -1.0, -1.0],
];

/// See `GRADIENT` for details. This is a f32 version of the gradient table for use in f32 noise functions
pub const GRADIENT_F32: [[f32; 3]; 16] = gradient_f32();

/// Dot product of gradient vector and offset vector.
#[inline]
#[must_use]
pub fn dot(g: &[f64; 3], x: f64, y: f64, z: f64) -> f64 {
    g[0] * x + g[1] * y + g[2] * z
}
/// f32 N-lane gradient dot product.
///
/// AVX-512 builds derive the components from the hash bits. AVX2 builds unpack
/// the same coefficients from one constant per axis. Other builds gather them
/// from the gradient table.
#[inline]
#[must_use]
pub fn grad_dot_simd<const N: usize>(
    hashes: [usize; N],
    x: Simd<f32, N>,
    y: Simd<f32, N>,
    z: Simd<f32, N>,
) -> Simd<f32, N>
where
    Simd<f32, N>: Mul<Output = Simd<f32, N>>
        + Add<Output = Simd<f32, N>>
        + Sub<Output = Simd<f32, N>>
        + Neg<Output = Simd<f32, N>>,
{
    #[cfg(target_feature = "avx512f")]
    {
        let hash_lanes = Simd::<i64, N>::from_array(hashes.map(|value| (value & 15) as i64));
        let u_component = hash_lanes.simd_lt(Simd::splat(8)).select(x, y);
        let v_component = hash_lanes.simd_lt(Simd::splat(4)).select(
            y,
            (hash_lanes.simd_eq(Simd::splat(12)) | hash_lanes.simd_eq(Simd::splat(14)))
                .select(x, z),
        );
        let signed_u = (hash_lanes & Simd::splat(1))
            .simd_eq(Simd::splat(0))
            .select(u_component, -u_component);
        let signed_v = (hash_lanes & Simd::splat(2))
            .simd_eq(Simd::splat(0))
            .select(v_component, -v_component);
        signed_u + signed_v
    }

    #[cfg(all(target_feature = "avx2", not(target_feature = "avx512f")))]
    {
        let shifts = Simd::from_array(hashes.map(|hash| (hash & 15) as u32 * 2));
        let gx = unpack_gradient_axis::<N, 0>(shifts);
        let gy = unpack_gradient_axis::<N, 1>(shifts);
        let gz = unpack_gradient_axis::<N, 2>(shifts);
        gx * x + gy * y + gz * z
    }

    #[cfg(not(any(target_feature = "avx2", target_feature = "avx512f")))]
    {
        let gradients = hashes.map(|hash| GRADIENT_F32[hash & 15]);
        let gx = Simd::from_array(gradients.map(|gradient| gradient[0]));
        let gy = Simd::from_array(gradients.map(|gradient| gradient[1]));
        let gz = Simd::from_array(gradients.map(|gradient| gradient[2]));
        gx * x + gy * y + gz * z
    }
}

#[cfg(all(target_feature = "avx2", not(target_feature = "avx512f")))]
#[inline]
fn unpack_gradient_axis<const N: usize, const AXIS: usize>(shifts: Simd<u32, N>) -> Simd<f32, N> {
    const SIGN_EXTENSION_SHIFT: i32 = i32::BITS as i32 - 2;

    let packed = (Simd::splat(gradient_bits::<AXIS>()) >> shifts).cast::<i32>();
    // Keep the low two bits and sign-extend the coefficient: -1, 0 or 1.
    let signed = (packed << Simd::splat(SIGN_EXTENSION_SHIFT)) >> Simd::splat(SIGN_EXTENSION_SHIFT);
    signed.cast()
}

#[cfg(all(target_feature = "avx2", not(target_feature = "avx512f")))]
const fn gradient_bits<const AXIS: usize>() -> u32 {
    let mut packed = 0;
    let mut hash = 0;
    while hash < GRADIENT_F32.len() {
        let component = (GRADIENT_F32[hash][AXIS] as i32 as u32) & 3;
        packed |= component << (2 * hash);
        hash += 1;
    }
    packed
}

/// Calculate the f32 dot product used by vanilla Perlin noise.
#[expect(clippy::inline_always, reason = "hot-path noise primitive")]
#[inline(always)]
#[must_use]
pub fn grad_dot(hash: usize, x: f32, y: f32, z: f32) -> f32 {
    let g = &GRADIENT_F32[hash & 15];
    g[0] * x + g[1] * y + g[2] * z
}

/// Compute corner noise contribution for a simplex vertex.
#[inline]
#[must_use]
pub fn corner_noise_3d(index: usize, x: f64, y: f64, z: f64, base: f64) -> f64 {
    let t0 = base - x * x - y * y - z * z;
    if t0 < 0.0 {
        0.0
    } else {
        let t0 = t0 * t0;
        t0 * t0 * dot(&GRADIENT[index], x, y, z)
    }
}

const fn gradient_f32() -> [[f32; 3]; 16] {
    let mut result = [[0.0; 3]; 16];
    let mut i = 0;

    while i < GRADIENT.len() {
        result[i] = [
            GRADIENT[i][0] as f32,
            GRADIENT[i][1] as f32,
            GRADIENT[i][2] as f32,
        ];
        i += 1;
    }

    result
}

#[cfg(all(test, target_feature = "avx2", not(target_feature = "avx512f")))]
mod tests {
    use std::array;
    use std::simd::{f32x4, f32x8};

    use super::{grad_dot, grad_dot_simd};

    #[test]
    fn gradient_lookup_preserves_arithmetic_and_signed_zero() {
        for hash in 0..16 {
            let hash_row = array::from_fn(|lane| 32 + hash + lane);
            for zero in [0.0, -0.0] {
                let x = [
                    -0.75,
                    0.125,
                    zero,
                    zero,
                    0.25,
                    1.0,
                    -0.125,
                    f32::MIN_POSITIVE,
                ];
                let y = [0.5, 0.75, zero, -0.0, 0.75, -0.5, -0.125, 0.125];
                let z = [0.25, 1.0, zero, 0.0, 0.5, -0.5, -0.125, -0.125];
                let expected = array::from_fn(|lane| {
                    grad_dot(hash_row[lane], x[lane], y[lane], z[lane]).to_bits()
                });
                let actual = grad_dot_simd(
                    hash_row,
                    f32x8::from_array(x),
                    f32x8::from_array(y),
                    f32x8::from_array(z),
                );
                assert_eq!(actual.to_array().map(f32::to_bits), expected);
                let actual = grad_dot_simd(
                    hash_row[..4].try_into().expect("four hashes"),
                    f32x4::from_slice(&x),
                    f32x4::from_slice(&y),
                    f32x4::from_slice(&z),
                );
                assert_eq!(actual.to_array().map(f32::to_bits), expected[..4]);
            }
        }
    }
}
