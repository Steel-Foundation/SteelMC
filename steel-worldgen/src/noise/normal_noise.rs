use std::simd::Simd;

use crate::noise::ImprovedNoise;
use crate::random::{PositionalRandom, Random, RandomSource, RandomSplitter, name_hash::NameHash};

const INPUT_FACTOR: f64 = 1.018_126_888_217_522_7;
const TARGET_DEVIATION: f64 = 1.0 / 3.0;
const DEVIATION_COEFFICIENT: f64 = 0.270_224_783_124_521_1;

#[derive(Debug, Clone)]
struct Layer {
    noise: ImprovedNoise,
    frequency: f64,
    amplitude: f32,
}

/// Vanilla's 26.3 normal-noise sampler.
#[derive(Debug, Clone)]
pub struct NormalNoise {
    layers: Box<[Layer]>,
    max_value: f64,
}

impl NormalNoise {
    #[must_use]
    /// Creates parity noise from a positional worldgen splitter.
    pub fn create(
        splitter: &RandomSplitter,
        noise_id: &str,
        first_octave: i32,
        amplitudes: &[f64],
    ) -> Self {
        let mut random = splitter.with_hash_of(&NameHash::new(noise_id));
        Self::create_from_random(&mut random, first_octave, amplitudes)
    }

    #[must_use]
    /// Creates parity noise from a vanilla random source.
    pub fn create_from_random(
        random: &mut RandomSource,
        first_octave: i32,
        amplitudes: &[f64],
    ) -> Self {
        let base_amplitude = parity_base_amplitude(first_octave, amplitudes);
        Self::create_from_random_with_params(
            random,
            first_octave,
            base_amplitude,
            amplitudes.len() as i32,
            true,
            amplitudes,
        )
    }

    #[must_use]
    /// Creates the legacy-Nether variant, whose octave sources are sequentially seeded.
    ///
    /// # Panics
    /// Panics if no octaves are provided or a positive octave is requested.
    pub fn create_legacy_nether_biome(
        random: &mut RandomSource,
        first_octave: i32,
        amplitudes: &[f64],
    ) -> Self {
        assert!(!amplitudes.is_empty(), "Need at least one octave");
        assert!(
            first_octave <= 0 && -first_octave >= amplitudes.len() as i32 - 1,
            "Positive octaves are disabled for legacy Nether noise"
        );
        let base_amplitude = parity_base_amplitude(first_octave, amplitudes);
        let octaves = build_octaves(
            first_octave,
            base_amplitude,
            amplitudes.len() as i32,
            true,
            amplitudes,
        );
        let target_amplitude = octaves
            .iter()
            .map(|octave| octave.amplitude.abs())
            .sum::<f64>();
        let value_factor =
            (normalization_factor(target_amplitude, &octaves) * base_amplitude) as f32;
        let mut layers = Vec::with_capacity(octaves.len() * 2);
        Self::append_legacy_layers(
            random,
            first_octave,
            amplitudes,
            1.0,
            value_factor,
            &mut layers,
        );
        Self::append_legacy_layers(
            random,
            first_octave,
            amplitudes,
            INPUT_FACTOR,
            value_factor,
            &mut layers,
        );
        let max_value = f64::from(
            layers
                .iter()
                .fold(0.0_f32, |value, layer| value + layer.amplitude.abs() * 2.0),
        );
        Self {
            layers: layers.into_boxed_slice(),
            max_value,
        }
    }

