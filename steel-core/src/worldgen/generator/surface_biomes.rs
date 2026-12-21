//! fuzzed biome lookup for the surface stage

use std::simd::{f64x4, i64x4};

use glam::IVec3;
use rustc_hash::FxHashMap;

use steel_registry::biome::TemperatureModifier;
use steel_registry::{REGISTRY, RegistryExt as _};
use steel_worldgen::density::{DimensionNoises, NoiseSettings};
use steel_worldgen::surface::SurfaceBiomeProvider;
use steel_worldgen::surface_partial::PartialSurfaceOutcome;

use super::vanilla::{get_fiddle_x4, lcg_next, lcg_next_x4};

/// partition of biome ids into classes
pub(super) struct SurfaceBiomeClasses {
    class_of: Box<[u16]>,
    biome_set_masks: Box<[u64]>,
    below_prelim_class_of: Box<[u16]>,
    below_preliminary: Box<[PartialSurfaceOutcome]>,
    min_y: i32,
    height: i32,
}

impl SurfaceBiomeClasses {
    /// group by rule membership and temperature none if unused or too many sets
    pub(super) fn new<N: DimensionNoises>() -> Option<Self> {
        let sets = N::surface_rule_biome_sets();
        if !N::surface_rule_uses_biome() || sets.len() > u64::BITS as usize {
            return None;
        }

        let mut classes = FxHashMap::<(u64, u32, bool), u16>::default();
        let mut biome_set_masks = Vec::with_capacity(REGISTRY.biomes.len());
        let class_of: Box<[u16]> = REGISTRY
            .biomes
            .iter()
            .map(|(id, biome)| {
                let mask = sets
                    .iter()
                    .enumerate()
                    .filter(|(_, set)| set.contains(&(id as u16)))
                    .fold(0u64, |mask, (bit, _)| mask | 1 << bit);
                biome_set_masks.push(mask);

                let key = (
                    mask,
                    biome.temperature.to_bits(),
                    matches!(biome.temperature_modifier, TemperatureModifier::Frozen),
                );

                let next = classes.len() as u16;
                *classes.entry(key).or_insert(next)
            })
            .collect();

        let min_y = N::Settings::MIN_Y;
        let height = N::Settings::HEIGHT;
        let (below_prelim_class_of, below_preliminary) =
            if N::surface_rule_uses_preliminary_surface() {
                let rule = N::surface_rule_below_preliminary_surface();
                let mut row_ids = FxHashMap::<Vec<PartialSurfaceOutcome>, u16>::default();
                let mut rows = Vec::<PartialSurfaceOutcome>::new();
                let mut mask_to_row = FxHashMap::<u64, u16>::default();
                let class_of_below: Box<[u16]> = biome_set_masks
                    .iter()
                    .map(|&mask| {
                        *mask_to_row.entry(mask).or_insert_with(|| {
                            let row: Vec<PartialSurfaceOutcome> = (min_y..min_y + height)
                                .map(|y| rule.resolve(y, mask))
                                .collect();
                            let next = row_ids.len() as u16;
                            *row_ids.entry(row).or_insert_with_key(|row_key| {
                                rows.extend_from_slice(row_key);
                                next
                            })
                        })
                    })
                    .collect();
                (class_of_below, rows.into_boxed_slice())
            } else {
                (Box::default(), Box::default())
            };

        Some(Self {
            class_of,
            biome_set_masks: biome_set_masks.into_boxed_slice(),
            below_prelim_class_of,
            below_preliminary,
            min_y,
            height,
        })
    }

    #[inline]
    pub(super) fn biome_set_masks(&self) -> &[u64] {
        &self.biome_set_masks
    }

    #[inline]
    pub(super) fn biome_set_mask(&self, biome_id: u16) -> Option<u64> {
        self.biome_set_masks.get(usize::from(biome_id)).copied()
    }

    fn class(&self, biome_id: u16) -> Option<u16> {
        self.class_of.get(usize::from(biome_id)).copied()
    }

    #[inline]
    fn below_prelim_class(&self, biome_id: u16) -> Option<u16> {
        self.below_prelim_class_of
            .get(usize::from(biome_id))
            .copied()
    }

    fn below_preliminary_outcome(&self, below_class: u16, block_y: i32) -> PartialSurfaceOutcome {
        let index =
            usize::from(below_class) * self.height as usize + (block_y - self.min_y) as usize;
        self.below_preliminary
            .get(index)
            .copied()
            .unwrap_or(PartialSurfaceOutcome::Evaluate)
    }

