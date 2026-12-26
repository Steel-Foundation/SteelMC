//! Vanilla's randomized zoom from quart biomes to block biomes.

use std::array;
use std::simd::{cmp::SimdPartialEq, f64x8, num::SimdFloat};

use glam::{DVec3, IVec3};
use rustc_hash::FxHashSet;

use steel_math::length_squared;
use steel_utils::{BlockPos, SectionPos};

use crate::chunk::Chunk;
use crate::chunk::paletted_container::{BiomePalette, BiomePaletteBuilder, NoiseBiomePalette};

const BLOCKS_PER_QUART: i32 = 4;
/// Block biomes are interpolated between quart centers.
const HALF_QUART: i32 = BLOCKS_PER_QUART / 2;
const QUARTS_PER_SECTION: usize = NoiseBiomePalette::SIZE;
/// Quarts read per axis for one section, with a margin of one on each side.
const SECTION_QUARTS_WITH_MARGIN: usize = QUARTS_PER_SECTION + 2;
/// Interpolation cells touching one section per axis.
const CELLS_PER_SECTION: usize = QUARTS_PER_SECTION + 1;
const CORNER_COUNT: usize = 8;

/// Vanilla's `LinearCongruentialGenerator.next()`.
const fn next_fiddle_seed(seed: i64, addend: i64) -> i64 {
    seed.wrapping_mul(
        seed.wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407),
    )
    .wrapping_add(addend)
}

fn fiddle_value(seed: i64) -> f64 {
    let uniform = ((seed >> 24).rem_euclid(1024)) as f64 / 1024.0;
    (uniform - 0.5) * 0.9
}

/// Random offset of a quart's center.
fn quart_fiddle(biome_zoom_seed: i64, quart: IVec3) -> DVec3 {
    let mut seed = biome_zoom_seed;
    for addend in [quart.x, quart.y, quart.z, quart.x, quart.y, quart.z] {
        seed = next_fiddle_seed(seed, i64::from(addend));
    }
    let x = fiddle_value(seed);
    seed = next_fiddle_seed(seed, biome_zoom_seed);
    let y = fiddle_value(seed);
    seed = next_fiddle_seed(seed, biome_zoom_seed);
    DVec3::new(x, y, fiddle_value(seed))
}

/// Offset of an interpolation cell's corner from its lowest quart.
const fn corner_offset(corner: usize) -> IVec3 {
    IVec3::new(
        (corner >> 2 & 1) as i32,
        (corner >> 1 & 1) as i32,
        (corner & 1) as i32,
    )
}

/// Returns the first corner with the smallest distance.
fn nearest_corner(mut distance: impl FnMut(usize) -> f64) -> usize {
    let mut nearest = 0;
    let mut nearest_distance = f64::INFINITY;
    for corner in 0..CORNER_COUNT {
        let distance = distance(corner);
        if nearest_distance > distance {
            nearest = corner;
            nearest_distance = distance;
        }
    }
    nearest
}

/// Selects the quart whose biome applies at `pos`, for positions without a generated chunk.
pub(crate) fn fuzzed_biome_quart_position(biome_zoom_seed: i64, pos: BlockPos) -> IVec3 {
    let shifted = pos.0 - HALF_QUART;
    let cell = shifted >> 2;
    let fraction = (shifted & (BLOCKS_PER_QUART - 1)).as_dvec3() / f64::from(BLOCKS_PER_QUART);

    let corner = nearest_corner(|corner| {
        let offset = corner_offset(corner);
        let delta = fraction - offset.as_dvec3() + quart_fiddle(biome_zoom_seed, cell + offset);
        length_squared(delta.z, delta.y, delta.x)
    });
    cell + corner_offset(corner)
}

/// Fills the block biomes of `chunk` from the quart biomes of it and its neighbors.
pub(crate) fn fill_block_biomes(
    chunk: &Chunk,
    biome_zoom_seed: i64,
    noise_biome: impl Fn(IVec3) -> u16,
) {
    let pos = chunk.pos();
    for (section_index, section) in chunk.sections().sections.iter().enumerate() {
        let section_min = IVec3::new(
            SectionPos::section_to_block_coord(pos.0.x, 0),
            chunk.min_y() + (section_index * BiomePalette::SIZE) as i32,
            SectionPos::section_to_block_coord(pos.0.y, 0),
        );
        let quarts = SectionQuarts::new(section_min, &noise_biome);
        section.write().biomes = quarts.zoom(biome_zoom_seed);
    }
    chunk.mark_dirty();
}

