//! `NoiseChunk`: cell-based terrain density evaluation with trilinear interpolation.
//!
//! Matches vanilla's `NoiseChunk` + `NoiseBasedChunkGenerator.doFill()` flow.
//!
//! Vanilla wraps density functions with `Interpolated` markers. Only the inner
//! functions (arguments to `Interpolated`) are evaluated at cell corners; the
//! outer operations (squeeze, min, etc.) are applied per-block after trilinear
//! interpolation. Markers with identical evaluations share a channel.
//!
//! Cell dimensions depend on the dimension's noise settings.

use std::array;
use std::marker::PhantomData;
use std::simd::f32x4;

use glam::IVec3;

use steel_math::lerp;
use steel_utils::SIMD_BATCH;
use steel_worldgen::density::{ColumnCache, DimensionNoises, NoiseSettings};

use crate::noise::{Beardifier, CornerColumnStore};

/// Maximum number of interpolation channels supported.
const MAX_INTERP: usize = 16;
const INTERPOLATION_LANES: usize = 4;

/// Maximum slice length (`z_corners` * `corners_y`) across all dimensions.
/// Overworld: (16/4+1) * (384/8+1) = 5 * 49 = 245. Rounded up for headroom.
const MAX_SLICE_LEN: usize = 256;
/// The largest Vanilla noise cell height (overworld's is 8).
const MAX_CELL_HEIGHT: usize = 16;

/// Stores density values at cell corners for a single chunk and provides
/// trilinear interpolation between corners for block-level resolution.
///
/// Supports multiple interpolation channels matching vanilla's multi-interpolator
/// system. Distinct marker evaluations get channels filled at cell corners
/// and interpolated independently.
///
/// Storage is per-corner `SoA` — `slice[corner_idx * MAX_INTERP + ch]` — so 4
/// adjacent channels' values at a given corner sit in contiguous memory,
/// allowing the terrain sampler to keep Vanilla's f32 density values without
/// widening an intermediate result.
pub struct NoiseChunk<N: DimensionNoises> {
    /// One slice per cell-X boundary, holding density values at the cell
    /// corners on that X-plane. Length is `cell_count_xz + 1`. Indexed as
    /// `slices[cx][corner_idx * MAX_INTERP + ch]` where
    /// `corner_idx = z_corner * corners_y + y_corner` (range `[0, slice_len)`)
    /// and `ch` is the interpolation channel (range `[0, interp_count)`).
    ///
    /// We keep all slices materialized rather than alternating two buffers so
    /// the slice-fill phase can run in parallel: each `cx` boundary's noise
    /// tree evaluation is independent. The per-block trilerp loop then
    /// indexes `slices[cx]` and `slices[cx + 1]` sequentially.
    slices: Vec<Box<[f32; MAX_INTERP * MAX_SLICE_LEN]>>,
    /// Number of active interpolation channels.
    interp_count: usize,
    /// Number of Y corners per Z column (`cell_count_y` + 1).
    corners_y: usize,

    /// Per-corner block-Y values, precomputed once at construction.
    /// Same for every slice fill (depends only on `cell_min_y`,
    /// `cell_height`, and `corners_y`).
    block_ys: Vec<i32>,

    /// First cell X/Z in world coordinates (cell index, not block).
    first_cell_x: i32,
    first_cell_z: i32,
    /// Minimum cell Y index.
    cell_min_y: i32,
    /// Number of cells in Y direction.
    cell_count_y: usize,
    /// Number of cells per chunk in XZ.
    cell_count_xz: usize,

    _phantom: PhantomData<N>,
}

