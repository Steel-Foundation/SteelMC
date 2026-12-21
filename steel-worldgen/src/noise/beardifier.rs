//! Beardifier: terrain density modification around structure pieces.
//!
//! Matches vanilla's `Beardifier` class. Modifies block-level terrain density
//! using a gaussian kernel falloff around rigid structure pieces and jigsaw junctions.
//! This creates the terrain adaptation effects like carving out space for villages
//! or burying ancient cities.

use std::{ops::RangeInclusive, sync::LazyLock};

use glam::IVec3;

use steel_math::{length_squared, map_clamped};
use steel_registry::structure::TerrainAdjustment;
use steel_registry::template_pool::Projection;
use steel_utils::BoundingBox;

use crate::structure::StructureStart;
use crate::structure::jigsaw::JigsawJunction;

/// A rigid structure piece that modifies terrain density.
#[derive(Debug)]
struct Rigid {
    bounding_box: BoundingBox,
    terrain_adjustment: TerrainAdjustment,
    ground_level_delta: i32,
}

const KERNEL_RADIUS: i32 = 12;
const KERNEL_SIZE: usize = 24;
const KERNEL_TOTAL: usize = KERNEL_SIZE * KERNEL_SIZE * KERNEL_SIZE; // 13824
const BURY_RADIUS: i32 = 6;
const SCALED_BURY_RADIUS: i32 = 2 * BURY_RADIUS;

/// Pre-computed gaussian beard kernel.
/// Layout: `[z][x][y]` where indices go from 0..24, representing offsets -12..+11.
static BEARD_KERNEL: LazyLock<[f32; KERNEL_TOTAL]> = LazyLock::new(|| {
    let mut kernel = [0.0f32; KERNEL_TOTAL];
    for zi in 0..KERNEL_SIZE {
        let dz = zi as i32 - KERNEL_RADIUS;
        for xi in 0..KERNEL_SIZE {
            let dx = xi as i32 - KERNEL_RADIUS;
            for yi in 0..KERNEL_SIZE {
                let dy = yi as i32 - KERNEL_RADIUS;
                // dy + 0.5 matches vanilla's computeBeardContribution(int, int, int)
                let dy_f = f64::from(dy) + 0.5;
                let dist_sq = f64::from(dx * dx) + dy_f * dy_f + f64::from(dz * dz);
                let value = (-dist_sq / 16.0).exp();
                kernel[zi * KERNEL_SIZE * KERNEL_SIZE + xi * KERNEL_SIZE + yi] = value as f32;
            }
        }
    }
    kernel
});

/// Vanilla's `Mth.fastInvSqrt` — the Quake III fast inverse square root, ported exactly.
#[inline]
fn fast_inv_sqrt(x: f64) -> f64 {
    let xhalf = 0.5f64 * x;
    let i = f64::to_bits(x) as i64;
    let i = 0x5FE6_EB50_C7B5_37A9_i64 - (i >> 1);
    let mut x = f64::from_bits(i as u64);
    x *= 1.5f64 - xhalf * x * x;
    x
}

#[inline]
fn is_in_kernel_range(index: i32) -> bool {
    (0..KERNEL_SIZE as i32).contains(&index)
}

/// Computes the beard density contribution for a point near a structure piece.
///
/// `dx`, `dy`, `dz` are the distances from the query point to the piece for kernel lookup.
/// `y_to_ground` is the vertical distance from query point to the piece's ground level.
fn get_beard_contribution(dx: i32, dy: i32, dz: i32, y_to_ground: i32) -> f32 {
    let xi = dx + KERNEL_RADIUS;
    let yi = dy + KERNEL_RADIUS;
    let zi = dz + KERNEL_RADIUS;

    if !is_in_kernel_range(xi) || !is_in_kernel_range(yi) || !is_in_kernel_range(zi) {
        return 0.0;
    }

    let dy_with_offset = y_to_ground as f32 + 0.5;
    let dist_sq = (dx * dx) as f32 + dy_with_offset * dy_with_offset + (dz * dz) as f32;
    let value = -dy_with_offset * fast_inv_sqrt(f64::from(dist_sq / 2.0)) as f32 / 2.0;
    let kernel_idx =
        zi as usize * KERNEL_SIZE * KERNEL_SIZE + xi as usize * KERNEL_SIZE + yi as usize;
    value * BEARD_KERNEL[kernel_idx]
}