    fn below_preliminary_slice(&self, below_class: u16) -> Option<&[PartialSurfaceOutcome]> {
        if self.below_preliminary.is_empty() {
            return None;
        }
        let start = usize::from(below_class) * self.height as usize;
        let end = start + self.height as usize;
        self.below_preliminary.get(start..end)
    }
}

/// Quart biome reads for one chunk and the one-quart ring around it.
pub(super) struct SurfaceQuartBiomes<'a> {
    classes: Option<&'a SurfaceBiomeClasses>,
    chunk_quart_x: i32,
    chunk_quart_z: i32,
    min_qy: i32,
    total_quarts_y: i32,
    neighbor_biomes: &'a dyn Fn(IVec3) -> u16,
    /// Flat 6×6×`total_quarts_y` cache covering interior `[1..=4]` and 1-quart ring `0`/`5`.
    quarts: Box<[u16]>,
    /// Set when every interior 4×4×`total_quarts_y` quart in this chunk shares one biome.
    uniform_interior: Option<UniformBiome>,
    /// Set when every interior quart shares one deduplicated below-preliminary class.
    uniform_below_prelim_interior: Option<u16>,
    uniform_groups: Box<[UniformBiomeGroup]>,
    below_prelim_groups: Box<[UniformBelowPrelimGroup]>,
    /// Lazily allocated `(fx, fy, fz)` fiddle cache per `(cx, cy, cz)` quart corner so the
    /// 16 columns sharing a quart corner don't repeat 6-round LCG hashing.
    corner_fiddles: Vec<[f64; 3]>,
}

const QUARTS_PER_SECTION_SIDE: i32 = 4;
const QUARTS_PER_SECTION_PLANE: i32 = QUARTS_PER_SECTION_SIDE * QUARTS_PER_SECTION_SIDE;
const QUARTS_PER_SECTION: i32 = QUARTS_PER_SECTION_PLANE * QUARTS_PER_SECTION_SIDE;
const RING_SIDE: i32 = QUARTS_PER_SECTION_SIDE + 2;
const GROUP_SIDE: i32 = RING_SIDE - 1;
const BIOME_CANDIDATE_COUNT: usize = 8;
const UNREAD: u16 = u16::MAX;

#[derive(Clone, Copy)]
struct UniformBiome {
    id: u16,
    exact: bool,
}

#[derive(Clone, Copy)]
enum UniformBiomeGroup {
    Unchecked,
    Checked(Option<UniformBiome>),
}

#[derive(Clone, Copy)]
enum UniformBelowPrelimGroup {
    Unchecked,
    Checked(Option<u16>),
}