    fn append_legacy_layers(
        random: &mut RandomSource,
        first_octave: i32,
        amplitudes: &[f64],
        stack_frequency: f64,
        stack_amplitude: f32,
        layers: &mut Vec<Layer>,
    ) {
        let zero_index = (-first_octave) as usize;
        let mut noises = vec![None; amplitudes.len()];
        // LegacyFbmInitializer always constructs the zero octave, even when unused.
        let zero_noise = ImprovedNoise::new(random);
        if zero_index < noises.len() && amplitudes[zero_index] != 0.0 {
            noises[zero_index] = Some(zero_noise);
        }
        for index in (0..zero_index).rev() {
            if index < noises.len() && amplitudes[index] != 0.0 {
                noises[index] = Some(ImprovedNoise::new(random));
            } else {
                random.consume_count(262);
            }
        }
        let mut frequency = 2.0_f64.powi(first_octave);
        let mut amplitude = 2.0_f64.powi(amplitudes.len() as i32 - 1)
            / (2.0_f64.powi(amplitudes.len() as i32) - 1.0);
        for (noise, modifier) in noises.into_iter().zip(amplitudes) {
            if let Some(noise) = noise {
                layers.push(Layer {
                    noise,
                    frequency: frequency * stack_frequency,
                    amplitude: (amplitude * modifier) as f32 * stack_amplitude,
                });
            }
            frequency *= 2.0;
            amplitude /= 2.0;
        }
    }

    #[must_use]
    /// Creates current datapack noise from a positional worldgen splitter.
    pub fn create_with_params(
        splitter: &RandomSplitter,
        noise_id: &str,
        base_octave: i32,
        base_amplitude: f64,
        octave_count: i32,
        normalize: bool,
        amplitude_modifiers: &[f64],
    ) -> Self {
        let mut random = splitter.with_hash_of(&NameHash::new(noise_id));
        Self::create_from_random_with_params(
            &mut random,
            base_octave,
            base_amplitude,
            octave_count,
            normalize,
            amplitude_modifiers,
        )
    }

    #[must_use]
    /// Creates current datapack noise from a vanilla random source.
    pub fn create_from_random_with_params(
        random: &mut RandomSource,
        base_octave: i32,
        base_amplitude: f64,
        octave_count: i32,
        normalize: bool,
        amplitude_modifiers: &[f64],
    ) -> Self {
        let octaves = build_octaves(
            base_octave,
            base_amplitude,
            octave_count,
            normalize,
            amplitude_modifiers,
        );
        let target_amplitude = octaves
            .iter()
            .map(|octave| octave.amplitude.abs())
            .sum::<f64>();
        let normalization_factor = normalization_factor(target_amplitude, &octaves);

        let first_random = random.next_positional();
        let second_random = random.next_positional();
        let mut layers = Vec::with_capacity(octaves.len() * 2);
        for octave in octaves {
            let name = format!("octave_{}", octave.index);
            let mut first = first_random.with_hash_of(&NameHash::new(&name));
            let mut second = second_random.with_hash_of(&NameHash::new(&name));
            let amplitude = (normalization_factor * octave.amplitude) as f32;
            layers.push(Layer {
                noise: ImprovedNoise::new(&mut first),
                frequency: octave.frequency,
                amplitude,
            });
            layers.push(Layer {
                noise: ImprovedNoise::new(&mut second),
                frequency: octave.frequency * INPUT_FACTOR,
                amplitude,
            });
        }

        Self {
            layers: layers.into_boxed_slice(),
            max_value: target_amplitude * TARGET_DEVIATION * 6.0,
        }
    }

    #[inline]
    #[must_use]
    /// Samples the float-valued vanilla noise stack.
    pub fn get_value(&self, x: f64, y: f64, z: f64) -> f32 {
        self.layers.iter().fold(0.0_f32, |value, layer| {
            value
                + layer.amplitude
                    * layer.noise.noise(
                        x * layer.frequency,
                        y * layer.frequency,
                        z * layer.frequency,
                    )
        })
    }

    #[inline]
    #[must_use]
    /// Samples the float-valued vanilla noise stack with a fixed Y coordinate.
    pub fn get_value_xz(&self, x: f64, z: f64) -> f32 {
        self.layers.iter().fold(0.0_f32, |value, layer| {
            value
                + layer.amplitude
                    * layer
                        .noise
                        .noise_xz(x * layer.frequency, z * layer.frequency)
        })
    }

    #[inline]
    #[must_use]
    /// Samples the float-valued vanilla noise stack with a fixed Z coordinate.
    pub fn get_value_xy(&self, x: f64, y: f64) -> f32 {
        self.layers.iter().fold(0.0_f32, |value, layer| {
            value
                + layer.amplitude
                    * layer
                        .noise
                        .noise_xy(x * layer.frequency, y * layer.frequency)
        })
    }