impl<N: DimensionNoises> NoiseChunk<N> {
    /// Create a new `NoiseChunk` for the given chunk position.
    ///
    /// `chunk_min_block_x` and `chunk_min_block_z` are the world-space block
    /// coordinates of the chunk's northwest corner.
    #[must_use]
    #[expect(
        clippy::missing_panics_doc,
        reason = "panic is a compile-time constant check"
    )]
    pub fn new(chunk_min_block_x: i32, chunk_min_block_z: i32) -> Self {
        let cell_width = N::Settings::CELL_WIDTH;
        let cell_height = N::Settings::CELL_HEIGHT;
        let min_y = N::Settings::MIN_Y;
        let height = N::Settings::HEIGHT;

        let first_cell_x = chunk_min_block_x.div_euclid(cell_width);
        let first_cell_z = chunk_min_block_z.div_euclid(cell_width);
        let cell_min_y = min_y.div_euclid(cell_height);

        let cell_count_xz = (16 / cell_width) as usize;
        let cell_count_y = (height / cell_height) as usize;
        let corners_y = cell_count_y + 1;
        let z_corners = cell_count_xz + 1;
        let slice_len = z_corners * corners_y;

        let interp_count = N::interpolated_count();
        assert!(
            slice_len <= MAX_SLICE_LEN,
            "slice_len {slice_len} exceeds MAX_SLICE_LEN {MAX_SLICE_LEN}"
        );
        assert!(
            interp_count <= MAX_INTERP,
            "interp_count {interp_count} exceeds MAX_INTERP {MAX_INTERP}"
        );

        let block_ys: Vec<i32> = (0..corners_y)
            .map(|cy| (cy as i32 + cell_min_y) * cell_height)
            .collect();

        let n_slices = cell_count_xz + 1;
        let mut slices = Vec::with_capacity(n_slices);
        for _ in 0..n_slices {
            // This is a per-chunk constructor, so the stack temporary is fine.
            slices.push(Box::new([0.0_f32; MAX_INTERP * MAX_SLICE_LEN]));
        }

        Self {
            slices,
            interp_count,
            corners_y,
            block_ys,
            first_cell_x,
            first_cell_z,
            cell_min_y,
            cell_count_y,
            cell_count_xz,
            _phantom: PhantomData,
        }
    }

    /// Fill the slice buffer for the given cell X. Free-standing function so
    /// each parallel slice-fill can run on its own thread with its own
    /// `ColumnCache` clone.
    #[expect(
        clippy::too_many_arguments,
        reason = "slice filling needs the precomputed geometry and per-thread cache"
    )]
    fn fill_slice_into(
        slice: &mut [f32; MAX_INTERP * MAX_SLICE_LEN],
        cell_x: i32,
        block_ys: &[i32],
        blended_column: &mut [f32],
        interp_count: usize,
        corners_y: usize,
        cell_count_xz: usize,
        first_cell_z: i32,
        noises: &N,
        cache: &mut N::ColumnCache,
        corner_columns: &CornerColumnStore,
    ) {
        let cell_width = N::Settings::CELL_WIDTH;

        let block_x = cell_x * cell_width;
        // Chunks sharing a corner column: two across each chunk boundary it lies on.
        let chunk_boundary = |cell: i32| cell.rem_euclid(cell_count_xz as i32) == 0;
        let x_users: u8 = if chunk_boundary(cell_x) { 2 } else { 1 };

        let mut values = [0.0_f32; MAX_INTERP * SIMD_BATCH];

        for cz in 0..=cell_count_xz {
            let cell_z = first_cell_z + cz as i32;
            let block_z = cell_z * cell_width;
            let users = x_users * if chunk_boundary(cell_z) { 2 } else { 1 };
            let column_base = cz * corners_y * MAX_INTERP;
            let column_len = corners_y * MAX_INTERP;

            if users > 1
                && corner_columns.consume((cell_x, cell_z), |values| {
                    let column = &mut slice[column_base..column_base + column_len];
                    for (corner, stored) in column
                        .as_chunks_mut::<MAX_INTERP>()
                        .0
                        .iter_mut()
                        .zip(values.chunks_exact(interp_count))
                    {
                        corner[..interp_count].copy_from_slice(stored);
                    }
                })
            {
                continue;
            }

            // Ensure column cache for this (x, z)
            cache.ensure(block_x, block_z, noises);

            // SIMD-batch blended noise for the entire Y column.
            noises.compute_noise_column(block_x, block_ys, block_z, blended_column);

            let (y_batches, y_tail) = block_ys.as_chunks::<SIMD_BATCH>();
            let (blended_batches, blended_tail) = blended_column.as_chunks::<SIMD_BATCH>();
            debug_assert_eq!(y_batches.len(), blended_batches.len());
            debug_assert_eq!(y_tail.len(), blended_tail.len());

            for (batch, (ys, blended_noise_values)) in
                y_batches.iter().zip(blended_batches.iter()).enumerate()
            {
                let cy = batch * SIMD_BATCH;
                noises.fill_cell_corner_densities_y_simd::<SIMD_BATCH>(
                    cache,
                    block_x,
                    *ys,
                    block_z,
                    *blended_noise_values,
                    &mut values[..interp_count * SIMD_BATCH],
                );
                for lane in 0..SIMD_BATCH {
                    let corner_idx = cz * corners_y + cy + lane;
                    let base = corner_idx * MAX_INTERP;
                    let value_base = lane * interp_count;
                    slice[base..base + interp_count]
                        .copy_from_slice(&values[value_base..value_base + interp_count]);
                }
            }

            let tail_start = y_batches.len() * SIMD_BATCH;
            for (tail_offset, (&block_y, &blended_noise_value)) in
                y_tail.iter().zip(blended_tail.iter()).enumerate()
            {
                let cy = tail_start + tail_offset;

                noises.fill_cell_corner_densities(
                    cache,
                    block_x,
                    block_y,
                    block_z,
                    blended_noise_value,
                    &mut values[..interp_count],
                );

                let corner_idx = cz * corners_y + cy;
                let base = corner_idx * MAX_INTERP;
                slice[base..base + interp_count].copy_from_slice(&values[..interp_count]);
            }

            if users > 1 {
                corner_columns.produce((cell_x, cell_z), users, || {
                    slice[column_base..column_base + column_len]
                        .as_chunks::<MAX_INTERP>()
                        .0
                        .iter()
                        .flat_map(|corner| &corner[..interp_count])
                        .copied()
                        .collect()
                });
            }
        }
    }

    /// Fill the chunk with terrain blocks using multi-channel trilinear interpolation.
    ///
    /// For each block position:
    /// 1. Trilinearly interpolate each channel independently from cell corners
    /// 2. Apply outer operations (squeeze, min, etc.) via `combine_interpolated`
    /// 3. Call `place_block` with the final density
    ///
    /// Cells at or above `unsampled_air_min_y` whose proving channels
    /// ([`DimensionNoises::final_density_nonpositive_channels`]) are `<= 0`
    /// at every interpolated block value, and that the beardifier cannot reach,
    /// are skipped without calling `place_block`: their density is non-positive,
    /// which the caller guarantees places nothing and changes no state there.
    #[expect(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        reason = "keeps the cell interpolation and block traversal together"
    )]
    pub fn fill<F, M>(
        &mut self,
        noises: &N,
        cache: &mut N::ColumnCache,
        beardifier: Option<&Beardifier>,
        unsampled_air_min_y: i32,
        corner_columns: &CornerColumnStore,
        mut material_segment: M,
        mut place_block: F,
    ) where
        F: FnMut(usize, i32, usize, f32, &[f32], &mut N::ColumnCache),
        M: FnMut(usize, i32, usize, &[[f32; MAX_INTERP]]),
    {
        let cell_width = N::Settings::CELL_WIDTH;
        let cell_height = N::Settings::CELL_HEIGHT;
        let cell_count_xz = self.cell_count_xz;
        let cell_count_y = self.cell_count_y;
        let interp_count = self.interp_count;
        let corners_y = self.corners_y;
        let first_cell_x = self.first_cell_x;
        let first_cell_z = self.first_cell_z;
        let block_ys: &[i32] = &self.block_ys;

        // Pre-fill ALL slices sequentially. Each `(cell_x boundary)` slice is an
        // independent noise-tree evaluation; the grid in `cache` is set up by the
        // caller via `init_grid` and is read-only here, while each slice only
        // overwrites the cache's per-column active fields — so one cache is reused
        // across slices without cloning. The chunk pipeline already parallelises
        // across chunks, so parallelising the 5 slices here would nest rayon work
        // and add coordination + cache-clone overhead with no spare cores to use.
        let n_slices = cell_count_xz + 1;
        let mut local_blended = vec![0.0_f32; corners_y];
        for (cx_off, slice) in self.slices[..n_slices].iter_mut().enumerate() {
            let cell_x = first_cell_x + cx_off as i32;
            Self::fill_slice_into(
                slice,
                cell_x,
                block_ys,
                &mut local_blended,
                interp_count,
                corners_y,
                cell_count_xz,
                first_cell_z,
                noises,
                cache,
                corner_columns,
            );
        }

        let air_channels = N::final_density_nonpositive_channels();
        let mut air_cells = vec![false; cell_count_y];
        let y_count = cell_height as usize;
        debug_assert!(y_count <= MAX_CELL_HEIGHT);
        let inverse_height = f32x4::splat(1.0 / cell_height as f32);
        let channel_batches = interp_count.div_ceil(INTERPOLATION_LANES);
        let all_batches = (1_usize << channel_batches) - 1;
        let proving_batches = air_channels.map_or(0, |channels| {
            channels.iter().fold(0, |mask, &channel| {
                mask | (1 << (channel / INTERPOLATION_LANES))
            })
        });

        // Reuse Z partials across X without changing vanilla's Z/X/Y arithmetic.
        let mut z_partials =
            vec![[f32x4::splat(0.0); 2]; cell_width as usize * corners_y * channel_batches];
        let mut values_by_y = [[0.0_f32; MAX_INTERP]; MAX_CELL_HEIGHT];
        let mut beard_column = beardifier.map(|_| vec![0.0_f32; cell_count_y * y_count]);

        for cell_x_idx in 0..cell_count_xz {
            let s0: &[f32] = &self.slices[cell_x_idx][..];
            let s1: &[f32] = &self.slices[cell_x_idx + 1][..];

            for cell_z_idx in 0..cell_count_xz {
                let z0_base = cell_z_idx * corners_y;
                let z1_base = (cell_z_idx + 1) * corners_y;

                let cell_min_x = (self.first_cell_x + cell_x_idx as i32) * cell_width;
                let cell_min_z = (self.first_cell_z + cell_z_idx as i32) * cell_width;
                for (cell_y_idx, air) in air_cells.iter_mut().enumerate() {
                    let cell_min_world_y = (self.cell_min_y + cell_y_idx as i32) * cell_height;
                    *air = air_channels.is_some_and(|channels| {
                        cell_min_world_y >= unsampled_air_min_y
                            && !beardifier.is_some_and(|beard| {
                                beard.may_affect(
                                    IVec3::new(cell_min_x, cell_min_world_y, cell_min_z),
                                    IVec3::new(
                                        cell_min_x + cell_width - 1,
                                        cell_min_world_y + cell_height - 1,
                                        cell_min_z + cell_width - 1,
                                    ),
                                )
                            })
                            && channels.iter().all(|&ch| {
                                let i0 = (z0_base + cell_y_idx) * MAX_INTERP + ch;
                                let i1 = (z1_base + cell_y_idx) * MAX_INTERP + ch;
                                [i0, i0 + MAX_INTERP, i1, i1 + MAX_INTERP]
                                    .into_iter()
                                    .all(|i| s0[i] <= 0.0 && s1[i] <= 0.0)
                            })
                    });
                }

                for z_in_cell in 0..cell_width as usize {
                    let factor_z = f32x4::splat(z_in_cell as f32 / cell_width as f32);
                    for corner_y in 0..corners_y {
                        let i0 = (z0_base + corner_y) * MAX_INTERP;
                        let i1 = (z1_base + corner_y) * MAX_INTERP;
                        let row = (z_in_cell * corners_y + corner_y) * channel_batches;
                        for (batch, channel) in
                            (0..interp_count).step_by(INTERPOLATION_LANES).enumerate()
                        {
                            let corner = |slice: &[f32], base| {
                                // SAFETY: construction bounds the corner count by
                                // MAX_SLICE_LEN and interp_count by MAX_INTERP.
                                // Both Z planes and corner_y are in that grid;
                                // MAX_INTERP is a multiple of four, so the padded
                                // final batch also stays inside its corner.
                                f32x4::from_slice(unsafe {
                                    slice.get_unchecked(
                                        base + channel..base + channel + INTERPOLATION_LANES,
                                    )
                                })
                            };

                            let left0 = corner(s0, i0);
                            let left1 = corner(s0, i1);
                            let right0 = corner(s1, i0);
                            let right1 = corner(s1, i1);
                            z_partials[row + batch] = [
                                left0 + factor_z * (left1 - left0),
                                right0 + factor_z * (right1 - right0),
                            ];
                        }
                    }
                }

                for x_in_cell in 0..cell_width {
                    let factor_x = x_in_cell as f32 / cell_width as f32;
                    let factor_x_v = f32x4::splat(factor_x);
                    let local_x = (cell_x_idx as i32 * cell_width + x_in_cell) as usize;

                    for z_in_cell in 0..cell_width {
                        let local_z = (cell_z_idx as i32 * cell_width + z_in_cell) as usize;
                        if let Some((beard, samples)) = beardifier.zip(beard_column.as_mut()) {
                            beard.fill_column(
                                cell_min_x + x_in_cell,
                                cell_min_z + z_in_cell,
                                self.cell_min_y * cell_height,
                                samples,
                            );
                        }

                        for cell_y_idx in (0..cell_count_y).rev() {
                            let cell_world_y = (self.cell_min_y + cell_y_idx as i32) * cell_height;
                            let row =
                                (z_in_cell as usize * corners_y + cell_y_idx) * channel_batches;
                            if N::interpolated_count() <= INTERPOLATION_LANES {
                                for (batch, channel) in
                                    (0..interp_count).step_by(INTERPOLATION_LANES).enumerate()
                                {
                                    let [v00, v10] = z_partials[row + batch];
                                    let [v01, v11] = z_partials[row + channel_batches + batch];
                                    let v0 = v00 + factor_x_v * (v10 - v00);
                                    let v1 = v01 + factor_x_v * (v11 - v01);
                                    let step = (v1 - v0) * inverse_height;
                                    let mut value = v0 + step * f32x4::splat(0.0);

                                    for values in values_by_y.iter_mut().take(y_count) {
                                        values[channel..channel + INTERPOLATION_LANES]
                                            .copy_from_slice(&value.to_array());
                                        value += step;
                                    }
                                }

                                if air_cells[cell_y_idx]
                                    && air_channels.is_some_and(|channels| {
                                        Self::channels_are_nonpositive(
                                            &values_by_y[..y_count],
                                            channels,
                                        )
                                    })
                                {
                                    continue;
                                }
                            } else {
                                let fill_batches =
                                    |batches: usize, values_by_y: &mut [[f32; MAX_INTERP]]| {
                                        for (batch, channel) in (0..interp_count)
                                            .step_by(INTERPOLATION_LANES)
                                            .enumerate()
                                        {
                                            if batches & (1 << batch) == 0 {
                                                continue;
                                            }

                                            let [v00, v10] = z_partials[row + batch];
                                            let [v01, v11] =
                                                z_partials[row + channel_batches + batch];
                                            let v0 = v00 + factor_x_v * (v10 - v00);
                                            let v1 = v01 + factor_x_v * (v11 - v01);
                                            let step = (v1 - v0) * inverse_height;
                                            let mut value = v0 + step * f32x4::splat(0.0);

                                            for values in values_by_y.iter_mut().take(y_count) {
                                                values[channel..channel + INTERPOLATION_LANES]
                                                    .copy_from_slice(&value.to_array());
                                                value += step;
                                            }
                                        }
                                    };
                                let first_batches = if air_cells[cell_y_idx] {
                                    proving_batches
                                } else {
                                    all_batches
                                };

                                fill_batches(first_batches, &mut values_by_y);

                                if air_cells[cell_y_idx]
                                    && air_channels.is_some_and(|channels| {
                                        Self::channels_are_nonpositive(
                                            &values_by_y[..y_count],
                                            channels,
                                        )
                                    })
                                {
                                    continue;
                                }

                                let remaining_batches = all_batches & !first_batches;
                                if remaining_batches != 0 {
                                    fill_batches(remaining_batches, &mut values_by_y);
                                }
                            }

                            material_segment(
                                local_x,
                                cell_world_y,
                                local_z,
                                &values_by_y[..y_count],
                            );
                            for y_in_cell in (0..cell_height).rev() {
                                let world_y = cell_world_y + y_in_cell;
                                let interpolated = &values_by_y[y_in_cell as usize][..interp_count];

                                // Apply outer operations per-block.
                                // x/z are 0 because vanilla's outer operations (squeeze, add, mul,
                                // quarter_negative, blend_alpha, blend_offset) are x/z-independent;
                                // only Y matters for YClampedGradient.
                                let mut density = noises.combine_interpolated(
                                    cache,
                                    &interpolated[..interp_count],
                                    0,
                                    world_y,
                                    0,
                                );

                                // Vanilla integrates beardifier as `add(final_density, beardifier)`
                                // wrapped in `cacheAllInCell` — i.e. evaluated per-block, after the
                                // outer ops on `final_density` have run. Adding it at cell corners
                                // would put it inside the squeeze and trilerp it linearly across
                                // the cell, both of which diverge from vanilla for large beardifier
                                // values inside a structure's pieces.
                                if let Some(samples) = &beard_column {
                                    density += samples[cell_y_idx * y_count + y_in_cell as usize];
                                }

                                place_block(
                                    local_x,
                                    world_y,
                                    local_z,
                                    density,
                                    &interpolated[..interp_count],
                                    cache,
                                );
                            }
                        }
                    }
                }
            }

            // No swap needed: all slices are pre-filled and indexed directly
            // via `self.slices[cell_x_idx]` / `[cell_x_idx + 1]`.
        }
    }

    fn channels_are_nonpositive(values_by_y: &[[f32; MAX_INTERP]], channels: &[usize]) -> bool {
        values_by_y
            .iter()
            .all(|values| channels.iter().all(|&channel| values[channel] <= 0.0))
    }

    /// Samples the material channels for a carver's one-block density volume.
    #[cold]
    #[must_use]
    pub fn sample_material_ore_singleton(
        noises: &N,
        cache: &N::ColumnCache,
        position: IVec3,
    ) -> Option<[f32; MAX_INTERP]> {
        let sample = N::material_ore_corner_sampler()?;
        let width = N::Settings::CELL_WIDTH;
        let height = N::Settings::CELL_HEIGHT;
        let offset = IVec3::new(
            position.x.rem_euclid(width),
            position.y.rem_euclid(height),
            position.z.rem_euclid(width),
        );
        let base = position - offset;
        let corner = |x, y, z| {
            let mut values = [0.0; MAX_INTERP];
            sample(noises, cache, IVec3::new(x, y, z), &mut values);
            values
        };
        if offset == IVec3::ZERO {
            return Some(corner(base.x, base.y, base.z));
        }

        let factor_x = offset.x as f32 * (1.0 / width as f32);
        let factor_z = offset.z as f32 * (1.0 / width as f32);
        let horizontal = |y| {
            let along_z = |x| {
                let near = corner(x, y, base.z);
                let far = if offset.z == 0 {
                    near
                } else {
                    corner(x, y, base.z + width)
                };
                array::from_fn::<_, MAX_INTERP, _>(|channel| {
                    lerp(factor_z, near[channel], far[channel])
                })
            };
            let left = along_z(base.x);
            let right = if offset.x == 0 {
                left
            } else {
                along_z(base.x + width)
            };
            array::from_fn::<_, MAX_INTERP, _>(|channel| {
                lerp(factor_x, left[channel], right[channel])
            })
        };
        let lower = horizontal(base.y);
        let upper = if offset.y == 0 {
            lower
        } else {
            horizontal(base.y + height)
        };
        let inverse_height = 1.0 / height as f32;
        Some(array::from_fn(|channel| {
            let step = (upper[channel] - lower[channel]) * inverse_height;
            lower[channel] + step * offset.y as f32
        }))
    }

    /// Retains only the corners required to check carver material-rule queries.
    #[must_use]
    pub fn material_ore_corners(&self) -> MaterialOreCorners {
        let channels = N::material_ore_vein_channels();
        if channels.is_empty() || N::material_ore_vein_height() == 0 {
            return MaterialOreCorners::default();
        }
        let height = N::material_ore_vein_height().div_ceil(N::Settings::CELL_HEIGHT as usize) + 1;
        let width = self.cell_count_xz + 1;
        let values = self
            .slices
            .iter()
            .flat_map(|slice| {
                (0..width).flat_map(move |z| {
                    (0..height).flat_map(move |y| {
                        let base = (z * self.corners_y + y) * MAX_INTERP;
                        channels.iter().map(move |&channel| slice[base + channel])
                    })
                })
            })
            .collect();

        MaterialOreCorners {
            values,
            width,
            height,
        }
    }
}