impl<'a> SurfaceQuartBiomes<'a> {
    pub(super) fn new(
        biome_data: &[u16],
        classes: Option<&'a SurfaceBiomeClasses>,
        section_count: usize,
        min_y: i32,
        chunk_quart_x: i32,
        chunk_quart_z: i32,
        neighbor_biomes: &'a dyn Fn(IVec3) -> u16,
    ) -> Self {
        let total_quarts_y = (section_count * QUARTS_PER_SECTION_SIDE as usize) as i32;
        // Adjacent block columns share each group of eight quart biome candidates.
        let group_count = (GROUP_SIDE * GROUP_SIDE * (total_quarts_y + 1)) as usize;
        let uniform_groups = classes.map_or_else(Box::default, |_| {
            vec![UniformBiomeGroup::Unchecked; group_count].into_boxed_slice()
        });
        let below_prelim_groups = classes
            .filter(|c| !c.below_preliminary.is_empty())
            .map_or_else(Box::default, |_| {
                vec![UniformBelowPrelimGroup::Unchecked; group_count].into_boxed_slice()
            });

        let mut quarts = vec![UNREAD; (RING_SIDE * RING_SIDE * total_quarts_y) as usize];
        let first_biome = biome_data.first().copied();
        let mut all_interior_same = first_biome.is_some();
        let first_id = first_biome.unwrap_or(0);
        let first_below_class =
            first_biome.and_then(|id| classes.and_then(|c| c.below_prelim_class(id)));
        let mut all_interior_same_below = first_below_class.is_some();
        let target_below_class = first_below_class.unwrap_or(0);
        // Pre-populate the interior 4×4 columns so interior lookups avoid branching and division.
        for section_idx in 0..section_count {
            let src_sec = section_idx * QUARTS_PER_SECTION as usize;
            let qy_sec = section_idx * QUARTS_PER_SECTION_SIDE as usize;
            for local_qy in 0..QUARTS_PER_SECTION_SIDE as usize {
                let qy = qy_sec + local_qy;
                let dst_y = qy * (RING_SIDE * RING_SIDE) as usize;
                let src_y = src_sec + local_qy * QUARTS_PER_SECTION_PLANE as usize;
                for local_qz in 0..QUARTS_PER_SECTION_SIDE as usize {
                    let dst = dst_y + (local_qz + 1) * RING_SIDE as usize + 1;
                    let src = src_y + local_qz * QUARTS_PER_SECTION_SIDE as usize;
                    let row = &biome_data[src..src + 4];
                    if all_interior_same && row != [first_id; 4] {
                        all_interior_same = false;
                    }
                    if all_interior_same_below
                        && let Some(c) = classes
                        && !row
                            .iter()
                            .all(|&id| c.below_prelim_class(id) == Some(target_below_class))
                    {
                        all_interior_same_below = false;
                    }
                    quarts[dst..dst + 4].copy_from_slice(row);
                }
            }
        }

        let uniform_interior = if all_interior_same {
            classes
                .and_then(|c| c.class(first_id))
                .map(|_| UniformBiome {
                    id: first_id,
                    exact: true,
                })
        } else {
            None
        };
        let uniform_below_prelim_interior = all_interior_same_below.then_some(target_below_class);

        Self {
            classes,
            chunk_quart_x,
            chunk_quart_z,
            min_qy: min_y >> 2,
            total_quarts_y,
            neighbor_biomes,
            quarts: quarts.into_boxed_slice(),
            uniform_interior,
            uniform_below_prelim_interior,
            uniform_groups,
            below_prelim_groups,
            corner_fiddles: Vec::new(),
        }
    }

    #[inline]
    fn biome_at(&mut self, quart: IVec3) -> u16 {
        let qy = (quart.y - self.min_qy).clamp(0, self.total_quarts_y - 1);
        let rx = quart.x - self.chunk_quart_x + 1;
        let rz = quart.z - self.chunk_quart_z + 1;

        if (0..RING_SIDE).contains(&rx) && (0..RING_SIDE).contains(&rz) {
            let slot = &mut self.quarts[((qy * RING_SIDE + rz) * RING_SIDE + rx) as usize];
            if *slot == UNREAD {
                *slot = (self.neighbor_biomes)(quart);
            }
            return *slot;
        }

        (self.neighbor_biomes)(quart)
    }