    #[inline]
    #[must_use]
    /// Samples `N` `(x, 0.0, z)` points in SIMD with the same f32 accumulator as `get_value_xz`.
    pub fn get_value_xz_simd<const N: usize>(
        &self,
        xs: Simd<f64, N>,
        zs: Simd<f64, N>,
    ) -> Simd<f32, N> {
        let mut value = Simd::splat(0.0_f32);
        for layer in &self.layers {
            let freq = Simd::splat(layer.frequency);
            let noise = layer.noise.noise_xz_simd(xs * freq, zs * freq);
            value += Simd::splat(layer.amplitude) * noise;
        }
        value
    }

    #[inline]
    #[must_use]
    /// Samples `N` `(x, y, 0.0)` points in SIMD with the same f32 accumulator as `get_value_xy`.
    pub fn get_value_xy_simd<const N: usize>(
        &self,
        xs: Simd<f64, N>,
        ys: Simd<f64, N>,
    ) -> Simd<f32, N> {
        let mut value = Simd::splat(0.0_f32);
        for layer in &self.layers {
            let freq = Simd::splat(layer.frequency);
            let noise = layer.noise.noise_xy_simd(xs * freq, ys * freq);
            value += Simd::splat(layer.amplitude) * noise;
        }
        value
    }

    #[inline]
    #[must_use]
    /// Samples a SIMD Y column with the same f32 accumulator as `get_value`.
    pub fn get_value_y_simd<const N: usize>(
        &self,
        x: f64,
        ys: Simd<f64, N>,
        z: f64,
    ) -> Simd<f32, N> {
        let mut value = Simd::splat(0.0_f32);
        for layer in &self.layers {
            let noise = layer.noise.noise_y_simd(
                x * layer.frequency,
                ys * Simd::splat(layer.frequency),
                z * layer.frequency,
            );
            value += Simd::splat(layer.amplitude) * noise;
        }
        value
    }

    #[inline]
    #[must_use]
    /// Returns the vanilla sampler's conservative range bound.
    pub const fn max_value(&self) -> f64 {
        self.max_value
    }
}

#[derive(Debug, Clone, Copy)]
struct Octave {
    index: i32,
    frequency: f64,
    amplitude: f64,
}

fn build_octaves(
    base_octave: i32,
    base_amplitude: f64,
    octave_count: i32,
    normalize: bool,
    amplitude_modifiers: &[f64],
) -> Vec<Octave> {
    let mut frequency = 2.0_f64.powi(base_octave);
    let mut amplitude = base_amplitude;
    if normalize {
        amplitude *= normalization_constant(octave_count);
    }

    let mut octaves = Vec::with_capacity(octave_count as usize);
    for index in 0..octave_count {
        let modifier = amplitude_modifiers
            .get(index as usize)
            .copied()
            .unwrap_or(1.0);
        if modifier != 0.0 {
            octaves.push(Octave {
                index: base_octave + index,
                frequency,
                amplitude: amplitude * modifier,
            });
        }
        frequency *= 2.0;
        amplitude *= 0.5;
    }
    octaves
}

fn normalization_constant(octave_count: i32) -> f64 {
    2.0_f64.powi(octave_count - 1) / (2.0_f64.powi(octave_count) - 1.0)
}

fn normalization_factor(target_amplitude: f64, octaves: &[Octave]) -> f64 {
    let variance = octaves
        .iter()
        .map(|octave| (DEVIATION_COEFFICIENT * octave.amplitude.abs()).powi(2))
        .sum::<f64>();
    if variance == 0.0 {
        return 0.0;
    }
    target_amplitude * TARGET_DEVIATION / (variance.sqrt() * 2.0_f64.sqrt())
}

fn parity_normalization_factor(base_amplitude: f64, amplitudes: &[f64]) -> f64 {
    let mut range = None;
    for (index, amplitude) in amplitudes.iter().enumerate() {
        if *amplitude != 0.0 {
            range = Some(match range {
                Some((first, _)) => (first, index as i32),
                None => (index as i32, index as i32),
            });
        }
    }
    let Some((first, last)) = range else {
        return 0.0;
    };
    base_amplitude * 0.5 * TARGET_DEVIATION / (0.1 * (1.0 + 1.0 / f64::from(last - first + 1)))
}