/// Quart biomes of one section and the margin its block biomes depend on.
struct SectionQuarts {
    /// World position of the first margin quart.
    min_quart: IVec3,
    /// Indexed by X, then Z, then Y.
    biomes: [[[u16; SECTION_QUARTS_WITH_MARGIN]; SECTION_QUARTS_WITH_MARGIN];
        SECTION_QUARTS_WITH_MARGIN],
}

impl SectionQuarts {
    fn new(section_min: IVec3, noise_biome: &impl Fn(IVec3) -> u16) -> Self {
        let min_quart = (section_min >> 2) - 1;
        let biomes = array::from_fn(|x| {
            array::from_fn(|z| {
                array::from_fn(|y| {
                    noise_biome(min_quart + IVec3::new(x as i32, y as i32, z as i32))
                })
            })
        });
        Self { min_quart, biomes }
    }

    const fn biome(&self, quart: IVec3) -> u16 {
        self.biomes[quart.x as usize][quart.z as usize][quart.y as usize]
    }

    fn zoom(&self, biome_zoom_seed: i64) -> BiomePalette {
        let first = self.biome(IVec3::ONE);
        let biomes = self.biomes.as_flattened().as_flattened();

        if biomes.iter().all(|&biome| biome == first) {
            return BiomePalette::Homogeneous(first);
        }

        let possible_biomes = biomes.iter().copied().collect::<FxHashSet<_>>().len();
        let mut palette = BiomePaletteBuilder::new(first);
        let mut indices =
            Box::new([[[0; BiomePalette::SIZE]; BiomePalette::SIZE]; BiomePalette::SIZE]);

        for x in 0..CELLS_PER_SECTION as i32 {
            for z in 0..CELLS_PER_SECTION as i32 {
                for y in 0..CELLS_PER_SECTION as i32 {
                    self.fill_cell(
                        biome_zoom_seed,
                        IVec3::new(x, y, z),
                        &mut palette,
                        &mut indices,
                    );
                }
            }
        }

        palette.finish(&indices, possible_biomes)
    }

    /// Fills the blocks whose biome is interpolated between the eight quarts above `cell`.
    fn fill_cell(
        &self,
        biome_zoom_seed: i64,
        cell: IVec3,
        palette: &mut BiomePaletteBuilder,
        indices: &mut [[[u16; BiomePalette::SIZE]; BiomePalette::SIZE]; BiomePalette::SIZE],
    ) {
        let cell_min = cell * BLOCKS_PER_QUART - HALF_QUART;
        let from = cell_min.max(IVec3::ZERO);
        let to = (cell_min + BLOCKS_PER_QUART).min(IVec3::splat(BiomePalette::SIZE as i32));

        let corners: [u16; CORNER_COUNT] =
            array::from_fn(|corner| self.biome(cell + corner_offset(corner)));

        if corners.iter().all(|&biome| biome == corners[0]) {
            let count = (to - from).element_product() as u16;
            let index = palette.index_for_blocks(corners[0], count);

            for plane in &mut indices[from.y as usize..to.y as usize] {
                for row in &mut plane[from.z as usize..to.z as usize] {
                    row[from.x as usize..to.x as usize].fill(index);
                }
            }

            return;
        }

        let fiddled_corners: [DVec3; CORNER_COUNT] = array::from_fn(|corner| {
            quart_fiddle(
                biome_zoom_seed,
                self.min_quart + cell + corner_offset(corner),
            )
        });

        // The blocks in one interpolation cell share the same per-axis distances.
        let [x_distances, y_distances, z_distances] = array::from_fn(|axis| {
            array::from_fn::<_, { BLOCKS_PER_QUART as usize }, _>(|step| {
                let fraction = step as f64 / f64::from(BLOCKS_PER_QUART);
                f64x8::from_array(array::from_fn(|corner| {
                    let delta = fraction - f64::from(corner_offset(corner)[axis])
                        + fiddled_corners[corner][axis];
                    delta * delta
                }))
            })
        });

        for x in from.x..to.x {
            let x_dist = x_distances[(x - cell_min.x) as usize];
            for z in from.z..to.z {
                let z_dist = z_distances[(z - cell_min.z) as usize];
                for y in from.y..to.y {
                    let y_dist = y_distances[(y - cell_min.y) as usize];
                    let distances = (x_dist + y_dist) + z_dist;
                    let min = f64x8::splat(distances.reduce_min());
                    // The lowest matching lane keeps the first corner on ties.
                    let corner = distances.simd_eq(min).to_bitmask().trailing_zeros() as usize;

                    indices[y as usize][z as usize][x as usize] =
                        palette.index_for_blocks(corners[corner], 1);
                }
            }
        }
    }
}