    #[inline]
    fn group_biomes(&mut self, parent: IVec3) -> [u16; BIOME_CANDIDATE_COUNT] {
        let mut out = [0u16; BIOME_CANDIDATE_COUNT];
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = self.biome_at(
                parent
                    + IVec3::new(
                        i32::from(i & 4 != 0),
                        i32::from(i & 2 != 0),
                        i32::from(i & 1 != 0),
                    ),
            );
        }
        out
    }

    #[inline]
    fn uniform_group_biome(&mut self, parent: IVec3) -> Option<UniformBiome> {
        let classes = self.classes?;
        let local = parent
            - IVec3::new(
                self.chunk_quart_x - 1,
                self.min_qy - 1,
                self.chunk_quart_z - 1,
            );
        if !(0..GROUP_SIDE).contains(&local.x)
            || !(0..GROUP_SIDE).contains(&local.z)
            || !(0..=self.total_quarts_y).contains(&local.y)
        {
            return self.classify_group(parent, classes);
        }
        let index = ((local.y * GROUP_SIDE + local.z) * GROUP_SIDE + local.x) as usize;
        if let UniformBiomeGroup::Checked(biome) = self.uniform_groups[index] {
            return biome;
        }

        let biome = self.classify_group(parent, classes);
        self.uniform_groups[index] = UniformBiomeGroup::Checked(biome);
        biome
    }

    fn classify_group(
        &mut self,
        parent: IVec3,
        classes: &SurfaceBiomeClasses,
    ) -> Option<UniformBiome> {
        let id = self.biome_at(parent);
        let class = classes.class(id)?;
        let mut exact = true;

        for i in 1..BIOME_CANDIDATE_COUNT {
            let biome = self.biome_at(
                parent
                    + IVec3::new(
                        i32::from(i & 4 != 0),
                        i32::from(i & 2 != 0),
                        i32::from(i & 1 != 0),
                    ),
            );
            if biome != id {
                exact = false;
                if classes.class(biome) != Some(class) {
                    return None;
                }
            }
        }

        Some(UniformBiome { id, exact })
    }

    #[inline]
    fn uniform_below_prelim_group(&mut self, parent: IVec3) -> Option<u16> {
        let classes = self.classes?;
        if self.below_prelim_groups.is_empty() {
            return None;
        }
        let local = parent
            - IVec3::new(
                self.chunk_quart_x - 1,
                self.min_qy - 1,
                self.chunk_quart_z - 1,
            );
        if !(0..GROUP_SIDE).contains(&local.x)
            || !(0..GROUP_SIDE).contains(&local.z)
            || !(0..=self.total_quarts_y).contains(&local.y)
        {
            return self.classify_below_prelim_group(parent, classes);
        }
        let index = ((local.y * GROUP_SIDE + local.z) * GROUP_SIDE + local.x) as usize;
        if let UniformBelowPrelimGroup::Checked(below_class) = self.below_prelim_groups[index] {
            return below_class;
        }
        let below_class = self.classify_below_prelim_group(parent, classes);
        self.below_prelim_groups[index] = UniformBelowPrelimGroup::Checked(below_class);
        below_class
    }

    fn classify_below_prelim_group(
        &mut self,
        parent: IVec3,
        classes: &SurfaceBiomeClasses,
    ) -> Option<u16> {
        let first = self.biome_at(parent);
        let below_class = classes.below_prelim_class(first)?;
        for i in 1..BIOME_CANDIDATE_COUNT {
            let biome = self.biome_at(
                parent
                    + IVec3::new(
                        i32::from(i & 4 != 0),
                        i32::from(i & 2 != 0),
                        i32::from(i & 1 != 0),
                    ),
            );
            if biome != first && classes.below_prelim_class(biome) != Some(below_class) {
                return None;
            }
        }
        Some(below_class)
    }
}

/// cache fuzzed biome lookups for one column
pub(super) struct FuzzedBiomeColumn<'a, 'b> {
    quarts: &'a mut SurfaceQuartBiomes<'b>,
    biome_zoom_seed: i64,
    parent_x: i32,
    parent_z: i32,
    fract_x: f64,
    fract_z: f64,
    cached_parent_y: i32,
    /// `SoA` candidate geometry for SIMD distance evaluation (`4` low-X + `4` high-X).
    y_fiddle: [f64; BIOME_CANDIDATE_COUNT],
    x_dist_sq: [f64; BIOME_CANDIDATE_COUNT],
    z_dist_sq: [f64; BIOME_CANDIDATE_COUNT],
    rval_after_cx: [i64; 2],
    class_parent_y: i32,
    uniform_biome: Option<UniformBiome>,
    below_prelim_parent_y: i32,
    below_prelim_class: Option<u16>,
    /// Set when all 8 corners across every Y in this column lie inside a uniform chunk interior.
    column_uniform: Option<UniformBiome>,
    /// Set when all 8 corners across every Y share one deduplicated below-preliminary class.
    column_below_prelim: Option<u16>,
}

