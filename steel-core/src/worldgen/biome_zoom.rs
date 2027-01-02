//! Vanilla's randomized zoom from quart biomes to block biomes.

use std::array;
use std::simd::cmp::SimdPartialOrd;
use std::simd::{Select, f64x4, i64x4};

use glam::{DVec3, IVec3};
use smallvec::{SmallVec, smallvec};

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
/// Stack-allocated count array limit for the direct palette-index cell fast path.
const DIRECT_COUNT_LIMIT: usize = 16;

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
#[cfg(any(test, feature = "benchmark-support"))]
pub(crate) fn fill_block_biomes(
    chunk: &Chunk,
    biome_zoom_seed: i64,
    noise_biome: impl Fn(IVec3) -> u16,
) {
    let uniform = vec![None; chunk.sections().sections.len()];
    fill_block_biomes_with_uniform(chunk, biome_zoom_seed, &uniform, noise_biome);
}

/// Fills the block biomes of `chunk`, directly writing sections already proven
/// uniform across their 3×3×3 quart neighborhood without gathering quart layers.
pub(crate) fn fill_block_biomes_with_uniform(
    chunk: &Chunk,
    biome_zoom_seed: i64,
    uniform_sections: &[Option<u16>],
    noise_biome: impl Fn(IVec3) -> u16,
) {
    let sections = &chunk.sections().sections;
    debug_assert_eq!(sections.len(), uniform_sections.len());

    if uniform_sections.iter().all(Option::is_some) {
        for (section, uniform) in sections.iter().zip(uniform_sections) {
            if let Some(biome) = *uniform {
                section.write().biomes = BiomePalette::Homogeneous(biome);
            }
        }
        chunk.mark_dirty();
        return;
    }

    let layer_count = sections.len() * QUARTS_PER_SECTION + 2;
    let mut needed_layers: SmallVec<[bool; 128]> = smallvec![false; layer_count];
    for (section_index, uniform) in uniform_sections.iter().enumerate() {
        if uniform.is_none() {
            let first_layer = section_index * QUARTS_PER_SECTION;
            needed_layers[first_layer..first_layer + SECTION_QUARTS_WITH_MARGIN].fill(true);
        }
    }

    let quarts = ChunkQuarts::new(chunk, &needed_layers, noise_biome);
    let mut indices =
        Box::new([[[0_u16; BiomePalette::SIZE]; BiomePalette::SIZE]; BiomePalette::SIZE]);
    let mut fiddles = SectionFiddles::new(biome_zoom_seed);
    for (section_index, (section, uniform)) in sections.iter().zip(uniform_sections).enumerate() {
        let biomes = match *uniform {
            Some(biome) => BiomePalette::Homogeneous(biome),
            None => quarts
                .section(section_index)
                .zoom(&mut fiddles, &mut indices),
        };
        section.write().biomes = biomes;
    }
    chunk.mark_dirty();
}

/// Quart biomes of one Y, indexed by Z, then X.
type QuartLayer = [[u16; SECTION_QUARTS_WITH_MARGIN]; SECTION_QUARTS_WITH_MARGIN];

/// Quart biomes of one chunk and the margin its block biomes depend on.
struct ChunkQuarts {
    /// World position of the first margin quart.
    min_quart: IVec3,
    layers: Box<[QuartLayer]>,
}

impl ChunkQuarts {
    fn new(chunk: &Chunk, needed_layers: &[bool], noise_biome: impl Fn(IVec3) -> u16) -> Self {
        let pos = chunk.pos();
        let min_block = IVec3::new(
            SectionPos::section_to_block_coord(pos.0.x, 0),
            chunk.min_y(),
            SectionPos::section_to_block_coord(pos.0.y, 0),
        );
        let min_quart = (min_block >> 2) - 1;
        let layers = needed_layers
            .iter()
            .enumerate()
            .map(|(y, &needed)| {
                if !needed {
                    return [[0; SECTION_QUARTS_WITH_MARGIN]; SECTION_QUARTS_WITH_MARGIN];
                }
                array::from_fn(|z| {
                    array::from_fn(|x| {
                        noise_biome(min_quart + IVec3::new(x as i32, y as i32, z as i32))
                    })
                })
            })
            .collect();
        Self { min_quart, layers }
    }

