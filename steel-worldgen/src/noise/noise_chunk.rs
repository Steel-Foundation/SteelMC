//! `NoiseChunk`: cell-based terrain density evaluation with trilinear interpolation.
//!
//! Matches vanilla's `NoiseChunk` + `NoiseBasedChunkGenerator.doFill()` flow.
//!
//! Only the arguments of interpolated density functions are evaluated at cell
//! corners; the outer operations (squeeze, min, etc.) are applied per-block after
//! trilinear interpolation. Identical arguments share a channel.
//!
//! Cell dimensions depend on the dimension's noise settings.

use std::marker::PhantomData;
use std::simd::f32x4;

use glam::IVec3;

use steel_utils::SIMD_BATCH;
use steel_worldgen::density::{
    ChannelDependencyGates, ColumnCache, DimensionNoises, NoiseSettings,
};

use crate::noise::{Beardifier, CornerColumnStore};

/// Maximum number of interpolation channels supported.
const MAX_INTERP: usize = 16;
const INTERPOLATION_LANES: usize = 4;

/// Maximum slice length (`z_corners` * `corners_y`) across all dimensions.
/// Overworld: (16/4+1) * (384/8+1) = 5 * 49 = 245. Rounded up for headroom.
const MAX_SLICE_LEN: usize = 256;
/// The largest Vanilla noise cell height (overworld's is 8).
const MAX_CELL_HEIGHT: usize = 16;
/// Mathematically proven upper bound on `|BlendedNoise::compute|` (`sum(amp) < 1.0`, `|smeared_noise| <= 2.0001`).
const BLENDED_NOISE_MAX_ABS: f32 = 2.01;
/// Conservative negative margin for `sloped_cheese` air culling, well above f32 trilerp rounding error.
const SLOPED_CHEESE_AIR_THRESHOLD: f32 = -1e-3;
/// Corresponding `ch0` (`0.64 * sloped_cheese`) upper bound for guaranteed-air corners.
const CH0_GUARANTEED_AIR_THRESHOLD: f32 = -6.4e-4;
/// Conservative positive margin for `ch0` guaranteed-solid culling, well above f32 trilerp rounding error.
const CH0_GUARANTEED_SOLID_THRESHOLD: f32 = 1.0e-3;
/// Upper bound on `ch0` for solid culling so `(v1 - v0)` rounding stays negligible relative to the threshold.
const CH0_GUARANTEED_SOLID_MAX: f32 = 1000.0;
/// Threshold for same-sign noodle ridge corners to prove `thickness + 1.5 * |ridge| > 0`
/// (thickness >= -0.075 - 0.025 * 2 = -0.125, so 0.125 / 1.5 = 0.08333... plus rounding margin).
const NOODLE_RIDGE_SAFE_THRESHOLD: f32 = 0.0845;
/// Threshold for same-sign ore-vein ridge corners to prove `0.08 - max(|ch6|, |ch7|) < 0`
/// everywhere inside the cell (0.08 plus rounding margin).
const ORE_VEIN_RIDGE_SAFE_THRESHOLD: f32 = 0.081;
/// Ore-veininess threshold at the Y boundary before edge roundoff (0.4 + 0.2).
const ORE_VEIN_EDGE_BASE_THRESHOLD: f32 = 0.6;
/// Ore-veininess threshold reduction per block away from the Y boundary (up to 20 blocks).
const ORE_VEIN_EDGE_SLOPE: f32 = 0.01;
const ORE_VEIN_EDGE_ROUNDOFF_BLOCKS: i32 = 20;
const ORE_VEIN_THRESHOLD_MARGIN: f32 = 1.0e-3;
/// Exact constant `ch0` value at `y >= 256` (`-0.078125 * 0.64`).
const OVERWORLD_TOP_CH0: f32 = -0.078_125_f32 * 0.64_f32;

/// Receiver for [`NoiseChunk::fill_with_solid_spans`].
pub trait NoiseChunkSink<N: DimensionNoises> {
    /// Handles a single evaluated block position.
    fn place_block(
        &mut self,
        local_x: usize,
        world_y: i32,
        local_z: usize,
        density: f32,
        interpolated: &[f32],
        cache: &mut N::ColumnCache,
    );

    /// Handles a contiguous vertical stack of cells whose density is provably
    /// positive throughout and free of ore veins and beardifier influence.
    fn place_solid_span(
        &mut self,
        local_x_start: usize,
        local_z_start: usize,
        cell_width: usize,
        start_world_y: i32,
        height_blocks: usize,
    );
}

struct ClosureSink<F>(F);