impl<'a, 'b> FuzzedBiomeColumn<'a, 'b> {
    pub(super) fn new(
        quarts: &'a mut SurfaceQuartBiomes<'b>,
        biome_zoom_seed: i64,
        block_x: i32,
        block_z: i32,
    ) -> Self {
        let abs_x = block_x - 2;
        let abs_z = block_z - 2;
        let parent_x = abs_x >> 2;
        let parent_z = abs_z >> 2;
        let in_interior = parent_x >= quarts.chunk_quart_x
            && parent_x + 1 < quarts.chunk_quart_x + QUARTS_PER_SECTION_SIDE
            && parent_z >= quarts.chunk_quart_z
            && parent_z + 1 < quarts.chunk_quart_z + QUARTS_PER_SECTION_SIDE;
        let column_uniform = if in_interior {
            quarts.uniform_interior
        } else {
            None
        };
        let column_below_prelim = if in_interior {
            quarts.uniform_below_prelim_interior
        } else {
            None
        };
        Self {
            quarts,
            biome_zoom_seed,
            parent_x,
            parent_z,
            fract_x: f64::from(abs_x & 3) / 4.0,
            fract_z: f64::from(abs_z & 3) / 4.0,
            cached_parent_y: i32::MIN,
            y_fiddle: [0.0; BIOME_CANDIDATE_COUNT],
            x_dist_sq: [0.0; BIOME_CANDIDATE_COUNT],
            z_dist_sq: [0.0; BIOME_CANDIDATE_COUNT],
            rval_after_cx: [
                lcg_next(biome_zoom_seed, i64::from(parent_x)),
                lcg_next(biome_zoom_seed, i64::from(parent_x + 1)),
            ],
            class_parent_y: i32::MIN,
            uniform_biome: column_uniform,
            below_prelim_parent_y: i32::MIN,
            below_prelim_class: column_below_prelim,
            column_uniform,
            column_below_prelim,
        }
    }

    /// Returns the constant biome ID (when uniform across all Y) and pre-sliced below-preliminary
    /// outcome table (when all interior corners share one below-preliminary class).
    #[inline]
    pub(super) fn column_shortcuts(&self) -> (Option<u16>, Option<&'b [PartialSurfaceOutcome]>) {
        let biome_id = self.column_uniform.map(|u| u.id);
        let below_table = self.column_below_prelim.and_then(|below_class| {
            self.quarts
                .classes
                .and_then(|classes| classes.below_preliminary_slice(below_class))
        });
        (biome_id, below_table)
    }