/// The retained cell corners for ore decisions in carver surface repairs.
#[derive(Default)]
pub struct MaterialOreCorners {
    values: Box<[f32]>,
    width: usize,
    height: usize,
}

impl MaterialOreCorners {
    /// Returns singleton interpolation inputs only when the chunk-volume inputs differ.
    ///
    /// Surface starts a cell's Y run at zero and adds the step repeatedly.
    /// A carver requests a one-block volume, whose first Y sample uses a
    /// multiplication. These operations can round to opposite sides of a
    /// density or richness threshold.
    ///
    /// # Panics
    ///
    /// The position must be within the chunk and below the material ore height
    /// when this grid contains corners.
    #[must_use]
    pub fn carver_override<N: DimensionNoises>(
        &self,
        local_x: usize,
        relative_y: usize,
        local_z: usize,
    ) -> Option<[f32; MAX_INTERP]> {
        if self.values.is_empty() {
            return None;
        }
        let cell_width = N::Settings::CELL_WIDTH as usize;
        let cell_height = N::Settings::CELL_HEIGHT as usize;
        let x = local_x / cell_width;
        let y = relative_y / cell_height;
        let z = local_z / cell_width;
        let x_offset = local_x % cell_width;
        let y_offset = relative_y % cell_height;
        let z_offset = local_z % cell_width;
        let factor_x = x_offset as f32 * (1.0 / cell_width as f32);
        let factor_z = z_offset as f32 * (1.0 / cell_width as f32);
        let inverse_height = 1.0 / cell_height as f32;
        let channels = N::material_ore_vein_channels();
        let mut single = [0.0; MAX_INTERP];
        let mut differs = false;

        for (index, &channel) in channels.iter().enumerate() {
            let corner = |x, y, z| {
                self.values[((x * self.width + z) * self.height + y) * channels.len() + index]
            };
            let horizontal = |x1, y, z1| {
                let left = lerp(factor_z, corner(x, y, z), corner(x, y, z1));
                let right = lerp(factor_z, corner(x1, y, z), corner(x1, y, z1));
                lerp(factor_x, left, right)
            };
            let lower = horizontal(x + 1, y, z + 1);
            let upper = horizontal(x + 1, y + 1, z + 1);
            let step = (upper - lower) * inverse_height;
            let mut volume = lower + step * 0.0;
            for _ in 0..y_offset {
                volume += step;
            }

            let value = if x_offset == 0 && y_offset == 0 && z_offset == 0 {
                corner(x, y, z)
            } else {
                let x1 = x + usize::from(x_offset != 0);
                let z1 = z + usize::from(z_offset != 0);
                let lower = horizontal(x1, y, z1);
                let upper = horizontal(x1, y + usize::from(y_offset != 0), z1);
                let step = (upper - lower) * inverse_height;
                lower + step * y_offset as f32
            };
            single[channel] = value;
            differs |= value.to_bits() != volume.to_bits();
        }
        differs.then_some(single)
    }
}