    fn section(&self, section_index: usize) -> SectionQuarts<'_> {
        let first_layer = section_index * QUARTS_PER_SECTION;
        SectionQuarts {
            min_quart: self.min_quart + IVec3::new(0, first_layer as i32, 0),
            layers: &self.layers[first_layer..first_layer + SECTION_QUARTS_WITH_MARGIN],
        }
    }
}

/// Quart biomes of one section and the margin its block biomes depend on.
struct SectionQuarts<'a> {
    /// World position of the first margin quart.
    min_quart: IVec3,
    layers: &'a [QuartLayer],
}

impl SectionQuarts<'_> {
    const fn biome(&self, quart: IVec3) -> u16 {
        self.layers[quart.y as usize][quart.z as usize][quart.x as usize]
    }

    fn zoom(
        &self,
        fiddles: &mut SectionFiddles,
        indices: &mut [[[u16; BiomePalette::SIZE]; BiomePalette::SIZE]; BiomePalette::SIZE],
    ) -> BiomePalette {
        // Vanilla seeds the palette with the section's own first quart, not the margin's.
        let first = self.biome(IVec3::ONE);
        let biomes = self.layers.as_flattened().as_flattened();
        #[expect(
            clippy::needless_bitwise_bool,
            reason = "stopping early would keep the comparison from vectorizing"
        )]
        let is_uniform = biomes
            .iter()
            .fold(true, |uniform, &biome| uniform & (biome == first));
        if is_uniform {
            return BiomePalette::Homogeneous(first);
        }

        let mut seen = SmallVec::<[u16; 16]>::new();
        for &biome in biomes {
            if !seen.contains(&biome) {
                seen.push(biome);
            }
        }
        let possible_biomes = seen.len();
        fiddles.prepare_section(self.min_quart);
        let mut palette = BiomePaletteBuilder::new(first);
        // Palette IDs are assigned in write order and sent to clients, so cells and the blocks
        // in them must be visited in vanilla's X, Z, Y order.
        for x in 0..CELLS_PER_SECTION as i32 {
            for z in 0..CELLS_PER_SECTION as i32 {
                for y in 0..CELLS_PER_SECTION as i32 {
                    self.fill_cell(IVec3::new(x, y, z), fiddles, &mut palette, indices);
                }
            }
        }
        palette.finish(indices, possible_biomes)
    }

    /// Fills the blocks whose biome is interpolated between the eight quarts above `cell`.
    fn fill_cell(
        &self,
        cell: IVec3,
        fiddles: &mut SectionFiddles,
        palette: &mut BiomePaletteBuilder,
        indices: &mut [[[u16; BiomePalette::SIZE]; BiomePalette::SIZE]; BiomePalette::SIZE],
    ) {
        let cell_min = cell * BLOCKS_PER_QUART - HALF_QUART;
        let from = cell_min.max(IVec3::ZERO);
        let to = (cell_min + BLOCKS_PER_QUART).min(IVec3::splat(BiomePalette::SIZE as i32));

        let corners: [u16; CORNER_COUNT] =
            array::from_fn(|corner| self.biome(cell + corner_offset(corner)));
        if corners == [corners[0]; CORNER_COUNT] {
            let count = (to - from).element_product() as u16;
            let index = palette.index_for_blocks(corners[0], count);
            for plane in &mut indices[from.y as usize..to.y as usize] {
                for row in &mut plane[from.z as usize..to.z as usize] {
                    row[from.x as usize..to.x as usize].fill(index);
                }
            }
            return;
        }

        let x_start = (from.x - cell_min.x) as usize;
        let x_end = (to.x - cell_min.x) as usize;
        let y_start = (from.y - cell_min.y) as usize;
        let y_end = (to.y - cell_min.y) as usize;
        let z_start = (from.z - cell_min.z) as usize;
        let z_end = (to.z - cell_min.z) as usize;

        // When all eight corners already have palette indices, no block in this cell can
        // introduce a new palette entry, so we can emit palette indices directly in contiguous
        // X-row order without the temporary 4×4×4 buffer or per-block palette lookups.
        let palette_len = palette.len();
        if palette_len <= DIRECT_COUNT_LIMIT
            && let Some(corner_indices) = palette.try_map_corners(corners)
        {
            let nearest = CellCorners::new(corner_indices, |corner| {
                fiddles.get(cell + corner_offset(corner))
            });
            let mut counts = [0_u16; DIRECT_COUNT_LIMIT];
            for local_y in y_start..y_end {
                let plane = &mut indices[(cell_min.y + local_y as i32) as usize];
                for local_z in z_start..z_end {
                    let row = nearest.row(local_y, local_z);
                    let src = &row[x_start..x_end];
                    let dst = &mut plane[(cell_min.z + local_z as i32) as usize]
                        [from.x as usize..to.x as usize];
                    dst.copy_from_slice(src);
                    for &idx in src {
                        counts[usize::from(idx)] += 1;
                    }
                }
            }
            palette.add_counts(&counts[..palette_len]);
            return;
        }

        let nearest = CellCorners::new(corners, |corner| fiddles.get(cell + corner_offset(corner)));
        // Only compute rows within the clipped [from..to] block range of this section.
        let mut biomes: CellBiomes = [[[0; BLOCKS_PER_QUART as usize]; BLOCKS_PER_QUART as usize];
            BLOCKS_PER_QUART as usize];
        for (y, plane) in biomes.iter_mut().enumerate().take(y_end).skip(y_start) {
            for (z, row) in plane.iter_mut().enumerate().take(z_end).skip(z_start) {
                *row = nearest.row(y, z);
            }
        }
        for x in from.x..to.x {
            let local_x = (x - cell_min.x) as usize;
            for z in from.z..to.z {
                let local_z = (z - cell_min.z) as usize;
                for y in from.y..to.y {
                    let local_y = (y - cell_min.y) as usize;
                    indices[y as usize][z as usize][x as usize] =
                        palette.index_for_blocks(biomes[local_y][local_z][local_x], 1);
                }
            }
        }
    }
}