fn parity_base_amplitude(first_octave: i32, amplitudes: &[f64]) -> f64 {
    if amplitudes.is_empty() {
        return 1.0;
    }
    let octaves = build_octaves(first_octave, 1.0, amplitudes.len() as i32, true, amplitudes);
    let target_amplitude = octaves
        .iter()
        .map(|octave| octave.amplitude.abs())
        .sum::<f64>();
    let new_factor = normalization_factor(target_amplitude, &octaves);
    if new_factor == 0.0 {
        return 1.0;
    }
    parity_normalization_factor(1.0, amplitudes) / new_factor
}

#[cfg(test)]
mod tests {
    use std::simd::{f64x4, f64x8};

    use super::*;
    use crate::random::{RandomSource, legacy_random::LegacyRandom};

    #[test]
    fn zero_axis_helpers_match_full_noise() {
        let samples = [
            (0.0, -0.0),
            (1.25, -30.75),
            (-1000.0, 4096.5),
            (33_554_431.5, -33_554_432.25),
            (-0.000_000_1, 0.000_000_1),
        ];
        for seed in [0, 42, 98_765] {
            for amplitudes in [&[1.0, 0.0, 1.0, 1.0, 0.5][..], &[0.0; 5][..]] {
                let mut random = RandomSource::Legacy(LegacyRandom::from_seed(seed));
                let noise = NormalNoise::create_from_random(&mut random, -6, amplitudes);
                for (a, b) in samples {
                    assert_eq!(
                        noise.get_value_xz(a, b).to_bits(),
                        noise.get_value(a, 0.0, b).to_bits(),
                        "XZ: seed={seed}, ({a}, {b})"
                    );
                    assert_eq!(
                        noise.get_value_xy(a, b).to_bits(),
                        noise.get_value(a, b, 0.0).to_bits(),
                        "XY: seed={seed}, ({a}, {b})"
                    );
                }
            }
        }
    }

    #[test]
    fn value_y_simd_matches_scalar_f32_lanes() {
        let mut random = RandomSource::Legacy(LegacyRandom::from_seed(42));
        let noise = NormalNoise::create_from_random(&mut random, -7, &[1.0, 1.0, 1.0]);
        let x = 123.25;
        let z = -456.75;
        let ys4 = [0.0, 64.5, -12.25, 255.75];
        let simd4 = noise.get_value_y_simd(x, f64x4::from_array(ys4), z);

        for (lane, y) in ys4.into_iter().enumerate() {
            assert_eq!(simd4[lane].to_bits(), noise.get_value(x, y, z).to_bits());
        }

        let ys8 = [0.0, 64.5, -12.25, 255.75, -64.0, 1.25, 320.0, 4096.5];
        let simd8 = noise.get_value_y_simd(x, f64x8::from_array(ys8), z);
        for (lane, y) in ys8.into_iter().enumerate() {
            assert_eq!(simd8[lane].to_bits(), noise.get_value(x, y, z).to_bits());
        }
    }

    #[test]
    fn value_xz_xy_simd_matches_scalar_f32_lanes() {
        let mut random = RandomSource::Legacy(LegacyRandom::from_seed(42));
        let noise = NormalNoise::create_from_random(&mut random, -7, &[1.0, 1.0, 1.0]);
        let xs = [0.0, 64.5, -12.25, 255.75];
        let zs = [-456.75, 12.0, 1024.5, -0.25];
        let xz = noise.get_value_xz_simd(f64x4::from_array(xs), f64x4::from_array(zs));
        let xy = noise.get_value_xy_simd(f64x4::from_array(xs), f64x4::from_array(zs));
        for lane in 0..4 {
            assert_eq!(
                xz[lane].to_bits(),
                noise.get_value_xz(xs[lane], zs[lane]).to_bits()
            );
            assert_eq!(
                xy[lane].to_bits(),
                noise.get_value_xy(xs[lane], zs[lane]).to_bits()
            );
        }
    }
}