#[cfg(test)]
mod tests {
    use glam::IVec3;

    use steel_registry::init_vanilla_registry;
    use steel_utils::random::{Random, legacy_random::LegacyRandom, xoroshiro::Xoroshiro};

    use super::{MAX_INTERP, NoiseChunk};
    use crate::density::{ColumnCache, DimensionNoises, NoiseSettings};
    use crate::density_functions::{
        end::EndNoises, nether::NetherNoises, overworld::OverworldNoises,
    };
    use crate::noise::{CornerColumnStore, OreVeinMaterial, OreVeinifier};
    use crate::noise_parameters::get_noise_parameters;

    type Visit = ((usize, i32, usize), u32);

    #[test]
    fn carver_ore_decisions_use_singleton_rounding() {
        init_vanilla_registry();
        let seed = 42;
        let splitter = Xoroshiro::from_seed(seed).next_positional();
        let noises = OverworldNoises::create(seed, &splitter, &get_noise_parameters());
        let veinifier = OreVeinifier::new(&splitter);
        let mut cache = <OverworldNoises as DimensionNoises>::ColumnCache::default();
        let mut material_cache = <OverworldNoises as DimensionNoises>::ColumnCache::default();
        let corners = CornerColumnStore::default();
        // The 26.3 server's copper sampler rejects the chunk-volume value here
        // and chooses granite when the carver requests the same block.
        let (x, y, z) = (188_i32, 19, 1100_i32);
        let (local_x, local_z) = (x.rem_euclid(16) as usize, z.rem_euclid(16) as usize);
        let (min_x, min_z) = (x - local_x as i32, z - local_z as i32);
        let min_y = <OverworldNoises as DimensionNoises>::Settings::MIN_Y;
        let material_height = OverworldNoises::material_ore_vein_height() as i32;
        let positions = [
            IVec3::new(x, y, z),
            IVec3::new(min_x, min_y, min_z),
            IVec3::new(min_x + 1, min_y, min_z),
            IVec3::new(min_x + 15, min_y + material_height - 1, min_z + 15),
        ];
        let mut volume_inputs = [[0.0; MAX_INTERP]; 4];
        let mut chunk = NoiseChunk::<OverworldNoises>::new(min_x, min_z);
        cache.init_grid(min_x, min_z, &noises);
        let mut surface_result = None;
        chunk.fill(
            &noises,
            &mut cache,
            None,
            i32::MAX,
            &corners,
            |_, _, _, _| {},
            |lx, ly, lz, _, interpolated, _| {
                let position = IVec3::new(min_x + lx as i32, ly, min_z + lz as i32);
                if let Some(index) = positions.iter().position(|&sample| sample == position) {
                    volume_inputs[index][..interpolated.len()].copy_from_slice(interpolated);
                }
                if (lx, ly, lz) == (local_x, y, local_z) {
                    let mut results = [None; 2];
                    noises.fill_material_ore_vein_results(
                        &mut material_cache,
                        &veinifier,
                        interpolated,
                        x,
                        y,
                        z,
                        &mut results,
                    );
                    surface_result = Some(results);
                }
            },
        );
        assert_eq!(surface_result, Some([None, None]));
        let corners = chunk.material_ore_corners();
        assert!(
            corners
                .carver_override::<OverworldNoises>(local_x, (y - min_y) as usize, local_z)
                .is_some()
        );
        for (position, volume) in positions.into_iter().zip(volume_inputs) {
            let retained = corners
                .carver_override::<OverworldNoises>(
                    (position.x - min_x) as usize,
                    (position.y - min_y) as usize,
                    (position.z - min_z) as usize,
                )
                .unwrap_or(volume);
            let regenerated =
                NoiseChunk::sample_material_ore_singleton(&noises, &material_cache, position)
                    .expect("vanilla ore corners can be regenerated");
            for &channel in OverworldNoises::material_ore_vein_channels() {
                assert_eq!(
                    regenerated[channel].to_bits(),
                    retained[channel].to_bits(),
                    "{position:?} channel {channel}"
                );
            }
        }
        let singleton =
            NoiseChunk::sample_material_ore_singleton(&noises, &material_cache, positions[0])
                .expect("vanilla ore corners can be regenerated");
        let mut results = [None; 2];
        noises.fill_material_ore_vein_results(
            &mut material_cache,
            &veinifier,
            &singleton,
            x,
            y,
            z,
            &mut results,
        );
        assert_eq!(results, [Some(OreVeinMaterial::Filler), None]);
    }