    /// fill the low or high y slots for this candidate group
    #[inline]
    #[expect(
        clippy::similar_names,
        clippy::too_many_lines,
        reason = "SIMD quart coordinate and offset vectors mirror the x/y/z axes"
    )]
    fn compute_cy_group(&mut self, cy: i32, high: bool) {
        let base_idx = if high { 2 } else { 0 };
        let cy_v = i64x4::splat(i64::from(cy));
        let seed_v = i64x4::splat(self.biome_zoom_seed);
        let cx_v = i64x4::from_array([
            i64::from(self.parent_x),
            i64::from(self.parent_x),
            i64::from(self.parent_x + 1),
            i64::from(self.parent_x + 1),
        ]);
        let cz_v = i64x4::from_array([
            i64::from(self.parent_z),
            i64::from(self.parent_z + 1),
            i64::from(self.parent_z),
            i64::from(self.parent_z + 1),
        ]);
        let rval_cx = i64x4::from_array([
            self.rval_after_cx[0],
            self.rval_after_cx[0],
            self.rval_after_cx[1],
            self.rval_after_cx[1],
        ]);
        let dx_v = f64x4::from_array([
            self.fract_x,
            self.fract_x,
            self.fract_x - 1.0,
            self.fract_x - 1.0,
        ]);
        let dz_v = f64x4::from_array([
            self.fract_z,
            self.fract_z - 1.0,
            self.fract_z,
            self.fract_z - 1.0,
        ]);

        let rx = self.parent_x - (self.quarts.chunk_quart_x - 1);
        let rz = self.parent_z - (self.quarts.chunk_quart_z - 1);
        let ry = cy - (self.quarts.min_qy - 1);
        let in_cache = (0..GROUP_SIDE).contains(&rx)
            && (0..GROUP_SIDE).contains(&rz)
            && (0..self.quarts.total_quarts_y + 2).contains(&ry);

        let (fx, fy, fz) = if in_cache {
            let stride = (RING_SIDE * RING_SIDE) as usize;
            let idx00 = (ry as usize) * stride + (rz as usize) * (RING_SIDE as usize) + rx as usize;
            let idx01 = idx00 + RING_SIDE as usize;
            let idx10 = idx00 + 1;
            let idx11 = idx01 + 1;
            if self.quarts.corner_fiddles.is_empty() {
                let total = ((self.quarts.total_quarts_y + 2) as usize) * stride;
                self.quarts.corner_fiddles = vec![[f64::NAN; 3]; total];
            }
            let f00 = self.quarts.corner_fiddles[idx00];
            let f01 = self.quarts.corner_fiddles[idx01];
            let f10 = self.quarts.corner_fiddles[idx10];
            let f11 = self.quarts.corner_fiddles[idx11];
            if f00[0].is_nan() || f01[0].is_nan() || f10[0].is_nan() || f11[0].is_nan() {
                let mut rval = lcg_next_x4(rval_cx, cy_v);
                rval = lcg_next_x4(rval, cz_v);
                rval = lcg_next_x4(rval, cx_v);
                rval = lcg_next_x4(rval, cy_v);
                rval = lcg_next_x4(rval, cz_v);
                let fx = get_fiddle_x4(rval);
                rval = lcg_next_x4(rval, seed_v);
                let fy = get_fiddle_x4(rval).to_array();
                rval = lcg_next_x4(rval, seed_v);
                let fz = get_fiddle_x4(rval);
                let fx_arr = fx.to_array();
                let fz_arr = fz.to_array();
                self.quarts.corner_fiddles[idx00] = [fx_arr[0], fy[0], fz_arr[0]];
                self.quarts.corner_fiddles[idx01] = [fx_arr[1], fy[1], fz_arr[1]];
                self.quarts.corner_fiddles[idx10] = [fx_arr[2], fy[2], fz_arr[2]];
                self.quarts.corner_fiddles[idx11] = [fx_arr[3], fy[3], fz_arr[3]];
                (fx, fy, fz)
            } else {
                (
                    f64x4::from_array([f00[0], f01[0], f10[0], f11[0]]),
                    [f00[1], f01[1], f10[1], f11[1]],
                    f64x4::from_array([f00[2], f01[2], f10[2], f11[2]]),
                )
            }
        } else {
            let mut rval = lcg_next_x4(rval_cx, cy_v);
            rval = lcg_next_x4(rval, cz_v);
            rval = lcg_next_x4(rval, cx_v);
            rval = lcg_next_x4(rval, cy_v);
            rval = lcg_next_x4(rval, cz_v);
            let fx = get_fiddle_x4(rval);
            rval = lcg_next_x4(rval, seed_v);
            let fy = get_fiddle_x4(rval).to_array();
            rval = lcg_next_x4(rval, seed_v);
            let fz = get_fiddle_x4(rval);
            (fx, fy, fz)
        };

        let dx = dx_v + fx;
        let dz = dz_v + fz;
        let x_sq = (dx * dx).to_array();
        let z_sq = (dz * dz).to_array();

        let slots = [base_idx, base_idx + 1, 4 + base_idx, 4 + base_idx + 1];
        for (lane, slot) in slots.into_iter().enumerate() {
            self.y_fiddle[slot] = fy[lane];
            self.x_dist_sq[slot] = x_sq[lane];
            self.z_dist_sq[slot] = z_sq[lane];
        }
    }

    /// refresh candidates for this parent y
    fn recompute_candidates(&mut self, parent_y: i32) {
        if self.cached_parent_y != i32::MIN && parent_y == self.cached_parent_y - 1 {
            // moving down: old low y becomes new high y
            for (dst, src) in [(2, 0), (3, 1), (6, 4), (7, 5)] {
                self.y_fiddle[dst] = self.y_fiddle[src];
                self.x_dist_sq[dst] = self.x_dist_sq[src];
                self.z_dist_sq[dst] = self.z_dist_sq[src];
            }
            self.compute_cy_group(parent_y, false);
        } else {
            self.compute_cy_group(parent_y, false);
            self.compute_cy_group(parent_y + 1, true);
        }

        self.cached_parent_y = parent_y;
    }

    /// Returns the exact fuzzed biome at `block_y` only if at least one of the 8 enclosing
    /// quart corners matches one of the surface-extension biomes; otherwise returns `None`
    /// without computing LCG fiddles.
    #[inline]
    pub(super) fn surface_extension_biome(
        &mut self,
        block_y: i32,
        eroded_badlands: u16,
        frozen_ocean: u16,
        deep_frozen_ocean: u16,
    ) -> Option<u16> {
        let is_ext =
            |id: u16| id == eroded_badlands || id == frozen_ocean || id == deep_frozen_ocean;
        if let Some(uniform) = self.uniform_group_biome(block_y)
            && uniform.exact
        {
            return is_ext(uniform.id).then_some(uniform.id);
        }
        let parent_y = (block_y - 2) >> 2;
        let corners = self
            .quarts
            .group_biomes(IVec3::new(self.parent_x, parent_y, self.parent_z));
        let first = corners[0];
        if corners.iter().all(|&id| id == first) {
            return is_ext(first).then_some(first);
        }
        if !corners.iter().any(|&id| is_ext(id)) {
            return None;
        }
        let id = self.get(block_y);
        is_ext(id).then_some(id)
    }

    /// exact fuzzed biome at this y
    #[inline]
    pub(super) fn get(&mut self, block_y: i32) -> u16 {
        let abs_y = block_y - 2;
        let parent_y = abs_y >> 2;
        let fract_y = f64::from(abs_y & 3) / 4.0;

        if parent_y != self.cached_parent_y {
            self.recompute_candidates(parent_y);
        }

        let dy_v = f64x4::from_array([fract_y, fract_y, fract_y - 1.0, fract_y - 1.0]);
        let dy_lo = dy_v + f64x4::from_slice(&self.y_fiddle[0..4]);
        let dist_lo = (f64x4::from_slice(&self.z_dist_sq[0..4])
            + dy_lo * dy_lo
            + f64x4::from_slice(&self.x_dist_sq[0..4]))
        .to_array();
        let dy_hi = dy_v + f64x4::from_slice(&self.y_fiddle[4..8]);
        let dist_hi = (f64x4::from_slice(&self.z_dist_sq[4..8])
            + dy_hi * dy_hi
            + f64x4::from_slice(&self.x_dist_sq[4..8]))
        .to_array();

        let mut min_i = 0usize;
        let mut min_dist = dist_lo[0];
        for (i, &dist) in dist_lo[1..].iter().enumerate() {
            if min_dist > dist {
                min_i = i + 1;
                min_dist = dist;
            }
        }
        for (i, &dist) in dist_hi.iter().enumerate() {
            if min_dist > dist {
                min_i = i + 4;
                min_dist = dist;
            }
        }

        self.quarts.biome_at(IVec3::new(
            self.parent_x + i32::from(min_i & 4 != 0),
            parent_y + i32::from(min_i & 2 != 0),
            self.parent_z + i32::from(min_i & 1 != 0),
        ))
    }

    /// A biome the surface rule cannot distinguish from [`Self::get`]'s.
    #[inline]
    pub(super) fn get_for_surface_rule(&mut self, block_y: i32) -> u16 {
        if let Some(uniform) = self.column_uniform {
            return uniform.id;
        }
        match self.uniform_group_biome(block_y) {
            Some(biome) => biome.id,
            None => self.get(block_y),
        }
    }

    /// resolve below the preliminary surface using y and a shared below-preliminary class
    #[inline]
    pub(super) fn below_preliminary_outcome(&mut self, block_y: i32) -> PartialSurfaceOutcome {
        let Some(classes) = self.quarts.classes else {
            return PartialSurfaceOutcome::Evaluate;
        };
        let below_class = if let Some(c) = self.column_below_prelim {
            Some(c)
        } else {
            let parent_y = (block_y - 2) >> 2;
            if parent_y != self.below_prelim_parent_y {
                self.below_prelim_parent_y = parent_y;
                self.below_prelim_class = self.quarts.uniform_below_prelim_group(IVec3::new(
                    self.parent_x,
                    parent_y,
                    self.parent_z,
                ));
            }
            self.below_prelim_class
        };
        below_class.map_or(PartialSurfaceOutcome::Evaluate, |c| {
            classes.below_preliminary_outcome(c, block_y)
        })
    }

    /// The group's shared-class candidate biome, if its 8 candidates agree.
    #[inline]
    fn uniform_group_biome(&mut self, block_y: i32) -> Option<UniformBiome> {
        if let Some(uniform) = self.column_uniform {
            return Some(uniform);
        }
        let parent_y = (block_y - 2) >> 2;
        if parent_y != self.class_parent_y {
            self.class_parent_y = parent_y;
            self.uniform_biome =
                self.quarts
                    .uniform_group_biome(IVec3::new(self.parent_x, parent_y, self.parent_z));
        }

        self.uniform_biome
    }
}

impl SurfaceBiomeProvider for FuzzedBiomeColumn<'_, '_> {
    #[inline]
    fn biome_id(&mut self, block_y: i32) -> u16 {
        self.get_for_surface_rule(block_y)
    }

    #[inline]
    fn below_preliminary_outcome(&mut self, block_y: i32) -> PartialSurfaceOutcome {
        FuzzedBiomeColumn::below_preliminary_outcome(self, block_y)
    }
}