/// Block biomes of one interpolation cell, indexed by Y, then Z, then X.
type CellBiomes =
    [[[u16; BLOCKS_PER_QUART as usize]; BLOCKS_PER_QUART as usize]; BLOCKS_PER_QUART as usize];

const FIDDLE_LAYER_SIZE: usize = SECTION_QUARTS_WITH_MARGIN * SECTION_QUARTS_WITH_MARGIN;

/// Fiddles of one section's quarts. Only quarts next to another biome are ever computed.
/// Reused across sections of a chunk, shifting the two shared boundary Y layers on consecutive sections.
struct SectionFiddles {
    biome_zoom_seed: i64,
    min_quart: IVec3,
    initialized: bool,
    /// One bit per `(z * 6 + x)` quart in each Y layer.
    present: [u64; SECTION_QUARTS_WITH_MARGIN],
    /// Indexed by Y, then `z * 6 + x`.
    fiddles: [[DVec3; FIDDLE_LAYER_SIZE]; SECTION_QUARTS_WITH_MARGIN],
}

impl SectionFiddles {
    const fn new(biome_zoom_seed: i64) -> Self {
        Self {
            biome_zoom_seed,
            min_quart: IVec3::ZERO,
            initialized: false,
            present: [0; SECTION_QUARTS_WITH_MARGIN],
            fiddles: [[DVec3::ZERO; FIDDLE_LAYER_SIZE]; SECTION_QUARTS_WITH_MARGIN],
        }
    }