/// Computes the bury density contribution for a point near a structure piece.
///
/// Simple linear falloff: 1.0 at distance 0, 0.0 at distance 6.
fn get_bury_contribution(dx: f32, dy: f32, dz: f32) -> f32 {
    let distance = length_squared(dx, dy, dz).sqrt();
    map_clamped(distance, 0.0, BURY_RADIUS as f32, 1.0, 0.0)
}

impl Rigid {
    fn horizontal_distances(&self, x: i32, z: i32) -> (i32, i32) {
        let bb = &self.bounding_box;
        (
            0.max((bb.min_x() - x).max(x - bb.max_x())),
            0.max((bb.min_z() - z).max(z - bb.max_z())),
        )
    }

    const fn ground_y(&self) -> i32 {
        self.bounding_box.min_y() + self.ground_level_delta
    }

    fn contribution(&self, dx: i32, y: i32, dz: i32) -> f32 {
        let ground_y = self.ground_y();
        let dy_to_ground = y - ground_y;
        let bb = &self.bounding_box;
        match self.terrain_adjustment {
            TerrainAdjustment::None => 0.0,
            TerrainAdjustment::Bury => {
                get_bury_contribution(dx as f32, dy_to_ground as f32 / 2.0, dz as f32)
            }
            TerrainAdjustment::BeardThin => {
                get_beard_contribution(dx, dy_to_ground, dz, dy_to_ground) * 0.8
            }
            TerrainAdjustment::BeardBox => {
                let dy = 0.max((ground_y - y).max(y - bb.max_y()));
                get_beard_contribution(dx, dy, dz, dy_to_ground) * 0.8
            }
            TerrainAdjustment::Encapsulate => {
                let dy = 0.max((bb.min_y() - y).max(y - bb.max_y()));
                get_bury_contribution(dx as f32 / 2.0, dy as f32 / 2.0, dz as f32 / 2.0) * 0.8
            }
        }
    }

    fn influence_in_column(&self, dx: i32, dz: i32) -> Option<RangeInclusive<i32>> {
        let ground_y = self.ground_y();
        let (horizontal_radius, min_y, max_y) = match self.terrain_adjustment {
            TerrainAdjustment::None => return None,
            TerrainAdjustment::Bury => (
                BURY_RADIUS,
                ground_y - SCALED_BURY_RADIUS,
                ground_y + SCALED_BURY_RADIUS,
            ),
            TerrainAdjustment::BeardThin => (
                KERNEL_RADIUS,
                ground_y - KERNEL_RADIUS,
                ground_y + KERNEL_RADIUS - 1,
            ),
            TerrainAdjustment::BeardBox => (
                KERNEL_RADIUS,
                ground_y - (KERNEL_RADIUS - 1),
                self.bounding_box.max_y() + KERNEL_RADIUS - 1,
            ),
            TerrainAdjustment::Encapsulate => (
                SCALED_BURY_RADIUS,
                self.bounding_box.min_y() - SCALED_BURY_RADIUS,
                self.bounding_box.max_y() + SCALED_BURY_RADIUS,
            ),
        };
        (dx < horizontal_radius && dz < horizontal_radius).then_some(min_y..=max_y)
    }
}

fn add_column_contributions(
    samples: &mut [f32],
    min_y: i32,
    bounds: RangeInclusive<i32>,
    contribution: impl Fn(i32) -> f32,
) {
    let first_y = (*bounds.start()).max(min_y);
    let last_y = (*bounds.end()).min(min_y + samples.len() as i32 - 1);
    if first_y > last_y {
        return;
    }
    let first = (first_y - min_y) as usize;
    let last = (last_y - min_y) as usize;
    for (offset, sample) in samples[first..=last].iter_mut().enumerate() {
        *sample += contribution(first_y + offset as i32);
    }
}

/// Computes terrain density contributions from nearby structure pieces and junctions.
///
/// Built per-chunk from the chunk's own starts plus referenced neighbor starts (mirrors
/// vanilla's `StructureManager.startsForStructure`). Queried per-block by `NoiseChunk::fill`
/// after the outer density-function ops, matching vanilla's `cacheAllInCell(add(final_density,
/// beardifier))` integration.
pub struct Beardifier {
    rigids: Vec<Rigid>,
    junctions: Vec<JigsawJunction>,
    /// Union of all piece/junction bounding boxes inflated by 24.
    /// Points outside this box get 0.0 without iterating pieces.
    affected_box: Option<BoundingBox>,
}