    #[test]
    fn batched_material_ore_matches_scalar_through_the_last_partial_cell() {
        init_vanilla_registry();
        let seed = 42;
        let splitter = Xoroshiro::from_seed(seed).next_positional();
        let noises = OverworldNoises::create(seed, &splitter, &get_noise_parameters());
        let veinifier = OreVeinifier::new(&splitter);
        let mut scalar_cache = <OverworldNoises as DimensionNoises>::ColumnCache::default();
        let mut batched_cache = <OverworldNoises as DimensionNoises>::ColumnCache::default();
        let min_y = <OverworldNoises as DimensionNoises>::Settings::MIN_Y;
        let height = OverworldNoises::material_ore_vein_height();
        let rules = OverworldNoises::material_ore_vein_count();
        let mut saw_vein = false;
        for (min_x, min_z) in [
            (-624 * 16, -16 * 16),
            (11 * 16, 68 * 16),
            (-78 * 16, -25 * 16),
        ] {
            let mut chunk = NoiseChunk::<OverworldNoises>::new(min_x, min_z);
            let mut cache = <OverworldNoises as DimensionNoises>::ColumnCache::default();
            cache.init_grid(min_x, min_z, &noises);
            chunk.fill(
                &noises,
                &mut cache,
                None,
                i32::MAX,
                &CornerColumnStore::default(),
                |local_x, first_y, local_z, samples| {
                    let remaining = height.saturating_sub((first_y - min_y) as usize);
                    let count = remaining.min(samples.len());
                    let mut batched = vec![None; count * rules];
                    let x = min_x + local_x as i32;
                    let z = min_z + local_z as i32;
                    noises.visit_material_ore_vein_segment(
                        &mut batched_cache,
                        &veinifier,
                        samples,
                        x,
                        first_y,
                        z,
                        count,
                        |lane, rule, material| batched[lane * rules + rule] = Some(material),
                    );
                    for (lane, batch) in batched.chunks_exact(rules).enumerate() {
                        let mut scalar = [None; 2];
                        let y = first_y + lane as i32;
                        noises.fill_material_ore_vein_results(
                            &mut scalar_cache,
                            &veinifier,
                            &samples[lane],
                            x,
                            y,
                            z,
                            &mut scalar,
                        );
                        assert_eq!(batch, scalar, "material decision at {x},{y},{z}");
                        saw_vein |= scalar.iter().any(Option::is_some);
                    }
                },
                |_, _, _, _, _, _| {},
            );
        }
        assert!(saw_vein, "the fixture must exercise the surviving lanes");
    }