    fn prepare_section(&mut self, min_quart: IVec3) {
        if self.initialized
            && self.min_quart.x == min_quart.x
            && self.min_quart.z == min_quart.z
            && self.min_quart.y + QUARTS_PER_SECTION as i32 == min_quart.y
        {
            self.present[0] = self.present[QUARTS_PER_SECTION];
            self.present[1] = self.present[QUARTS_PER_SECTION + 1];
            self.present[2..].fill(0);
            self.fiddles[0] = self.fiddles[QUARTS_PER_SECTION];
            self.fiddles[1] = self.fiddles[QUARTS_PER_SECTION + 1];
        } else {
            self.present = [0; SECTION_QUARTS_WITH_MARGIN];
        }
        self.min_quart = min_quart;
        self.initialized = true;
    }

    #[inline]
    fn get(&mut self, quart: IVec3) -> DVec3 {
        let y = quart.y as usize;
        let xz = quart.z as usize * SECTION_QUARTS_WITH_MARGIN + quart.x as usize;
        let bit = 1_u64 << xz;
        if self.present[y] & bit == 0 {
            self.fiddles[y][xz] = quart_fiddle(self.biome_zoom_seed, self.min_quart + quart);
            self.present[y] |= bit;
        }
        self.fiddles[y][xz]
    }
}

/// The corners of an interpolation cell, with their squared distance to each block per axis.
struct CellCorners {
    biomes: [u16; CORNER_COUNT],
    x: [f64x4; CORNER_COUNT],
    y: [f64x4; CORNER_COUNT],
    z: [f64x4; CORNER_COUNT],
}

impl CellCorners {
    /// Distance of each block in a cell from the cell's lowest quart, in quarts.
    const FRACTIONS: f64x4 = f64x4::from_array([0.0, 0.25, 0.5, 0.75]);

    fn new(biomes: [u16; CORNER_COUNT], mut fiddle: impl FnMut(usize) -> DVec3) -> Self {
        let fiddles: [DVec3; CORNER_COUNT] = array::from_fn(&mut fiddle);
        let squared = |axis: usize| {
            array::from_fn(|corner| {
                let offset = f64::from(corner_offset(corner)[axis]);
                let delta =
                    Self::FRACTIONS - f64x4::splat(offset) + f64x4::splat(fiddles[corner][axis]);
                delta * delta
            })
        };
        Self {
            biomes,
            x: squared(0),
            y: squared(1),
            z: squared(2),
        }
    }