impl Beardifier {
    /// Collect rigid pieces and junctions from structure starts that affect this chunk.
    ///
    /// `starts` should yield every `StructureStart` whose pieces could affect this chunk —
    /// typically the chunk's own starts plus all referenced neighbor starts (vanilla collects
    /// these via `StructureManager.startsForStructure`).
    ///
    /// `chunk_x` and `chunk_z` are chunk coordinates (not block coordinates).
    ///
    /// Mirrors vanilla's `forStructuresInChunk`:
    /// - Non-jigsaw pieces (`projection: None`) → added as rigid with `ground_level_delta = 0`.
    /// - Jigsaw RIGID pieces → added as rigid with stored `ground_level_delta`, junctions collected.
    /// - Jigsaw `TERRAIN_MATCHING` pieces → not added as rigid; junctions still collected.
    #[must_use]
    pub fn for_structures_in_chunk<'a, I>(starts: I, chunk_x: i32, chunk_z: i32) -> Self
    where
        I: IntoIterator<Item = &'a StructureStart>,
    {
        let chunk_start_x = chunk_x * 16;
        let chunk_start_z = chunk_z * 16;

        let mut rigids = Vec::new();
        let mut junctions: Vec<JigsawJunction> = Vec::new();
        let mut encompassing: Option<BoundingBox> = None;

        for start in starts {
            let terrain_adj = start.terrain_adjustment;
            if terrain_adj == TerrainAdjustment::None {
                continue;
            }

            for piece in &start.pieces {
                let bb = &piece.bounding_box;

                // Vanilla: piece.isCloseToChunk(chunkPos, 12)
                if !is_close_to_chunk(bb, chunk_x, chunk_z, 12) {
                    continue;
                }

                let is_jigsaw = piece.projection.is_some();
                let is_rigid = matches!(piece.projection, Some(Projection::Rigid));

                // Vanilla: only non-jigsaw pieces and jigsaw-RIGID pieces become rigids.
                // Jigsaw TERRAIN_MATCHING pieces are skipped here (junctions still collected
                // below, and the encompassing box only gets junction positions for them).
                if !is_jigsaw || is_rigid {
                    encompassing = Some(match encompassing {
                        Some(enc) => BoundingBox::encapsulating(&enc, bb),
                        None => *bb,
                    });

                    rigids.push(Rigid {
                        bounding_box: *bb,
                        terrain_adjustment: terrain_adj,
                        // Vanilla uses 0 for non-jigsaw pieces regardless of any stored value;
                        // jigsaw RIGID pieces use the projection-derived delta.
                        ground_level_delta: if is_jigsaw {
                            piece.ground_level_delta
                        } else {
                            0
                        },
                    });
                }

                // Junctions: vanilla collects them only on jigsaw pieces, and bounds are
                // strict — exclusive on both sides:
                // `(chunkStartBlockX - 12, chunkStartBlockX + 15 + 12)`, same for Z.
                if is_jigsaw {
                    for junction in &piece.junctions {
                        let jx = junction.source_pos.x;
                        let jz = junction.source_pos.z;
                        if jx > chunk_start_x - 12
                            && jz > chunk_start_z - 12
                            && jx < chunk_start_x + 15 + 12
                            && jz < chunk_start_z + 15 + 12
                        {
                            let jy = junction.source_pos.y;
                            let junction_bb =
                                BoundingBox::new(IVec3::new(jx, jy, jz), IVec3::new(jx, jy, jz));
                            encompassing = Some(match encompassing {
                                Some(enc) => BoundingBox::encapsulating(&enc, &junction_bb),
                                None => junction_bb,
                            });
                            junctions.push(junction.clone());
                        }
                    }
                }
            }
        }

        let affected_box = encompassing
            .map(|bb| bb.inflate_xyz(KERNEL_SIZE as i32, KERNEL_SIZE as i32, KERNEL_SIZE as i32));

        Self {
            rigids,
            junctions,
            affected_box,
        }
    }