impl<N, F> NoiseChunkSink<N> for ClosureSink<F>
where
    N: DimensionNoises,
    F: FnMut(usize, i32, usize, f32, &[f32], &mut N::ColumnCache),
{
    #[inline]
    fn place_block(
        &mut self,
        local_x: usize,
        world_y: i32,
        local_z: usize,
        density: f32,
        interpolated: &[f32],
        cache: &mut N::ColumnCache,
    ) {
        (self.0)(local_x, world_y, local_z, density, interpolated, cache);
    }

    #[inline]
    fn place_solid_span(&mut self, _: usize, _: usize, _: usize, _: i32, _: usize) {}
}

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
    pub fn fill<F>(
        &mut self,
        noises: &N,
        cache: &mut N::ColumnCache,
        beardifier: Option<&Beardifier>,
        unsampled_air_min_y: i32,
        corner_columns: &CornerColumnStore,
        place_block: F,
    ) where
        F: FnMut(usize, i32, usize, f32, &[f32], &mut N::ColumnCache),
    {
        if let Some(gates) = N::channel_dependency_gates()
            && self.corners_y <= u64::BITS as usize
            && self.cell_count_xz <= 4
            && self.interp_count == 8
        {
            let mut sink = ClosureSink(place_block);
            self.fill_tiered::<false, _>(
                noises,
                cache,
                beardifier,
                unsampled_air_min_y,
                corner_columns,
                gates,
                &mut sink,
            );
        } else {
            self.fill_every_channel(
                noises,
                cache,
                beardifier,
                unsampled_air_min_y,
                corner_columns,
                place_block,
            );
        }
    }

    /// Like [`Self::fill`], but collapses cells whose interpolated density is
    /// provably positive throughout (and free of noodle caves, ore veins, and
    /// beardifier contributions) into bulk calls to [`NoiseChunkSink::place_solid_span`].
    pub fn fill_with_solid_spans<S>(
        &mut self,
        noises: &N,
        cache: &mut N::ColumnCache,
        beardifier: Option<&Beardifier>,
        unsampled_air_min_y: i32,
        corner_columns: &CornerColumnStore,
        sink: &mut S,
    ) where
        S: NoiseChunkSink<N>,
    {
        if let Some(gates) = N::channel_dependency_gates()
            && self.corners_y <= u64::BITS as usize
            && self.cell_count_xz <= 4
            && self.interp_count == 8
        {
            self.fill_tiered::<true, _>(
                noises,
                cache,
                beardifier,
                unsampled_air_min_y,
                corner_columns,
                gates,
                sink,
            );
        } else {
            self.fill_every_channel(
                noises,
                cache,
                beardifier,
                unsampled_air_min_y,
                corner_columns,
                |local_x, world_y, local_z, density, interpolated, cache| {
                    sink.place_block(local_x, world_y, local_z, density, interpolated, cache);
                },
            );
        }
    }

    /// [`Self::fill`] for dimensions without channel dependencies.
    #[expect(
        clippy::too_many_lines,
        reason = "keeps the cell interpolation and block traversal together"
    )]
    fn fill_every_channel<F>(
        &mut self,
        noises: &N,
        cache: &mut N::ColumnCache,
        beardifier: Option<&Beardifier>,
        unsampled_air_min_y: i32,
        corner_columns: &CornerColumnStore,
        mut place_block: F,
    ) where
        F: FnMut(usize, i32, usize, f32, &[f32], &mut N::ColumnCache),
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

        // Reuse X partials across Z without changing vanilla's X/Z/Y arithmetic.
        let mut x_partials =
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

                for x_in_cell in 0..cell_width as usize {
                    let factor_x = x_in_cell as f32 / cell_width as f32;
                    let start_weight = f32x4::splat(1.0 - factor_x);
                    let end_weight = f32x4::splat(factor_x);
                    for corner_y in 0..corners_y {
                        let i0 = (z0_base + corner_y) * MAX_INTERP;
                        let i1 = (z1_base + corner_y) * MAX_INTERP;
                        let row = (x_in_cell * corners_y + corner_y) * channel_batches;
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
                            x_partials[row + batch] = [
                                start_weight * left0 + end_weight * right0,
                                start_weight * left1 + end_weight * right1,
                            ];
                        }
                    }
                }

                for x_in_cell in 0..cell_width {
                    let local_x = (cell_x_idx as i32 * cell_width + x_in_cell) as usize;

                    for z_in_cell in 0..cell_width {
                        let factor_z = z_in_cell as f32 / cell_width as f32;
                        let start_weight = f32x4::splat(1.0 - factor_z);
                        let end_weight = f32x4::splat(factor_z);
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
                                (x_in_cell as usize * corners_y + cell_y_idx) * channel_batches;
                            if N::interpolated_count() <= INTERPOLATION_LANES {
                                for (batch, channel) in
                                    (0..interp_count).step_by(INTERPOLATION_LANES).enumerate()
                                {
                                    let [v00, v01] = x_partials[row + batch];
                                    let [v10, v11] = x_partials[row + channel_batches + batch];
                                    let v0 = start_weight * v00 + end_weight * v01;
                                    let v1 = start_weight * v10 + end_weight * v11;
                                    let step = (v1 - v0) * inverse_height;

                                    for (y, values) in
                                        values_by_y.iter_mut().take(y_count).enumerate()
                                    {
                                        let value = v0 + step * f32x4::splat(y as f32);
                                        values[channel..channel + INTERPOLATION_LANES]
                                            .copy_from_slice(&value.to_array());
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

                                            let [v00, v01] = x_partials[row + batch];
                                            let [v10, v11] =
                                                x_partials[row + channel_batches + batch];
                                            let v0 = start_weight * v00 + end_weight * v01;
                                            let v1 = start_weight * v10 + end_weight * v11;
                                            let step = (v1 - v0) * inverse_height;

                                            for (y, values) in
                                                values_by_y.iter_mut().take(y_count).enumerate()
                                            {
                                                let value = v0 + step * f32x4::splat(y as f32);
                                                values[channel..channel + INTERPOLATION_LANES]
                                                    .copy_from_slice(&value.to_array());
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

    #[expect(
        clippy::too_many_arguments,
        reason = "evaluates one masked column pass without extra heap indirection"
    )]
    fn eval_masked_column<const CHANNEL_MASK: u16>(
        noises: &N,
        cache: &mut N::ColumnCache,
        block_x: i32,
        block_z: i32,
        block_ys: &[i32],
        blended_col: &[f32],
        slice_col: &mut [f32],
        mask: u64,
        interp_count: usize,
    ) {
        if mask == 0 {
            return;
        }
        cache.ensure(block_x, block_z, noises);

        let mut indices = [0u8; 64];
        let mut count = 0usize;
        let mut rem = mask;
        while rem != 0 {
            let cy = rem.trailing_zeros() as usize;
            rem &= rem - 1;
            indices[count] = cy as u8;
            count += 1;
        }

        let mut values = [0.0_f32; MAX_INTERP * SIMD_BATCH];
        let mut offset = 0usize;
        while offset + SIMD_BATCH <= count {
            let mut ys = [0i32; SIMD_BATCH];
            let mut blended = [0.0_f32; SIMD_BATCH];
            for lane in 0..SIMD_BATCH {
                let cy = usize::from(indices[offset + lane]);
                ys[lane] = block_ys[cy];
                blended[lane] = blended_col[cy];
            }
            noises.fill_cell_corner_densities_masked_y_simd::<SIMD_BATCH, CHANNEL_MASK>(
                cache,
                block_x,
                ys,
                block_z,
                blended,
                &mut values[..interp_count * SIMD_BATCH],
            );
            for lane in 0..SIMD_BATCH {
                let base = usize::from(indices[offset + lane]) * MAX_INTERP;
                let vbase = lane * interp_count;
                for ch in 0..interp_count {
                    if CHANNEL_MASK & (1_u16 << ch) != 0 {
                        slice_col[base + ch] = values[vbase + ch];
                    }
                }
            }
            offset += SIMD_BATCH;
        }

        if SIMD_BATCH > 4 && offset + 4 <= count {
            let mut ys = [0i32; 4];
            let mut blended = [0.0_f32; 4];
            for lane in 0..4 {
                let cy = usize::from(indices[offset + lane]);
                ys[lane] = block_ys[cy];
                blended[lane] = blended_col[cy];
            }
            noises.fill_cell_corner_densities_masked_y_simd::<4, CHANNEL_MASK>(
                cache,
                block_x,
                ys,
                block_z,
                blended,
                &mut values[..interp_count * 4],
            );
            for lane in 0..4 {
                let base = usize::from(indices[offset + lane]) * MAX_INTERP;
                let vbase = lane * interp_count;
                for ch in 0..interp_count {
                    if CHANNEL_MASK & (1_u16 << ch) != 0 {
                        slice_col[base + ch] = values[vbase + ch];
                    }
                }
            }
            offset += 4;
        }

        while offset < count {
            let cy = usize::from(indices[offset]);
            noises.fill_cell_corner_densities_masked::<CHANNEL_MASK>(
                cache,
                block_x,
                block_ys[cy],
                block_z,
                blended_col[cy],
                &mut values[..interp_count],
            );
            let base = cy * MAX_INTERP;
            for ch in 0..interp_count {
                if CHANNEL_MASK & (1_u16 << ch) != 0 {
                    slice_col[base + ch] = values[ch];
                }
            }
            offset += 1;
        }
    }

    #[expect(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        reason = "tiered dependency-gated noise evaluation keeps all bitmask passes together"
    )]
    fn fill_tiered<const SKIP_SOLID_CELLS: bool, S>(
        &mut self,
        noises: &N,
        cache: &mut N::ColumnCache,
        beardifier: Option<&Beardifier>,
        unsampled_air_min_y: i32,
        corner_columns: &CornerColumnStore,
        gates: ChannelDependencyGates,
        sink: &mut S,
    ) where
        S: NoiseChunkSink<N>,
    {
        const MAX_COLS: usize = 5;
        const MAX_CELLS: usize = 4;
        const MAX_CORNERS_Y: usize = 64;
        const CH0_MASK: u16 = 1 << 0;
        const CH1_MASK: u16 = 1 << 1;
        const CH2_MASK: u16 = 1 << 2;
        const CH3_MASK: u16 = 1 << 3;
        const CH4_MASK: u16 = 1 << 4;
        const CH5_MASK: u16 = 1 << 5;
        const CH6_MASK: u16 = 1 << 6;
        const CH7_MASK: u16 = 1 << 7;

        let cell_width = N::Settings::CELL_WIDTH;
        let cell_height = N::Settings::CELL_HEIGHT;
        let cell_count_xz = self.cell_count_xz;
        let cell_count_y = self.cell_count_y;
        let corners_y = self.corners_y;
        let interp_count = self.interp_count;
        let n_cols = cell_count_xz + 1;
        let first_cell_x = self.first_cell_x;
        let first_cell_z = self.first_cell_z;
        let block_ys: &[i32] = &self.block_ys;
        let y_count = cell_height as usize;
        let all_cells_mask = (1_u64 << cell_count_y) - 1;

        let mut blended_y_mask = 0_u64;
        let mut air_cull_y_mask = 0_u64;
        for (cy, &y) in block_ys.iter().enumerate() {
            if y < gates.blended_y_max_exclusive {
                blended_y_mask |= 1_u64 << cy;
            }
            if y >= gates.min_air_cull_y {
                air_cull_y_mask |= 1_u64 << cy;
            }
        }

        let mut iron_cell_mask = 0_u64;
        let mut copper_cell_mask = 0_u64;
        let mut iron_cell_threshold = [gates.ore_vein_inactive_abs; MAX_CORNERS_Y];
        let mut copper_cell_threshold = [gates.ore_vein_inactive_abs; MAX_CORNERS_Y];
        let vein_edge_threshold =
            |cell_min_y: i32, cell_max_y: i32, min_y: i32, max_exclusive: i32| {
                let start_y = cell_min_y.max(min_y);
                let end_y = cell_max_y.min(max_exclusive);
                let max_edge = (start_y..end_y)
                    .map(|y| (y - min_y).min(max_exclusive - y))
                    .max()
                    .unwrap_or(0)
                    .clamp(0, ORE_VEIN_EDGE_ROUNDOFF_BLOCKS);
                (ORE_VEIN_EDGE_BASE_THRESHOLD
                    - ORE_VEIN_EDGE_SLOPE * max_edge as f32
                    - ORE_VEIN_THRESHOLD_MARGIN)
                    .max(gates.ore_vein_inactive_abs)
            };
        for cy in 0..cell_count_y {
            let cell_min_y = (self.cell_min_y + cy as i32) * cell_height;
            let cell_max_y = cell_min_y + cell_height;
            if cell_max_y > gates.iron_y_min && cell_min_y < gates.iron_y_max_exclusive {
                iron_cell_mask |= 1_u64 << cy;
                iron_cell_threshold[cy] = vein_edge_threshold(
                    cell_min_y,
                    cell_max_y,
                    gates.iron_y_min,
                    gates.iron_y_max_exclusive,
                );
            }
            if cell_max_y > gates.copper_y_min && cell_min_y < gates.copper_y_max_exclusive {
                copper_cell_mask |= 1_u64 << cy;
                copper_cell_threshold[cy] = vein_edge_threshold(
                    cell_min_y,
                    cell_max_y,
                    gates.copper_y_min,
                    gates.copper_y_max_exclusive,
                );
            }
        }
        let ore_vein_cell_mask = iron_cell_mask | copper_cell_mask;

        let chunk_boundary = |cell: i32| cell.rem_euclid(cell_count_xz as i32) == 0;
        let mut from_store = [[false; MAX_COLS]; MAX_COLS];
        let mut users = [[1u8; MAX_COLS]; MAX_COLS];
        let mut base_density = [[[0.0_f32; MAX_CORNERS_Y]; MAX_COLS]; MAX_COLS];
        let mut blended_col = [[[0.0_f32; MAX_CORNERS_Y]; MAX_COLS]; MAX_COLS];
        let mut air_corner = [[0_u64; MAX_COLS]; MAX_COLS];

        // Step 1: Consume shared boundary columns or compute cheap base density (no 3D noise).
        for cx in 0..n_cols {
            let cell_x = first_cell_x + cx as i32;
            let block_x = cell_x * cell_width;
            let x_users: u8 = if chunk_boundary(cell_x) { 2 } else { 1 };
            let slice = &mut *self.slices[cx];

            for cz in 0..n_cols {
                let cell_z = first_cell_z + cz as i32;
                let block_z = cell_z * cell_width;
                let col_users = x_users * if chunk_boundary(cell_z) { 2 } else { 1 };
                users[cx][cz] = col_users;
                let column_base = cz * corners_y * MAX_INTERP;
                let column_len = corners_y * MAX_INTERP;
                let col_slice = &mut slice[column_base..column_base + column_len];

                if col_users > 1
                    && corner_columns.consume((cell_x, cell_z), |stored| {
                        for (corner, src) in col_slice
                            .as_chunks_mut::<MAX_INTERP>()
                            .0
                            .iter_mut()
                            .zip(stored.chunks_exact(interp_count))
                        {
                            corner[..interp_count].copy_from_slice(src);
                        }
                    })
                {
                    from_store[cx][cz] = true;
                    let mut mask = 0_u64;
                    for (cy, &y) in block_ys.iter().enumerate() {
                        let c0 = col_slice[cy * MAX_INTERP];
                        if y >= gates.min_air_cull_y
                            && (c0.is_nan() || c0 <= CH0_GUARANTEED_AIR_THRESHOLD)
                        {
                            mask |= 1_u64 << cy;
                        }
                    }
                    air_corner[cx][cz] = mask;
                    continue;
                }

                for corner in col_slice.as_chunks_mut::<MAX_INTERP>().0 {
                    corner[..interp_count].fill(f32::NAN);
                }

                cache.ensure(block_x, block_z, noises);
                let has_base = noises.fill_sloped_cheese_base_column(
                    cache,
                    block_ys,
                    &mut base_density[cx][cz][..corners_y],
                );
                let mut mask = 0_u64;
                for (cy, &y) in block_ys.iter().enumerate() {
                    if y >= gates.blended_y_max_exclusive {
                        col_slice[cy * MAX_INTERP] = OVERWORLD_TOP_CH0;
                        mask |= 1_u64 << cy;
                    } else if has_base
                        && y >= gates.min_air_cull_y
                        && base_density[cx][cz][cy] + BLENDED_NOISE_MAX_ABS
                            <= SLOPED_CHEESE_AIR_THRESHOLD
                        && base_density[cx][cz][cy] >= -999_990.0
                    {
                        mask |= 1_u64 << cy;
                    }
                }
                air_corner[cx][cz] = mask;
            }
        }

        // Step 2: Cell air-cull eligibility and base-proven air cells.
        let mut cell_can_air_cull = [[0_u64; MAX_CELLS]; MAX_CELLS];
        let mut need_blended_corners = [[0_u64; MAX_COLS]; MAX_COLS];
        let cull_min_y = unsampled_air_min_y.max(gates.min_air_cull_y);
        for cx in 0..cell_count_xz {
            let cell_min_x = (first_cell_x + cx as i32) * cell_width;
            for cz in 0..cell_count_xz {
                let cell_min_z = (first_cell_z + cz as i32) * cell_width;
                let mut can_cull = 0_u64;
                for cy in 0..cell_count_y {
                    let cell_min_world_y = (self.cell_min_y + cy as i32) * cell_height;
                    if cell_min_world_y >= cull_min_y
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
                    {
                        can_cull |= 1_u64 << cy;
                    }
                }
                cell_can_air_cull[cx][cz] = can_cull;

                let corners_air = air_corner[cx][cz]
                    & air_corner[cx + 1][cz]
                    & air_corner[cx][cz + 1]
                    & air_corner[cx + 1][cz + 1];
                let base_air = corners_air & (corners_air >> 1) & can_cull;
                let active = all_cells_mask & !base_air;
                let touched = active | (active << 1);
                need_blended_corners[cx][cz] |= touched;
                need_blended_corners[cx + 1][cz] |= touched;
                need_blended_corners[cx][cz + 1] |= touched;
                need_blended_corners[cx + 1][cz + 1] |= touched;
            }
        }

        // Step 3: Compute BlendedNoise only up to the highest needed Y per column,
        // and refine air corners using exact sloped_cheese = base_density + blended.
        for cx in 0..n_cols {
            let block_x = (first_cell_x + cx as i32) * cell_width;
            let slice = &*self.slices[cx];
            for cz in 0..n_cols {
                let needed = need_blended_corners[cx][cz];
                if needed == 0 {
                    continue;
                }
                let column_base = cz * corners_y * MAX_INTERP;
                let mut missing = 0_u64;
                let mut rem = needed & blended_y_mask;
                while rem != 0 {
                    let cy = rem.trailing_zeros() as usize;
                    rem &= rem - 1;
                    if slice[column_base + cy * MAX_INTERP].is_nan() {
                        missing |= 1_u64 << cy;
                    }
                }
                if missing == 0 {
                    continue;
                }

                let block_z = (first_cell_z + cz as i32) * cell_width;
                // Round up to a multiple of 4 (capped at corners_y) so `BlendedNoise::compute_grid_column`
                // stays 100% on the prepared Y-grid with zero uncached scalar/2-lane tail fallbacks.
                let raw_end_cy = missing.bit_width() as usize;
                let max_blended_cy = blended_y_mask.bit_width() as usize;
                let end_cy = ((raw_end_cy + 3) & !3).min(max_blended_cy);
                noises.compute_noise_column(
                    block_x,
                    &block_ys[..end_cy],
                    block_z,
                    &mut blended_col[cx][cz][..end_cy],
                );

                if !from_store[cx][cz] {
                    let mut check = missing & air_cull_y_mask;
                    while check != 0 {
                        let cy = check.trailing_zeros() as usize;
                        check &= check - 1;
                        let sc = base_density[cx][cz][cy] + blended_col[cx][cz][cy];
                        if (-999_999.0..=SLOPED_CHEESE_AIR_THRESHOLD).contains(&sc) {
                            air_corner[cx][cz] |= 1_u64 << cy;
                        }
                    }
                }
            }
        }

        // Step 4: Recompute sloped-proven air cells and exact ch0 corners needed.
        let mut sloped_air_cells = [[0_u64; MAX_CELLS]; MAX_CELLS];
        let mut need_ch0 = [[0_u64; MAX_COLS]; MAX_COLS];
        for cx in 0..cell_count_xz {
            for cz in 0..cell_count_xz {
                let corners_air = air_corner[cx][cz]
                    & air_corner[cx + 1][cz]
                    & air_corner[cx][cz + 1]
                    & air_corner[cx + 1][cz + 1];
                let air = corners_air & (corners_air >> 1) & cell_can_air_cull[cx][cz];
                sloped_air_cells[cx][cz] = air;
                let active = all_cells_mask & !air;
                let touched = active | (active << 1);
                need_ch0[cx][cz] |= touched;
                need_ch0[cx + 1][cz] |= touched;
                need_ch0[cx][cz + 1] |= touched;
                need_ch0[cx + 1][cz + 1] |= touched;
            }
        }

        // Step 5: Evaluate channel 0 only for corners touching non-sloped-air cells,
        // partitioning shallow vs deep corners so SIMD batches don't straddle the 1.5625 split.
        for cx in 0..n_cols {
            let block_x = (first_cell_x + cx as i32) * cell_width;
            let slice = &mut *self.slices[cx];
            for cz in 0..n_cols {
                let column_base = cz * corners_y * MAX_INTERP;
                let col_slice = &mut slice[column_base..column_base + corners_y * MAX_INTERP];
                let mut missing = 0_u64;
                let mut rem = need_ch0[cx][cz];
                while rem != 0 {
                    let cy = rem.trailing_zeros() as usize;
                    rem &= rem - 1;
                    if col_slice[cy * MAX_INTERP].is_nan() {
                        missing |= 1_u64 << cy;
                    }
                }
                if missing == 0 {
                    continue;
                }
                let block_z = (first_cell_z + cz as i32) * cell_width;
                if from_store[cx][cz] {
                    Self::eval_masked_column::<CH0_MASK>(
                        noises,
                        cache,
                        block_x,
                        block_z,
                        block_ys,
                        &blended_col[cx][cz],
                        col_slice,
                        missing,
                        interp_count,
                    );
                } else {
                    let mut shallow = 0_u64;
                    let mut other = 0_u64;
                    let mut m = missing;
                    while m != 0 {
                        let cy = m.trailing_zeros() as usize;
                        m &= m - 1;
                        let y = block_ys[cy];
                        let sc = base_density[cx][cz][cy] + blended_col[cx][cz][cy];
                        if (-40..=240).contains(&y) && (-1_000_000.0..1.5625).contains(&sc) {
                            shallow |= 1_u64 << cy;
                        } else {
                            other |= 1_u64 << cy;
                        }
                    }
                    Self::eval_masked_column::<CH0_MASK>(
                        noises,
                        cache,
                        block_x,
                        block_z,
                        block_ys,
                        &blended_col[cx][cz],
                        col_slice,
                        shallow,
                        interp_count,
                    );
                    Self::eval_masked_column::<CH0_MASK>(
                        noises,
                        cache,
                        block_x,
                        block_z,
                        block_ys,
                        &blended_col[cx][cz],
                        col_slice,
                        other,
                        interp_count,
                    );
                }
            }
        }

        // Step 6: Compute exact non-positive ch0 air cells, guaranteed-solid ch0 corners,
        // and Tier-1 masks for ch1 (noodle) & ch5 (ore vein).
        let mut nonpos_ch0 = [[0_u64; MAX_COLS]; MAX_COLS];
        let mut solid_ch0 = [[0_u64; MAX_COLS]; MAX_COLS];
        for cx in 0..n_cols {
            let slice = &*self.slices[cx];
            for cz in 0..n_cols {
                let column_base = cz * corners_y * MAX_INTERP;
                let mut nonpos_mask = 0_u64;
                let mut solid_mask = 0_u64;
                for cy in 0..corners_y {
                    let c0 = slice[column_base + cy * MAX_INTERP];
                    if c0 <= 0.0 {
                        nonpos_mask |= 1_u64 << cy;
                    } else if SKIP_SOLID_CELLS
                        && (CH0_GUARANTEED_SOLID_THRESHOLD..=CH0_GUARANTEED_SOLID_MAX).contains(&c0)
                    {
                        solid_mask |= 1_u64 << cy;
                    }
                }
                nonpos_ch0[cx][cz] = nonpos_mask;
                solid_ch0[cx][cz] = solid_mask;
            }
        }

        let mut exact_air_cells = [[0_u64; MAX_CELLS]; MAX_CELLS];
        let mut need_ch1 = [[0_u64; MAX_COLS]; MAX_COLS];
        let mut need_ch5 = [[0_u64; MAX_COLS]; MAX_COLS];
        for cx in 0..cell_count_xz {
            let cell_min_x = (first_cell_x + cx as i32) * cell_width;
            for cz in 0..cell_count_xz {
                let cell_min_z = (first_cell_z + cz as i32) * cell_width;
                let mut exact_cull = cell_can_air_cull[cx][cz];
                if unsampled_air_min_y < gates.min_air_cull_y {
                    for cy in 0..cell_count_y {
                        let cell_min_world_y = (self.cell_min_y + cy as i32) * cell_height;
                        if cell_min_world_y >= unsampled_air_min_y
                            && cell_min_world_y < gates.min_air_cull_y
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
                        {
                            exact_cull |= 1_u64 << cy;
                        }
                    }
                }
                let nonpos_4 = nonpos_ch0[cx][cz]
                    & nonpos_ch0[cx + 1][cz]
                    & nonpos_ch0[cx][cz + 1]
                    & nonpos_ch0[cx + 1][cz + 1];
                exact_air_cells[cx][cz] =
                    sloped_air_cells[cx][cz] | (nonpos_4 & (nonpos_4 >> 1) & exact_cull);

                let active = all_cells_mask & !sloped_air_cells[cx][cz];
                let touched_noodle = active | (active << 1);
                need_ch1[cx][cz] |= touched_noodle;
                need_ch1[cx + 1][cz] |= touched_noodle;
                need_ch1[cx][cz + 1] |= touched_noodle;
                need_ch1[cx + 1][cz + 1] |= touched_noodle;

                let vein_cells = active & ore_vein_cell_mask;
                let touched_vein = vein_cells | (vein_cells << 1);
                need_ch5[cx][cz] |= touched_vein;
                need_ch5[cx + 1][cz] |= touched_vein;
                need_ch5[cx][cz + 1] |= touched_vein;
                need_ch5[cx + 1][cz + 1] |= touched_vein;
            }
        }

        // Evaluate ch1 and ch5 only where missing.
        for cx in 0..n_cols {
            let block_x = (first_cell_x + cx as i32) * cell_width;
            let slice = &mut *self.slices[cx];
            for cz in 0..n_cols {
                let block_z = (first_cell_z + cz as i32) * cell_width;
                let column_base = cz * corners_y * MAX_INTERP;
                let col_slice = &mut slice[column_base..column_base + corners_y * MAX_INTERP];

                let mut m1 = 0_u64;
                let mut rem = need_ch1[cx][cz];
                while rem != 0 {
                    let cy = rem.trailing_zeros() as usize;
                    rem &= rem - 1;
                    if col_slice[cy * MAX_INTERP + gates.noodle_gate_channel].is_nan() {
                        m1 |= 1_u64 << cy;
                    }
                }
                Self::eval_masked_column::<CH1_MASK>(
                    noises,
                    cache,
                    block_x,
                    block_z,
                    block_ys,
                    &blended_col[cx][cz],
                    col_slice,
                    m1,
                    interp_count,
                );

                let mut m5 = 0_u64;
                let mut rem = need_ch5[cx][cz];
                while rem != 0 {
                    let cy = rem.trailing_zeros() as usize;
                    rem &= rem - 1;
                    if col_slice[cy * MAX_INTERP + gates.ore_vein_gate_channel].is_nan() {
                        m5 |= 1_u64 << cy;
                    }
                }
                Self::eval_masked_column::<CH5_MASK>(
                    noises,
                    cache,
                    block_x,
                    block_z,
                    block_ys,
                    &blended_col[cx][cz],
                    col_slice,
                    m5,
                    interp_count,
                );
            }
        }

        // Step 7: Determine active noodle/vein cells and evaluate Tier-2 channels
        // staggered by ridge agreement: ch3 -> ch4 -> ch2 (noodle) and ch6 -> ch7 (ore vein).
        let mut noodle_inactive_corner = [[0_u64; MAX_COLS]; MAX_COLS];
        for cx in 0..n_cols {
            let slice = &*self.slices[cx];
            for (cz, slot) in noodle_inactive_corner[cx]
                .iter_mut()
                .enumerate()
                .take(n_cols)
            {
                let column_base = cz * corners_y * MAX_INTERP;
                let mut n_inact = 0_u64;
                for cy in 0..corners_y {
                    let c1 = slice[column_base + cy * MAX_INTERP + gates.noodle_gate_channel];
                    if (gates.noodle_inactive_min..=gates.noodle_inactive_max).contains(&c1) {
                        n_inact |= 1_u64 << cy;
                    }
                }
                *slot = n_inact;
            }
        }

        // Cells provably solid in ch0 and free of beardifier influence: when SKIP_SOLID_CELLS
        // is enabled, proving noodle > 0 via ridge corner agreement clears noodle_active_cells.
        let mut solid_ch0_cells = [[0_u64; MAX_CELLS]; MAX_CELLS];
        let mut noodle_active_cells = [[0_u64; MAX_CELLS]; MAX_CELLS];
        let mut vein_active_cells = [[0_u64; MAX_CELLS]; MAX_CELLS];
        let mut need_ch3 = [[0_u64; MAX_COLS]; MAX_COLS];
        let mut need_ch6 = [[0_u64; MAX_COLS]; MAX_COLS];
        for cx in 0..cell_count_xz {
            let cell_min_x = (first_cell_x + cx as i32) * cell_width;
            let s0 = &*self.slices[cx];
            let s1 = &*self.slices[cx + 1];
            for cz in 0..cell_count_xz {
                let cell_min_z = (first_cell_z + cz as i32) * cell_width;
                let active = all_cells_mask & !sloped_air_cells[cx][cz];

                if SKIP_SOLID_CELLS {
                    let pos_4 = solid_ch0[cx][cz]
                        & solid_ch0[cx + 1][cz]
                        & solid_ch0[cx][cz + 1]
                        & solid_ch0[cx + 1][cz + 1];
                    let mut candidate = active & pos_4 & (pos_4 >> 1);
                    if let Some(beard) = beardifier {
                        let mut rem = candidate;
                        while rem != 0 {
                            let cy = rem.trailing_zeros() as usize;
                            rem &= rem - 1;
                            let cell_min_world_y = (self.cell_min_y + cy as i32) * cell_height;
                            if beard.may_affect(
                                IVec3::new(cell_min_x, cell_min_world_y, cell_min_z),
                                IVec3::new(
                                    cell_min_x + cell_width - 1,
                                    cell_min_world_y + cell_height - 1,
                                    cell_min_z + cell_width - 1,
                                ),
                            ) {
                                candidate &= !(1_u64 << cy);
                            }
                        }
                    }
                    solid_ch0_cells[cx][cz] = candidate;
                }

                let n_inact_4 = noodle_inactive_corner[cx][cz]
                    & noodle_inactive_corner[cx + 1][cz]
                    & noodle_inactive_corner[cx][cz + 1]
                    & noodle_inactive_corner[cx + 1][cz + 1];
                let n_act = active & !(n_inact_4 & (n_inact_4 >> 1));
                noodle_active_cells[cx][cz] = n_act;
                let touched_n = n_act | (n_act << 1);
                need_ch3[cx][cz] |= touched_n;
                need_ch3[cx + 1][cz] |= touched_n;
                need_ch3[cx][cz + 1] |= touched_n;
                need_ch3[cx + 1][cz + 1] |= touched_n;

                // Y-dependent ore-vein gate: check all 8 corners against each cell's real edge threshold.
                let z0_base = cz * corners_y;
                let z1_base = (cz + 1) * corners_y;
                let mut v_act = 0_u64;
                let mut rem_v = active & ore_vein_cell_mask;
                while rem_v != 0 {
                    let cy = rem_v.trailing_zeros() as usize;
                    rem_v &= rem_v - 1;
                    let bit = 1_u64 << cy;
                    let i0 = (z0_base + cy) * MAX_INTERP + gates.ore_vein_gate_channel;
                    let i1 = (z1_base + cy) * MAX_INTERP + gates.ore_vein_gate_channel;
                    let c5_corners = [
                        s0[i0],
                        s0[i0 + MAX_INTERP],
                        s0[i1],
                        s0[i1 + MAX_INTERP],
                        s1[i0],
                        s1[i0 + MAX_INTERP],
                        s1[i1],
                        s1[i1 + MAX_INTERP],
                    ];
                    let is_iron = iron_cell_mask & bit != 0
                        && c5_corners.iter().any(|&v| v <= -iron_cell_threshold[cy]);
                    let is_copper = copper_cell_mask & bit != 0
                        && c5_corners.iter().any(|&v| v >= copper_cell_threshold[cy]);
                    if is_iron || is_copper {
                        v_act |= bit;
                    }
                }
                vein_active_cells[cx][cz] = v_act;
                let touched_v = v_act | (v_act << 1);
                need_ch6[cx][cz] |= touched_v;
                need_ch6[cx + 1][cz] |= touched_v;
                need_ch6[cx][cz + 1] |= touched_v;
                need_ch6[cx + 1][cz + 1] |= touched_v;
            }
        }

        // Sub-pass 7a: evaluate ch3 (noodle ridge A) and ch6 (ore vein A).
        for cx in 0..n_cols {
            let block_x = (first_cell_x + cx as i32) * cell_width;
            let slice = &mut *self.slices[cx];
            for cz in 0..n_cols {
                let block_z = (first_cell_z + cz as i32) * cell_width;
                let column_base = cz * corners_y * MAX_INTERP;
                let col_slice = &mut slice[column_base..column_base + corners_y * MAX_INTERP];

                let mut m3 = 0_u64;
                let mut rem = need_ch3[cx][cz];
                while rem != 0 {
                    let cy = rem.trailing_zeros() as usize;
                    rem &= rem - 1;
                    if col_slice[cy * MAX_INTERP + 3].is_nan() {
                        m3 |= 1_u64 << cy;
                    }
                }
                Self::eval_masked_column::<CH3_MASK>(
                    noises,
                    cache,
                    block_x,
                    block_z,
                    block_ys,
                    &blended_col[cx][cz],
                    col_slice,
                    m3,
                    interp_count,
                );

                let mut m6 = 0_u64;
                let mut rem = need_ch6[cx][cz];
                while rem != 0 {
                    let cy = rem.trailing_zeros() as usize;
                    rem &= rem - 1;
                    if col_slice[cy * MAX_INTERP + 6].is_nan() {
                        m6 |= 1_u64 << cy;
                    }
                }
                Self::eval_masked_column::<CH6_MASK>(
                    noises,
                    cache,
                    block_x,
                    block_z,
                    block_ys,
                    &blended_col[cx][cz],
                    col_slice,
                    m6,
                    interp_count,
                );
            }
        }

        // Cull noodle cells resolved by ch3 (same-sign |ch3| >= NOODLE_RIDGE_SAFE_THRESHOLD
        // on solid ch0 cells) and vein cells resolved by ch6 (same-sign |ch6| >= ORE_VEIN_RIDGE_SAFE_THRESHOLD).
        let mut ch3_pos = [[0_u64; MAX_COLS]; MAX_COLS];
        let mut ch3_neg = [[0_u64; MAX_COLS]; MAX_COLS];
        let mut ch6_pos = [[0_u64; MAX_COLS]; MAX_COLS];
        let mut ch6_neg = [[0_u64; MAX_COLS]; MAX_COLS];
        for cx in 0..n_cols {
            let slice = &*self.slices[cx];
            for cz in 0..n_cols {
                let column_base = cz * corners_y * MAX_INTERP;
                if SKIP_SOLID_CELLS {
                    let mut p3 = 0_u64;
                    let mut n3 = 0_u64;
                    let mut rem = need_ch3[cx][cz];
                    while rem != 0 {
                        let cy = rem.trailing_zeros() as usize;
                        rem &= rem - 1;
                        let v = slice[column_base + cy * MAX_INTERP + 3];
                        if v >= NOODLE_RIDGE_SAFE_THRESHOLD {
                            p3 |= 1_u64 << cy;
                        } else if v <= -NOODLE_RIDGE_SAFE_THRESHOLD {
                            n3 |= 1_u64 << cy;
                        }
                    }
                    ch3_pos[cx][cz] = p3;
                    ch3_neg[cx][cz] = n3;
                }
                let mut p6 = 0_u64;
                let mut n6 = 0_u64;
                let mut rem = need_ch6[cx][cz];
                while rem != 0 {
                    let cy = rem.trailing_zeros() as usize;
                    rem &= rem - 1;
                    let v = slice[column_base + cy * MAX_INTERP + 6];
                    if v >= ORE_VEIN_RIDGE_SAFE_THRESHOLD {
                        p6 |= 1_u64 << cy;
                    } else if v <= -ORE_VEIN_RIDGE_SAFE_THRESHOLD {
                        n6 |= 1_u64 << cy;
                    }
                }
                ch6_pos[cx][cz] = p6;
                ch6_neg[cx][cz] = n6;
            }
        }

        let mut need_ch4 = [[0_u64; MAX_COLS]; MAX_COLS];
        let mut need_ch7 = [[0_u64; MAX_COLS]; MAX_COLS];
        for cx in 0..cell_count_xz {
            for cz in 0..cell_count_xz {
                if SKIP_SOLID_CELLS {
                    let p3_4 = ch3_pos[cx][cz]
                        & ch3_pos[cx + 1][cz]
                        & ch3_pos[cx][cz + 1]
                        & ch3_pos[cx + 1][cz + 1];
                    let n3_4 = ch3_neg[cx][cz]
                        & ch3_neg[cx + 1][cz]
                        & ch3_neg[cx][cz + 1]
                        & ch3_neg[cx + 1][cz + 1];
                    let ch3_safe =
                        ((p3_4 & (p3_4 >> 1)) | (n3_4 & (n3_4 >> 1))) & solid_ch0_cells[cx][cz];
                    noodle_active_cells[cx][cz] &= !ch3_safe;
                }
                let n_act = noodle_active_cells[cx][cz];
                let touched_n = n_act | (n_act << 1);
                need_ch4[cx][cz] |= touched_n;
                need_ch4[cx + 1][cz] |= touched_n;
                need_ch4[cx][cz + 1] |= touched_n;
                need_ch4[cx + 1][cz + 1] |= touched_n;

                let p6_4 = ch6_pos[cx][cz]
                    & ch6_pos[cx + 1][cz]
                    & ch6_pos[cx][cz + 1]
                    & ch6_pos[cx + 1][cz + 1];
                let n6_4 = ch6_neg[cx][cz]
                    & ch6_neg[cx + 1][cz]
                    & ch6_neg[cx][cz + 1]
                    & ch6_neg[cx + 1][cz + 1];
                let ch6_safe = (p6_4 & (p6_4 >> 1)) | (n6_4 & (n6_4 >> 1));
                vein_active_cells[cx][cz] &= !ch6_safe;
                let v_act = vein_active_cells[cx][cz];
                let touched_v = v_act | (v_act << 1);
                need_ch7[cx][cz] |= touched_v;
                need_ch7[cx + 1][cz] |= touched_v;
                need_ch7[cx][cz + 1] |= touched_v;
                need_ch7[cx + 1][cz + 1] |= touched_v;
            }
        }

        // Sub-pass 7b: evaluate ch4 (noodle ridge B) and ch7 (ore vein B) only where still active.
        for cx in 0..n_cols {
            let block_x = (first_cell_x + cx as i32) * cell_width;
            let slice = &mut *self.slices[cx];
            for cz in 0..n_cols {
                let block_z = (first_cell_z + cz as i32) * cell_width;
                let column_base = cz * corners_y * MAX_INTERP;
                let col_slice = &mut slice[column_base..column_base + corners_y * MAX_INTERP];

                let mut m4 = 0_u64;
                let mut rem = need_ch4[cx][cz];
                while rem != 0 {
                    let cy = rem.trailing_zeros() as usize;
                    rem &= rem - 1;
                    if col_slice[cy * MAX_INTERP + 4].is_nan() {
                        m4 |= 1_u64 << cy;
                    }
                }
                Self::eval_masked_column::<CH4_MASK>(
                    noises,
                    cache,
                    block_x,
                    block_z,
                    block_ys,
                    &blended_col[cx][cz],
                    col_slice,
                    m4,
                    interp_count,
                );

                let mut m7 = 0_u64;
                let mut rem = need_ch7[cx][cz];
                while rem != 0 {
                    let cy = rem.trailing_zeros() as usize;
                    rem &= rem - 1;
                    if col_slice[cy * MAX_INTERP + 7].is_nan() {
                        m7 |= 1_u64 << cy;
                    }
                }
                Self::eval_masked_column::<CH7_MASK>(
                    noises,
                    cache,
                    block_x,
                    block_z,
                    block_ys,
                    &blended_col[cx][cz],
                    col_slice,
                    m7,
                    interp_count,
                );
            }
        }

        // Cull remaining noodle cells resolved by ch4 and vein cells resolved by ch7.
        let mut ch4_pos = [[0_u64; MAX_COLS]; MAX_COLS];
        let mut ch4_neg = [[0_u64; MAX_COLS]; MAX_COLS];
        let mut ch7_pos = [[0_u64; MAX_COLS]; MAX_COLS];
        let mut ch7_neg = [[0_u64; MAX_COLS]; MAX_COLS];
        for cx in 0..n_cols {
            let slice = &*self.slices[cx];
            for cz in 0..n_cols {
                let column_base = cz * corners_y * MAX_INTERP;
                if SKIP_SOLID_CELLS {
                    let mut p4 = 0_u64;
                    let mut n4 = 0_u64;
                    let mut rem = need_ch4[cx][cz];
                    while rem != 0 {
                        let cy = rem.trailing_zeros() as usize;
                        rem &= rem - 1;
                        let v = slice[column_base + cy * MAX_INTERP + 4];
                        if v >= NOODLE_RIDGE_SAFE_THRESHOLD {
                            p4 |= 1_u64 << cy;
                        } else if v <= -NOODLE_RIDGE_SAFE_THRESHOLD {
                            n4 |= 1_u64 << cy;
                        }
                    }
                    ch4_pos[cx][cz] = p4;
                    ch4_neg[cx][cz] = n4;
                }
                let mut p7 = 0_u64;
                let mut n7 = 0_u64;
                let mut rem = need_ch7[cx][cz];
                while rem != 0 {
                    let cy = rem.trailing_zeros() as usize;
                    rem &= rem - 1;
                    let v = slice[column_base + cy * MAX_INTERP + 7];
                    if v >= ORE_VEIN_RIDGE_SAFE_THRESHOLD {
                        p7 |= 1_u64 << cy;
                    } else if v <= -ORE_VEIN_RIDGE_SAFE_THRESHOLD {
                        n7 |= 1_u64 << cy;
                    }
                }
                ch7_pos[cx][cz] = p7;
                ch7_neg[cx][cz] = n7;
            }
        }

        let mut need_ch2 = [[0_u64; MAX_COLS]; MAX_COLS];
        for cx in 0..cell_count_xz {
            for cz in 0..cell_count_xz {
                if SKIP_SOLID_CELLS {
                    let p4_4 = ch4_pos[cx][cz]
                        & ch4_pos[cx + 1][cz]
                        & ch4_pos[cx][cz + 1]
                        & ch4_pos[cx + 1][cz + 1];
                    let n4_4 = ch4_neg[cx][cz]
                        & ch4_neg[cx + 1][cz]
                        & ch4_neg[cx][cz + 1]
                        & ch4_neg[cx + 1][cz + 1];
                    let ch4_safe =
                        ((p4_4 & (p4_4 >> 1)) | (n4_4 & (n4_4 >> 1))) & solid_ch0_cells[cx][cz];
                    noodle_active_cells[cx][cz] &= !ch4_safe;
                }
                let n_act = noodle_active_cells[cx][cz];
                let touched_n = n_act | (n_act << 1);
                need_ch2[cx][cz] |= touched_n;
                need_ch2[cx + 1][cz] |= touched_n;
                need_ch2[cx][cz + 1] |= touched_n;
                need_ch2[cx + 1][cz + 1] |= touched_n;

                let p7_4 = ch7_pos[cx][cz]
                    & ch7_pos[cx + 1][cz]
                    & ch7_pos[cx][cz + 1]
                    & ch7_pos[cx + 1][cz + 1];
                let n7_4 = ch7_neg[cx][cz]
                    & ch7_neg[cx + 1][cz]
                    & ch7_neg[cx][cz + 1]
                    & ch7_neg[cx + 1][cz + 1];
                let ch7_safe = (p7_4 & (p7_4 >> 1)) | (n7_4 & (n7_4 >> 1));
                vein_active_cells[cx][cz] &= !ch7_safe;
            }
        }

        // Sub-pass 7c: evaluate ch2 (noodle thickness) only for cells still noodle-active.
        for cx in 0..n_cols {
            let block_x = (first_cell_x + cx as i32) * cell_width;
            let slice = &mut *self.slices[cx];
            for cz in 0..n_cols {
                let block_z = (first_cell_z + cz as i32) * cell_width;
                let column_base = cz * corners_y * MAX_INTERP;
                let col_slice = &mut slice[column_base..column_base + corners_y * MAX_INTERP];

                let mut m2 = 0_u64;
                let mut rem = need_ch2[cx][cz];
                while rem != 0 {
                    let cy = rem.trailing_zeros() as usize;
                    rem &= rem - 1;
                    if col_slice[cy * MAX_INTERP + 2].is_nan() {
                        m2 |= 1_u64 << cy;
                    }
                }
                Self::eval_masked_column::<CH2_MASK>(
                    noises,
                    cache,
                    block_x,
                    block_z,
                    block_ys,
                    &blended_col[cx][cz],
                    col_slice,
                    m2,
                    interp_count,
                );
            }
        }

        // Step 8: Share newly computed boundary columns with neighboring chunks.
        for cx in 0..n_cols {
            let cell_x = first_cell_x + cx as i32;
            let slice = &*self.slices[cx];
            for cz in 0..n_cols {
                if from_store[cx][cz] || users[cx][cz] <= 1 {
                    continue;
                }
                let cell_z = first_cell_z + cz as i32;
                let column_base = cz * corners_y * MAX_INTERP;
                let column_len = corners_y * MAX_INTERP;
                corner_columns.produce((cell_x, cell_z), users[cx][cz], || {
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

        // Step 9: Trilinear interpolation with scalar ch0 fast-path for ~75% of active cells.
        let inv_height_scalar = 1.0_f32 / cell_height as f32;
        let inverse_height = f32x4::splat(inv_height_scalar);
        // Interpolated along X first, matching vanilla's X/Z/Y arithmetic.
        let mut x_ch0 = [[[0.0_f32; 2]; MAX_CORNERS_Y]; 4];
        let mut x_vec = [[[[f32x4::splat(0.0); 2]; 2]; MAX_CORNERS_Y]; 4];
        let mut ch0_ys = [0.0_f32; MAX_CELL_HEIGHT];
        let mut values_by_y = [[0.0_f32; MAX_INTERP]; MAX_CELL_HEIGHT];
        let mut beard_column = beardifier.map(|_| vec![0.0_f32; cell_count_y * y_count]);

        for cell_x_idx in 0..cell_count_xz {
            let s0: &[f32] = &self.slices[cell_x_idx][..];
            let s1: &[f32] = &self.slices[cell_x_idx + 1][..];
            let cell_min_x = (first_cell_x + cell_x_idx as i32) * cell_width;

            for cell_z_idx in 0..cell_count_xz {
                let active = all_cells_mask & !sloped_air_cells[cell_x_idx][cell_z_idx];
                if active == 0 {
                    continue;
                }

                let z0_base = cell_z_idx * corners_y;
                let z1_base = (cell_z_idx + 1) * corners_y;
                let cell_min_z = (first_cell_z + cell_z_idx as i32) * cell_width;
                let noodle_act = noodle_active_cells[cell_x_idx][cell_z_idx];
                let vein_act = vein_active_cells[cell_x_idx][cell_z_idx];
                let exact_air = exact_air_cells[cell_x_idx][cell_z_idx];

                let solid_cells = if SKIP_SOLID_CELLS {
                    solid_ch0_cells[cell_x_idx][cell_z_idx] & !noodle_act & !vein_act
                } else {
                    0
                };

                if SKIP_SOLID_CELLS && solid_cells != 0 {
                    let x_origin = cell_x_idx * cell_width as usize;
                    let z_origin = cell_z_idx * cell_width as usize;
                    let mut rem_solid = solid_cells;
                    while rem_solid != 0 {
                        let run_start = rem_solid.trailing_zeros() as usize;
                        let run_len = (rem_solid >> run_start).trailing_ones() as usize;
                        let run_mask = (u64::MAX >> (u64::BITS as usize - run_len)) << run_start;
                        rem_solid &= !run_mask;
                        let start_world_y = (self.cell_min_y + run_start as i32) * cell_height;
                        sink.place_solid_span(
                            x_origin,
                            z_origin,
                            cell_width as usize,
                            start_world_y,
                            run_len * y_count,
                        );
                    }
                }

                let interp_cells = active & !solid_cells;
                if interp_cells == 0 {
                    continue;
                }

                let touched_ch0 = interp_cells | (interp_cells << 1);
                let touched_b0 = noodle_act | (noodle_act << 1);
                let touched_b1 = (noodle_act | vein_act) | ((noodle_act | vein_act) << 1);

                for x_in_cell in 0..cell_width as usize {
                    let end_x = x_in_cell as f32 / cell_width as f32;
                    let start_x = 1.0 - end_x;
                    let end_x_v = f32x4::splat(end_x);
                    let start_x_v = f32x4::splat(start_x);

                    let mut rem = touched_ch0;
                    while rem != 0 {
                        let cy = rem.trailing_zeros() as usize;
                        rem &= rem - 1;
                        let i0 = (z0_base + cy) * MAX_INTERP;
                        let i1 = (z1_base + cy) * MAX_INTERP;
                        let l0 = s0[i0];
                        let l1 = s0[i1];
                        let r0 = s1[i0];
                        let r1 = s1[i1];
                        x_ch0[x_in_cell][cy] =
                            [start_x * l0 + end_x * r0, start_x * l1 + end_x * r1];
                    }

                    let mut rem = touched_b0;
                    while rem != 0 {
                        let cy = rem.trailing_zeros() as usize;
                        rem &= rem - 1;
                        let i0 = (z0_base + cy) * MAX_INTERP;
                        let i1 = (z1_base + cy) * MAX_INTERP;
                        let l0 = f32x4::from_slice(&s0[i0..i0 + 4]);
                        let l1 = f32x4::from_slice(&s0[i1..i1 + 4]);
                        let r0 = f32x4::from_slice(&s1[i0..i0 + 4]);
                        let r1 = f32x4::from_slice(&s1[i1..i1 + 4]);
                        x_vec[x_in_cell][cy][0] =
                            [start_x_v * l0 + end_x_v * r0, start_x_v * l1 + end_x_v * r1];
                    }

                    let mut rem = touched_b1;
                    while rem != 0 {
                        let cy = rem.trailing_zeros() as usize;
                        rem &= rem - 1;
                        let i0 = (z0_base + cy) * MAX_INTERP + 4;
                        let i1 = (z1_base + cy) * MAX_INTERP + 4;
                        let l0 = f32x4::from_slice(&s0[i0..i0 + 4]);
                        let l1 = f32x4::from_slice(&s0[i1..i1 + 4]);
                        let r0 = f32x4::from_slice(&s1[i0..i0 + 4]);
                        let r1 = f32x4::from_slice(&s1[i1..i1 + 4]);
                        x_vec[x_in_cell][cy][1] =
                            [start_x_v * l0 + end_x_v * r0, start_x_v * l1 + end_x_v * r1];
                    }
                }

                for x_in_cell in 0..cell_width {
                    let local_x = (cell_x_idx as i32 * cell_width + x_in_cell) as usize;
                    let x_idx = x_in_cell as usize;

                    for z_in_cell in 0..cell_width {
                        let end_z = z_in_cell as f32 / cell_width as f32;
                        let start_z = 1.0 - end_z;
                        let end_z_v = f32x4::splat(end_z);
                        let start_z_v = f32x4::splat(start_z);
                        let local_z = (cell_z_idx as i32 * cell_width + z_in_cell) as usize;
                        if let Some((beard, samples)) = beardifier.zip(beard_column.as_mut()) {
                            beard.fill_column(
                                cell_min_x + x_in_cell,
                                cell_min_z + z_in_cell,
                                self.cell_min_y * cell_height,
                                samples,
                            );
                        }

                        // Walk remaining non-solid active cells top-to-bottom matching Vanilla's `(0..cell_count_y).rev()`.
                        let mut rem_cells = interp_cells;
                        while rem_cells != 0 {
                            let cell_y_idx = (u64::BITS - 1 - rem_cells.leading_zeros()) as usize;
                            let bit = 1_u64 << cell_y_idx;
                            rem_cells &= !bit;

                            let cell_world_y = (self.cell_min_y + cell_y_idx as i32) * cell_height;
                            let has_noodle = noodle_act & bit != 0;
                            let has_vein = vein_act & bit != 0;
                            let check_exact_air = exact_air & bit != 0;

                            if !has_noodle && !has_vein {
                                let [v00, v01] = x_ch0[x_idx][cell_y_idx];
                                let [v10, v11] = x_ch0[x_idx][cell_y_idx + 1];
                                let v0 = start_z * v00 + end_z * v01;
                                let v1 = start_z * v10 + end_z * v11;
                                let step = (v1 - v0) * inv_height_scalar;
                                let mut all_nonpos = true;
                                for (y, slot) in ch0_ys.iter_mut().take(y_count).enumerate() {
                                    let value = v0 + step * y as f32;
                                    *slot = value;
                                    all_nonpos &= value <= 0.0;
                                }
                                if check_exact_air && all_nonpos {
                                    continue;
                                }
                                for y_in_cell in (0..y_count).rev() {
                                    let c = ch0_ys[y_in_cell].clamp(-1.0, 1.0);
                                    let mut density = (c / 2.0 - c * c * c / 24.0) + 0.0;
                                    if let Some(samples) = &beard_column {
                                        density += samples[cell_y_idx * y_count + y_in_cell];
                                    }
                                    sink.place_block(
                                        local_x,
                                        cell_world_y + y_in_cell as i32,
                                        local_z,
                                        density,
                                        &[],
                                        cache,
                                    );
                                }
                                continue;
                            }

                            if has_noodle {
                                let [v00, v01] = x_vec[x_idx][cell_y_idx][0];
                                let [v10, v11] = x_vec[x_idx][cell_y_idx + 1][0];
                                let v0 = start_z_v * v00 + end_z_v * v01;
                                let v1 = start_z_v * v10 + end_z_v * v11;
                                let step = (v1 - v0) * inverse_height;
                                for (y, values) in values_by_y.iter_mut().take(y_count).enumerate()
                                {
                                    let value = v0 + step * f32x4::splat(y as f32);
                                    values[0..4].copy_from_slice(&value.to_array());
                                }
                            } else {
                                let [v00, v01] = x_ch0[x_idx][cell_y_idx];
                                let [v10, v11] = x_ch0[x_idx][cell_y_idx + 1];
                                let v0 = start_z * v00 + end_z * v01;
                                let v1 = start_z * v10 + end_z * v11;
                                let step = (v1 - v0) * inv_height_scalar;
                                for (y, values) in values_by_y.iter_mut().take(y_count).enumerate()
                                {
                                    values[0] = v0 + step * y as f32;
                                }
                            }

                            if check_exact_air
                                && values_by_y[..y_count].iter().all(|values| values[0] <= 0.0)
                            {
                                continue;
                            }

                            let [v00, v01] = x_vec[x_idx][cell_y_idx][1];
                            let [v10, v11] = x_vec[x_idx][cell_y_idx + 1][1];
                            let v0 = start_z_v * v00 + end_z_v * v01;
                            let v1 = start_z_v * v10 + end_z_v * v11;
                            let step = (v1 - v0) * inverse_height;
                            for (y, values) in values_by_y.iter_mut().take(y_count).enumerate() {
                                let value = v0 + step * f32x4::splat(y as f32);
                                values[4..8].copy_from_slice(&value.to_array());
                            }

                            for y_in_cell in (0..y_count).rev() {
                                let world_y = cell_world_y + y_in_cell as i32;
                                let interpolated = &values_by_y[y_in_cell][..interp_count];
                                let mut density = if has_noodle {
                                    noises.combine_interpolated(cache, interpolated, 0, world_y, 0)
                                } else {
                                    let c = interpolated[0].clamp(-1.0, 1.0);
                                    (c / 2.0 - c * c * c / 24.0) + 0.0
                                };
                                if let Some(samples) = &beard_column {
                                    density += samples[cell_y_idx * y_count + y_in_cell];
                                }
                                let vein_slice = if has_vein { interpolated } else { &[] };
                                sink.place_block(
                                    local_x, world_y, local_z, density, vein_slice, cache,
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    fn channels_are_nonpositive(values_by_y: &[[f32; MAX_INTERP]], channels: &[usize]) -> bool {
        values_by_y
            .iter()
            .all(|values| channels.iter().all(|&channel| values[channel] <= 0.0))
    }
}

#[cfg(test)]
mod tests {
    use rustc_hash::{FxHashMap, FxHashSet};

    use steel_registry::init_vanilla_registry;
    use steel_utils::random::{Random, legacy_random::LegacyRandom, xoroshiro::Xoroshiro};

    use super::NoiseChunk;
    use crate::density::{ColumnCache, DimensionNoises, NoiseSettings};
    use crate::density_functions::{
        end::EndNoises,
        nether::NetherNoises,
        overworld::{OverworldColumnCache, OverworldNoiseSettings, OverworldNoises},
    };
    use crate::noise::{CornerColumnStore, OreVeinifier};
    use crate::noise_parameters::get_noise_parameters;

    type Visit = ((usize, i32, usize), u32);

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
        let mut values_by_y = [[0.0; super::MAX_INTERP]; 8];
        for (y, values) in values_by_y.iter_mut().enumerate() {
            values[0] = lower + step * y as f32;
        }
        assert!(values_by_y[7][0] > 0.0);
        assert!(!NoiseChunk::<OverworldNoises>::channels_are_nonpositive(
            &values_by_y,
            &[0],
        ));
    }

    /// Gating channels on each other must not change any density or ore vein.
    #[test]
    fn tiered_fill_matches_evaluating_every_channel() {
        type Block = ((usize, i32, usize), u32, u32);

        init_vanilla_registry();
        let seed = 1;
        let noises = create_noises::<OverworldNoises>();
        let veinifier = OreVeinifier::new(&Xoroshiro::from_seed(seed).next_positional());
        let vein_max_y =
            OverworldNoiseSettings::MIN_Y + OverworldNoises::material_ore_vein_height() as i32;

        let mut vein_blocks = 0;
        for (chunk_x, chunk_z) in [(0, 0), (-300, -120), (126, 112), (91, 77), (77, 133)] {
            let (min_x, min_z) = (chunk_x * 16, chunk_z * 16);
            let [tiered, every_channel] = [true, false].map(|is_tiered| {
                let mut noise_chunk = NoiseChunk::<OverworldNoises>::new(min_x, min_z);
                let mut cache = OverworldColumnCache::default();
                cache.init_terrain_grid(min_x, min_z, &noises);
                let mut vein_cache = OverworldColumnCache::default();
                let mut blocks = Vec::<Block>::new();
                let place_block = |x: usize,
                                   y: i32,
                                   z: usize,
                                   density: f32,
                                   interpolated: &[f32],
                                   _: &mut OverworldColumnCache| {
                    let veins = if interpolated.is_empty() || y >= vein_max_y {
                        0
                    } else {
                        noises.eval_material_ore_vein_decisions(
                            &mut vein_cache,
                            &veinifier,
                            interpolated,
                            min_x + x as i32,
                            y,
                            min_z + z as i32,
                        )
                    };
                    blocks.push(((x, y, z), density.to_bits(), veins));
                };
                let corners = CornerColumnStore::default();
                if is_tiered {
                    noise_chunk.fill(&noises, &mut cache, None, i32::MAX, &corners, place_block);
                } else {
                    noise_chunk.fill_every_channel(
                        &noises,
                        &mut cache,
                        None,
                        i32::MAX,
                        &corners,
                        place_block,
                    );
                }
                blocks
            });

            assert_eq!(tiered.len(), every_channel.len());
            for (tiered, expected) in tiered.iter().zip(&every_channel) {
                assert_eq!(tiered, expected, "chunk ({chunk_x}, {chunk_z})");
            }
            vein_blocks += tiered.iter().filter(|(_, _, veins)| *veins != 0).count();
        }
        assert!(vein_blocks > 0, "no chunk contained an ore vein");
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

    struct SolidSkipSink<'a> {
        noises: &'a OverworldNoises,
        veinifier: &'a OreVeinifier,
        vein_cache: OverworldColumnCache,
        min_x: i32,
        min_z: i32,
        vein_max_y: i32,
        expected: &'a FxHashMap<(usize, i32, usize), (f32, u32)>,
        seen: FxHashSet<(usize, i32, usize)>,
        skipped_blocks: usize,
    }

    impl super::NoiseChunkSink<OverworldNoises> for SolidSkipSink<'_> {
        fn place_block(
            &mut self,
            x: usize,
            y: i32,
            z: usize,
            density: f32,
            interpolated: &[f32],
            _: &mut OverworldColumnCache,
        ) {
            assert!(
                self.seen.insert((x, y, z)),
                "duplicate block ({x}, {y}, {z})"
            );
            let veins = if interpolated.is_empty() || y >= self.vein_max_y {
                0
            } else {
                self.noises.eval_material_ore_vein_decisions(
                    &mut self.vein_cache,
                    self.veinifier,
                    interpolated,
                    self.min_x + x as i32,
                    y,
                    self.min_z + z as i32,
                )
            };
            let (exp_density, exp_veins) = self.expected[&(x, y, z)];
            assert_eq!(density.to_bits(), exp_density.to_bits());
            assert_eq!(veins, exp_veins);
        }

        fn place_solid_span(
            &mut self,
            x_origin: usize,
            z_origin: usize,
            width: usize,
            y_start: i32,
            height: usize,
        ) {
            for lx in x_origin..x_origin + width {
                for lz in z_origin..z_origin + width {
                    for dy in 0..height {
                        let y = y_start + dy as i32;
                        assert!(
                            self.seen.insert((lx, y, lz)),
                            "duplicate solid ({lx}, {y}, {lz})"
                        );
                        let (exp_density, exp_veins) = self.expected[&(lx, y, lz)];
                        assert!(
                            exp_density > 0.0,
                            "solid-culled non-solid block ({lx}, {y}, {lz}) density={exp_density}"
                        );
                        assert_eq!(
                            exp_veins, 0,
                            "solid-culled ore vein block ({lx}, {y}, {lz})"
                        );
                        self.skipped_blocks += 1;
                    }
                }
            }
        }
    }

    #[test]
    fn overworld_solid_skip_is_sound() {
        init_vanilla_registry();
        let seed = 1;
        let noises = create_noises::<OverworldNoises>();
        let veinifier = OreVeinifier::new(&Xoroshiro::from_seed(seed).next_positional());
        let vein_max_y =
            OverworldNoiseSettings::MIN_Y + OverworldNoises::material_ore_vein_height() as i32;

        let mut skipped_blocks = 0usize;
        for (chunk_x, chunk_z) in [(0, 0), (-300, -120), (126, 112), (91, 77), (77, 133)] {
            let (min_x, min_z) = (chunk_x * 16, chunk_z * 16);
            let mut full_chunk = NoiseChunk::<OverworldNoises>::new(min_x, min_z);
            let mut full_cache = OverworldColumnCache::default();
            full_cache.init_terrain_grid(min_x, min_z, &noises);
            let mut vein_cache = OverworldColumnCache::default();
            let mut expected = FxHashMap::default();
            full_chunk.fill(
                &noises,
                &mut full_cache,
                None,
                i32::MAX,
                &CornerColumnStore::default(),
                |x, y, z, density, interpolated, _| {
                    let veins = if interpolated.is_empty() || y >= vein_max_y {
                        0
                    } else {
                        noises.eval_material_ore_vein_decisions(
                            &mut vein_cache,
                            &veinifier,
                            interpolated,
                            min_x + x as i32,
                            y,
                            min_z + z as i32,
                        )
                    };
                    expected.insert((x, y, z), (density, veins));
                },
            );

            let mut fast_chunk = NoiseChunk::<OverworldNoises>::new(min_x, min_z);
            let mut fast_cache = OverworldColumnCache::default();
            fast_cache.init_terrain_grid(min_x, min_z, &noises);
            let mut sink = SolidSkipSink {
                noises: &noises,
                veinifier: &veinifier,
                vein_cache: OverworldColumnCache::default(),
                min_x,
                min_z,
                vein_max_y,
                expected: &expected,
                seen: FxHashSet::default(),
                skipped_blocks: 0,
            };
            fast_chunk.fill_with_solid_spans(
                &noises,
                &mut fast_cache,
                None,
                i32::MAX,
                &CornerColumnStore::default(),
                &mut sink,
            );
            assert_eq!(sink.seen.len(), expected.len());
            skipped_blocks += sink.skipped_blocks;
        }
        assert!(skipped_blocks > 0, "no solid cell was culled");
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