    fn create_noises<N: DimensionNoises>() -> N {
        let seed = 1;
        let splitter = if N::Settings::LEGACY_RANDOM_SOURCE {
            LegacyRandom::from_seed(seed).next_positional()
        } else {
            Xoroshiro::from_seed(seed).next_positional()
        };
        N::create(seed, &splitter, &get_noise_parameters())
    }

    fn fill_visits<N: DimensionNoises>(
        noises: &N,
        chunk: (i32, i32),
        air_min_y: i32,
        corner_columns: &CornerColumnStore,
    ) -> Vec<Visit> {
        let (min_x, min_z) = (chunk.0 * 16, chunk.1 * 16);
        let mut noise_chunk = NoiseChunk::<N>::new(min_x, min_z);
        let mut cache = N::ColumnCache::default();
        cache.init_grid(min_x, min_z, noises);
        let mut visits = Vec::new();
        noise_chunk.fill(
            noises,
            &mut cache,
            None,
            air_min_y,
            corner_columns,
            |_, _, _, _| {},
            |x, y, z, density, _, _| {
                visits.push(((x, y, z), density.to_bits()));
            },
        );
        visits
    }

    /// Skipping every provable cell must leave the visited blocks and their
    /// densities unchanged, and only drop blocks whose density is not positive.
    #[expect(
        clippy::neg_cmp_op_on_partial_ord,
        reason = "NaN counts as not positive, matching the aquifer's `density > 0` solid test"
    )]
    fn assert_air_skip_sound<N: DimensionNoises>() {
        let noises = create_noises::<N>();

        let mut skipped = 0;
        for chunk in [(0, 0), (-7, 3), (40, -25), (-300, -120), (1000, 800)] {
            let all = fill_visits(&noises, chunk, i32::MAX, &CornerColumnStore::default());
            let mut kept = fill_visits(&noises, chunk, i32::MIN, &CornerColumnStore::default())
                .into_iter()
                .peekable();
            for (pos, bits) in all {
                if kept.peek().is_some_and(|&(kept_pos, _)| kept_pos == pos) {
                    let (_, kept_bits) = kept.next().expect("peeked");
                    assert_eq!(kept_bits, bits, "density changed at {pos:?} in {chunk:?}");
                } else {
                    assert!(
                        !(f32::from_bits(bits) > 0.0),
                        "skipped solid block {pos:?} in {chunk:?}"
                    );
                    skipped += 1;
                }
            }
            assert!(
                kept.next().is_none(),
                "skip run visited a block the full run did not"
            );
        }
        assert!(skipped > 0, "no cell was skipped");
    }

    /// Neighbors filled through one shared store must match independent fills.
    fn assert_corner_reuse_matches<N: DimensionNoises>() {
        let noises = create_noises::<N>();
        let shared = CornerColumnStore::default();
        for x in -1..=1 {
            for z in -1..=1 {
                let chunk = (x + 30, z - 12);
                assert_eq!(
                    fill_visits(&noises, chunk, i32::MIN, &shared),
                    fill_visits(&noises, chunk, i32::MIN, &CornerColumnStore::default()),
                    "chunk {chunk:?}"
                );
            }
        }
    }

    #[test]
    fn air_column_rejects_rounding_overshoot() {
        let lower = -5.0 * f32::from_bits(1);
        let upper = 0.0_f32;
        assert!(lower <= 0.0 && upper <= 0.0);
        let step = (upper - lower) * (1.0 / 8.0);
        let mut value = lower + step * 0.0;
        let mut values_by_y = [[0.0; super::MAX_INTERP]; 8];
        for values in &mut values_by_y {
            values[0] = value;
            value += step;
        }
        assert!(values_by_y[7][0] > 0.0);
        assert!(!NoiseChunk::<OverworldNoises>::channels_are_nonpositive(
            &values_by_y,
            &[0],
        ));
    }

    #[test]
    fn overworld_corner_reuse_matches() {
        assert_corner_reuse_matches::<OverworldNoises>();
    }

    #[test]
    fn nether_corner_reuse_matches() {
        assert_corner_reuse_matches::<NetherNoises>();
    }

    #[test]
    fn end_corner_reuse_matches() {
        assert_corner_reuse_matches::<EndNoises>();
    }

    #[test]
    fn overworld_air_skip_is_sound() {
        assert_air_skip_sound::<OverworldNoises>();
    }

    #[test]
    fn nether_air_skip_is_sound() {
        assert_air_skip_sound::<NetherNoises>();
    }

    #[test]
    fn end_air_skip_is_sound() {
        assert_air_skip_sound::<EndNoises>();
    }
}