    /// Returns true if there are no pieces or junctions affecting terrain.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.rigids.is_empty() && self.junctions.is_empty()
    }

    /// Whether [`Self::compute`] can be non-zero anywhere in the inclusive
    /// block box `min..=max`.
    #[must_use]
    pub fn may_affect(&self, min: IVec3, max: IVec3) -> bool {
        self.affected_box
            .is_some_and(|affected| affected.intersects_bounds(min, max))
    }

    /// Fill a vertical column while retaining piece and junction order in every sum.
    pub(crate) fn fill_column(&self, x: i32, z: i32, min_y: i32, samples: &mut [f32]) {
        samples.fill(0.0);
        let Some(affected) = &self.affected_box else {
            return;
        };
        if !(affected.min_x()..=affected.max_x()).contains(&x)
            || !(affected.min_z()..=affected.max_z()).contains(&z)
        {
            return;
        }

        let first = affected.min_y().saturating_sub(min_y).max(0) as usize;
        let end = affected
            .max_y()
            .saturating_sub(min_y)
            .saturating_add(1)
            .max(0) as usize;
        let end = end.min(samples.len());
        let Some(samples) = samples
            .get_mut(first..end)
            .filter(|samples| !samples.is_empty())
        else {
            return;
        };
        let min_y = min_y + first as i32;

        for rigid in &self.rigids {
            let (dx, dz) = rigid.horizontal_distances(x, z);
            if let Some(bounds) = rigid.influence_in_column(dx, dz) {
                add_column_contributions(samples, min_y, bounds, |y| rigid.contribution(dx, y, dz));
            }
        }

        for junction in &self.junctions {
            let dx = x - junction.source_pos.x;
            let dz = z - junction.source_pos.z;
            if is_in_kernel_range(dx + KERNEL_RADIUS) && is_in_kernel_range(dz + KERNEL_RADIUS) {
                let ground_y = junction.source_pos.y;
                add_column_contributions(
                    samples,
                    min_y,
                    ground_y - KERNEL_RADIUS..=ground_y + KERNEL_RADIUS - 1,
                    |y| {
                        let dy = y - ground_y;
                        get_beard_contribution(dx, dy, dz, dy) * 0.4
                    },
                );
            }
        }
    }

    /// Compute the total density contribution at a world-space block position.
    ///
    /// Returns 0.0 if no structures are nearby.
    #[must_use]
    pub fn compute(&self, block_x: i32, block_y: i32, block_z: i32) -> f64 {
        let Some(affected) = &self.affected_box else {
            return 0.0;
        };
        if !affected.contains_xyz(block_x, block_y, block_z) {
            return 0.0;
        }

        let mut value = 0.0f32;

        for rigid in &self.rigids {
            let (dx, dz) = rigid.horizontal_distances(block_x, block_z);
            value += rigid.contribution(dx, block_y, dz);
        }

        for junction in &self.junctions {
            let dx = block_x - junction.source_pos.x;
            let dy = block_y - junction.source_pos.y;
            let dz = block_z - junction.source_pos.z;
            value += get_beard_contribution(dx, dy, dz, dy) * 0.4;
        }

        f64::from(value)
    }
}

/// Check if a bounding box is within `margin` blocks of a chunk.
///
/// Matches vanilla's `StructurePiece.isCloseToChunk(ChunkPos, int)`.
const fn is_close_to_chunk(bb: &BoundingBox, chunk_x: i32, chunk_z: i32, margin: i32) -> bool {
    let chunk_start_x = chunk_x * 16;
    let chunk_start_z = chunk_z * 16;
    let chunk_end_x = chunk_start_x + 15;
    let chunk_end_z = chunk_start_z + 15;

    bb.max_x() >= chunk_start_x - margin
        && bb.min_x() <= chunk_end_x + margin
        && bb.max_z() >= chunk_start_z - margin
        && bb.min_z() <= chunk_end_z + margin
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn column_matches_scalar_at_piece_and_kernel_boundaries() {
        let bounding_box = BoundingBox::new(IVec3::new(-2, -4, -3), IVec3::new(5, 8, 6));
        let beardifier = Beardifier {
            rigids: [
                TerrainAdjustment::Bury,
                TerrainAdjustment::BeardThin,
                TerrainAdjustment::BeardBox,
                TerrainAdjustment::Encapsulate,
            ]
            .into_iter()
            .enumerate()
            .map(|(index, terrain_adjustment)| Rigid {
                bounding_box,
                terrain_adjustment,
                ground_level_delta: index as i32 - 1,
            })
            .collect(),
            junctions: vec![JigsawJunction {
                source_pos: IVec3::new(1, 2, -1),
                delta_y: 0,
                dest_projection: Projection::Rigid,
            }],
            affected_box: Some(bounding_box.inflate_xyz(24, 24, 24)),
        };

        let mut samples = [0.0; 64];
        for min_y in [-64, -32, -6, 21, 64] {
            for x in -34..=34 {
                for z in -34..=34 {
                    beardifier.fill_column(x, z, min_y, &mut samples);
                    for (offset, sample) in samples.iter().enumerate() {
                        let y = min_y + offset as i32;
                        let expected = beardifier.compute(x, y, z) as f32;
                        assert_eq!(sample.to_bits(), expected.to_bits(), "({x}, {y}, {z})");
                    }
                }
            }
        }
    }
}