    /// Biomes of the four blocks along X at `y` and `z` in the cell.
    fn row(&self, y: usize, z: usize) -> [u16; BLOCKS_PER_QUART as usize] {
        let mut nearest_distance = f64x4::splat(f64::INFINITY);
        let mut nearest = i64x4::splat(0);
        for corner in 0..CORNER_COUNT {
            // Vanilla's summation order, which decides near ties.
            let distance =
                self.x[corner] + f64x4::splat(self.y[corner][y]) + f64x4::splat(self.z[corner][z]);
            let is_nearer = nearest_distance.simd_gt(distance);
            nearest_distance = is_nearer.select(distance, nearest_distance);
            nearest = is_nearer.select(i64x4::splat(i64::from(self.biomes[corner])), nearest);
        }
        nearest.to_array().map(|biome| biome as u16)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Weak;

    use steel_registry::init_vanilla_registry;
    use steel_utils::ChunkPos;

    use super::*;
    use crate::chunk::section::{ChunkSection, Sections};

    const SEED: i64 = -7_263_481_905_126_734;
    const MIN_Y: i32 = -32;
    const SECTION_COUNT: usize = 4;

    /// Vanilla's `CachedChunkBiomeResolver.getBiome`, one block at a time.
    fn vanilla_biome(pos: IVec3, noise_biome: impl Fn(IVec3) -> u16) -> u16 {
        let shifted = pos - HALF_QUART;
        let cell = shifted >> 2;
        let fraction = (shifted & (BLOCKS_PER_QUART - 1)).as_dvec3() / f64::from(BLOCKS_PER_QUART);
        let corner = nearest_corner(|corner| {
            let offset = corner_offset(corner);
            let delta = fraction - offset.as_dvec3() + quart_fiddle(SEED, cell + offset);
            delta.x * delta.x + delta.y * delta.y + delta.z * delta.z
        });
        noise_biome(cell + corner_offset(corner))
    }

    fn assert_matches_vanilla(noise_biome: impl Fn(IVec3) -> u16) {
        init_vanilla_registry();
        let chunk_pos = ChunkPos::new(-3, 5);
        let sections = (0..SECTION_COUNT).map(|_| ChunkSection::new_empty());
        let height = (SECTION_COUNT * BiomePalette::SIZE) as i32;
        let chunk = Chunk::new(
            Sections::from_owned(sections.collect()),
            chunk_pos,
            MIN_Y,
            height,
            Weak::new(),
        );
        fill_block_biomes(&chunk, SEED, &noise_biome);

        let min = IVec3::new(chunk_pos.0.x * 16, MIN_Y, chunk_pos.0.y * 16);
        for y in 0..height {
            for z in 0..BiomePalette::SIZE as i32 {
                for x in 0..BiomePalette::SIZE as i32 {
                    let pos = min + IVec3::new(x, y, z);
                    assert_eq!(
                        chunk.biome_id(BlockPos(pos)),
                        vanilla_biome(pos, &noise_biome),
                        "biome at {pos}"
                    );
                }
            }
        }

        for (section_index, section) in chunk.sections().sections.iter().enumerate() {
            let BiomePalette::Heterogeneous(biomes) = &section.read().biomes else {
                continue;
            };
            let section_min = min + IVec3::new(0, (section_index * BiomePalette::SIZE) as i32, 0);
            let palette: Vec<u16> = biomes.palette().iter().map(|&(biome, _)| biome).collect();
            assert_eq!(
                palette,
                vanilla_palette(section_min, &noise_biome),
                "palette order of section {section_index}"
            );
        }
    }

    /// Biomes in the order vanilla's `CachedChunkBiomeResolver.fillSection` first writes them.
    fn vanilla_palette(section_min: IVec3, noise_biome: impl Fn(IVec3) -> u16) -> Vec<u16> {
        let mut palette = vec![noise_biome(section_min >> 2)];
        let size = BiomePalette::SIZE as i32;
        let blocks_of = |cell: i32| {
            let start = cell * BLOCKS_PER_QUART - HALF_QUART;
            start.max(0)..(start + BLOCKS_PER_QUART).min(size)
        };
        let cells = CELLS_PER_SECTION as i32;
        // Cells in X, Z, Y order, then the blocks of each in the same order.
        let blocks = (0..cells.pow(3)).flat_map(|cell| {
            let (cell_x, cell_z, cell_y) =
                (cell / cells.pow(2), cell / cells % cells, cell % cells);
            blocks_of(cell_x).flat_map(move |x| {
                blocks_of(cell_z)
                    .flat_map(move |z| blocks_of(cell_y).map(move |y| IVec3::new(x, y, z)))
            })
        });
        for block in blocks {
            let biome = vanilla_biome(section_min + block, &noise_biome);
            if !palette.contains(&biome) {
                palette.push(biome);
            }
        }
        palette
    }

    #[test]
    fn block_biomes_match_vanilla_when_every_quart_differs() {
        assert_matches_vanilla(|quart| {
            let hash = quart.x.wrapping_mul(31) ^ quart.y.wrapping_mul(17) ^ quart.z;
            hash.rem_euclid(64) as u16
        });
    }

    #[test]
    fn block_biomes_match_vanilla_around_a_biome_border() {
        assert_matches_vanilla(|quart| u16::from(quart.x + quart.y + quart.z > 9));
    }
}
