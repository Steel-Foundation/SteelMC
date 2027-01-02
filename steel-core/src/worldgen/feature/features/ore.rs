use std::f32::consts::PI;
use std::ops::{Deref, RangeInclusive};
use std::ptr;
use std::sync::OnceLock;
use std::time::Instant;

use glam::DVec3;
use smallvec::SmallVec;

use steel_math::{round_f32, trig};
use steel_registry::REGISTRY;
use steel_utils::PackedSectionBlockPos;
use steel_worldgen::state_resolver::WorldgenStateResolver;

use crate::worldgen::feature::instrumentation::OreFeatureProfile;
use crate::worldgen::feature::prelude::*;
use crate::worldgen::feature::runner::FeatureDecorationRunner;

/// Footprint of the largest vein that keeps its columns on the stack (`32×32 × 4B = 4 KiB`).
const INLINE_ORE_COLUMNS: usize = 32 * 32;
/// Sentinel empty Y range in [`OreColumns`].
const EMPTY_ORE_Y_RANGE: (i16, i16) = (i16::MAX, i16::MIN);
/// Maximum flattened state entries for direct state-id matching without `state_to_block_id`.
const MAX_FLAT_ORE_STATES: usize = 16;

/// Pre-resolved ore target matchers indexed by `ConfiguredFeature` ID for the global [`REGISTRY`].
static GLOBAL_ORE_TARGETS: OnceLock<Vec<Option<ResolvedOreTargets>>> = OnceLock::new();

impl FeatureDecorationRunner {
    pub(in crate::worldgen::feature) fn place_ore_feature(
        region: &mut WorldGenRegion<'_>,
        registry: &Registry,
        random: &mut WorldgenRandom,
        config: &OreConfiguration,
        feature_id: Option<usize>,
        origin: BlockPos,
    ) -> bool {
        if config.size <= 0 {
            return false;
        }
        let direction = random.next_f32() * PI;
        let spread_xz = config.size as f32 / 8.0;
        let spread_xz_ceil = spread_xz.ceil() as i32;
        let max_radius = f32::midpoint(config.size as f32 / 16.0 * 2.0, 1.0).ceil() as i32;
        let sin = f64::from(direction).sin();
        let cos = f64::from(direction).cos();
        let x0 = f64::from(origin.x()) + sin * f64::from(spread_xz);
        let x1 = f64::from(origin.x()) - sin * f64::from(spread_xz);
        let z0 = f64::from(origin.z()) + cos * f64::from(spread_xz);
        let z1 = f64::from(origin.z()) - cos * f64::from(spread_xz);
        let y0 = f64::from(origin.y() + random.next_i32_bounded(3) - 2);
        let y1 = f64::from(origin.y() + random.next_i32_bounded(3) - 2);
        let x_start = origin.x() - spread_xz_ceil - max_radius;
        let y_start = origin.y() - 2 - max_radius;
        let z_start = origin.z() - spread_xz_ceil - max_radius;
        let size_xz = 2 * (spread_xz_ceil + max_radius);

        if !region.any_height_at_least(
            HeightmapType::OceanFloorWg,
            (x_start, z_start),
            (x_start + size_xz - 1, z_start + size_xz - 1),
            y_start,
        ) {
            return false;
        }

        Self::do_place_ore(
            region, registry, random, config, feature_id, x0, x1, z0, z1, y0, y1, x_start, z_start,
            size_xz,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        reason = "mirrors vanilla ore vein placement inputs and order"
    )]
    pub(in crate::worldgen::feature) fn do_place_ore(
        region: &mut WorldGenRegion<'_>,
        registry: &Registry,
        random: &mut WorldgenRandom,
        config: &OreConfiguration,
        feature_id: Option<usize>,
        x0: f64,
        x1: f64,
        z0: f64,
        z1: f64,
        y0: f64,
        y1: f64,
        x_start: i32,
        z_start: i32,
        size_xz: i32,
    ) -> bool {
        let Ok(size) = usize::try_from(config.size) else {
            return false;
        };
        let mut vein_nodes = SmallVec::<[[f64; 4]; 32]>::from_elem([0.0; 4], size);

        for i in 0..size {
            let step = i as f32 / config.size as f32;
            let size_factor = random.next_f64() * f64::from(config.size) / 16.0;
            let radius_wave = trig::sin(PI * step) + 1.0;
            let radius = f64::from(radius_wave) * size_factor + 1.0;
            vein_nodes[i] = [
                lerp(f64::from(step), x0, x1),
                lerp(f64::from(step), y0, y1),
                lerp(f64::from(step), z0, z1),
                radius / 2.0,
            ];
        }

        let step_length = DVec3::new(x1 - x0, y1 - y0, z1 - z0).length() / f64::from(config.size);
        Self::remove_enclosed_vein_nodes(&mut vein_nodes, step_length);

        let columns = OreColumns::from_vein_nodes(
            &vein_nodes,
            (x_start, z_start),
            size_xz,
            region.min_y()..=region.max_y_exclusive() - 1,
        );
        let profile = OreFeatureProfile::new(config.size);
        let mut placed = 0_u64;
        let targets = ResolvedOreTargets::for_feature(registry, feature_id, config);
        let batch_no_air_exposure = config.discard_chance_on_air_exposure <= 0.0;
        let min_y = region.min_y();
        let mut pending_no_air_sections = SmallVec::<[PendingOreSection; 8]>::new();

        {
            let mut sections = region.bulk_section_access_for_ore(profile.stats());
            let candidate_started_at = profile.stats().map(|_| Instant::now());

            placed += if profile.stats().is_some() {
                Self::collect_ore_candidates::<true>(
                    &mut sections,
                    registry,
                    random,
                    config,
                    &targets,
                    &columns,
                    min_y,
                    batch_no_air_exposure,
                    &mut pending_no_air_sections,
                )
            } else {
                Self::collect_ore_candidates::<false>(
                    &mut sections,
                    registry,
                    random,
                    config,
                    &targets,
                    &columns,
                    min_y,
                    batch_no_air_exposure,
                    &mut pending_no_air_sections,
                )
            };
            if let Some(started_at) = candidate_started_at
                && let Some(stats) = profile.stats()
            {
                stats
                    .borrow_mut()
                    .record_candidate_time(started_at.elapsed());
            }

            if batch_no_air_exposure {
                let batch_apply_started_at = profile.stats().map(|_| Instant::now());
                for pending_section in &pending_no_air_sections {
                    let section_base_y = min_y + (pending_section.key.section_index as i32) * 16;
                    let section_height_dependent =
                        targets.is_height_dependent_in_y_range(section_base_y, section_base_y + 15);
                    let mut last_lookup: Option<(BlockStateId, Option<BlockStateId>)> = None;
                    placed += sections.replace_ore_target_block_states_in_section(
                        pending_section.key.chunk_x,
                        pending_section.key.chunk_z,
                        pending_section.key.section_index,
                        &pending_section.positions,
                        section_height_dependent,
                        |block_state, y| {
                            if !section_height_dependent
                                && let Some((cached_state, cached_replacement)) = last_lookup
                                && cached_state == block_state
                            {
                                return cached_replacement;
                            }
                            let replacement =
                                targets.matching_replacement(registry, block_state, y);
                            if !section_height_dependent {
                                last_lookup = Some((block_state, replacement));
                            }
                            replacement
                        },
                    );
                }
                if let Some(started_at) = batch_apply_started_at
                    && let Some(stats) = profile.stats()
                {
                    stats
                        .borrow_mut()
                        .record_batch_apply_time(started_at.elapsed());
                }
            }
        }

        profile.finish(placed);
        placed > 0
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "keeps the vanilla ore candidate loop monomorphized without hiding state"
    )]
    fn collect_ore_candidates<const PROFILE: bool>(
        sections: &mut WorldGenBulkSectionAccess<'_, '_, '_>,
        registry: &Registry,
        random: &mut WorldgenRandom,
        config: &OreConfiguration,
        targets: &ResolvedOreTargets,
        columns: &OreColumns,
        min_y: i32,
        batch_no_air_exposure: bool,
        pending_no_air_sections: &mut SmallVec<[PendingOreSection; 8]>,
    ) -> u64 {
        let mut placed = 0_u64;
        let mut active_section = None;
        for column in columns.iter() {
            let OreColumn { x, z, y_range } = column;
            if batch_no_air_exposure {
                let chunk_x = SectionPos::block_to_section_coord(x);
                let chunk_z = SectionPos::block_to_section_coord(z);
                let local_x = (x & 15) as u8;
                let local_z = (z & 15) as u8;
                let mut y = *y_range.start();
                let y_end = *y_range.end();
                while y <= y_end {
                    let rel_y = y - min_y;
                    let section_index = (rel_y >> 4) as usize;
                    let local_y_start = (rel_y & 15) as u8;
                    let section_top_y = min_y + ((section_index as i32) << 4) + 15;
                    let span_end_y = y_end.min(section_top_y);
                    let local_y_end = ((span_end_y - min_y) & 15) as u8;
                    let section_key = PendingOreSectionKey {
                        chunk_x,
                        chunk_z,
                        section_index,
                    };
                    let positions = pending_ore_section_positions(
                        pending_no_air_sections,
                        &mut active_section,
                        section_key,
                    );
                    for local_y in local_y_start..=local_y_end {
                        if PROFILE {
                            sections.record_ore_candidate_position();
                        }
                        let Some(pos) =
                            PackedSectionBlockPos::from_local_xyz(local_x, local_y, local_z)
                        else {
                            panic!("masked ore section-local position escaped section");
                        };
                        positions.push(pos);
                    }
                    y = span_end_y + 1;
                }
                continue;
            }

            for y in y_range {
                if PROFILE {
                    sections.record_ore_candidate_position();
                }
                let pos = BlockPos::new(x, y, z);
                if !sections.can_write_to_pos(pos) {
                    continue;
                }
                if PROFILE {
                    sections.record_ore_write_allowed_position();
                }
                if Self::try_place_ore_block_in_bulk(
                    sections, registry, random, config, targets, pos,
                ) {
                    placed += 1;
                }
            }
        }

        placed
    }

    /// Disables vein nodes that lie inside a neighboring node by making their radius negative.
    ///
    /// Nodes are evenly spaced along the vein, `step_length` apart.
    fn remove_enclosed_vein_nodes(vein_nodes: &mut [[f64; 4]], step_length: f64) {
        let max_radius = vein_nodes
            .iter()
            .fold(0.0_f64, |max_radius, node| max_radius.max(node[3]));

        for i in 0..vein_nodes.len() {
            let radius = vein_nodes[i][3];
            if radius <= 0.0 {
                continue;
            }

            for j in i + 1..vein_nodes.len() {
                let other_radius = vein_nodes[j][3];
                if other_radius <= 0.0 {
                    continue;
                }

                let distance = (j - i) as f64 * step_length;
                let radius_difference = radius - other_radius;
                if radius_difference * radius_difference > distance * distance {
                    if radius_difference <= 0.0 {
                        vein_nodes[i][3] = -1.0;
                        break;
                    }
                    vein_nodes[j][3] = -1.0;
                }
                if distance > max_radius {
                    break;
                }
            }
        }
    }

    pub(in crate::worldgen::feature) fn place_scattered_ore_feature(
        region: &mut WorldGenRegion<'_>,
        registry: &Registry,
        random: &mut WorldgenRandom,
        config: &OreConfiguration,
        feature_id: Option<usize>,
        origin: BlockPos,
    ) -> bool {
        assert!(
            config.size >= 0,
            "scattered ore size {} is negative",
            config.size
        );

        let targets = ResolvedOreTargets::for_feature(registry, feature_id, config);
        let tries = random.next_i32_bounded(config.size + 1);
        for i in 0..tries {
            let max_distance = i.min(7);
            let pos = origin.offset(
                Self::random_scattered_ore_offset(random, max_distance),
                Self::random_scattered_ore_offset(random, max_distance),
                Self::random_scattered_ore_offset(random, max_distance),
            );
            let _ =
                Self::try_place_resolved_ore_block(region, registry, random, config, &targets, pos);
        }

        true
    }

    pub(in crate::worldgen::feature) fn random_scattered_ore_offset(
        random: &mut WorldgenRandom,
        max_distance: i32,
    ) -> i32 {
        round_f32((random.next_f32() - random.next_f32()) * max_distance as f32)
    }

    fn try_place_resolved_ore_block(
        region: &mut WorldGenRegion<'_>,
        registry: &Registry,
        random: &mut WorldgenRandom,
        config: &OreConfiguration,
        targets: &ResolvedOreTargets,
        pos: BlockPos,
    ) -> bool {
        let block_state = region.block_state(pos);
        let Some(replacement) = targets.matching_replacement(registry, block_state, pos.y()) else {
            return false;
        };
        let can_place = Self::should_skip_air_check(random, config.discard_chance_on_air_exposure)
            || !Self::is_adjacent_to_air(region, registry, pos);
        can_place && region.set_block_state(pos, replacement, UpdateFlags::UPDATE_CLIENTS)
    }

    fn try_place_ore_block_in_bulk(
        sections: &mut WorldGenBulkSectionAccess<'_, '_, '_>,
        registry: &Registry,
        random: &mut WorldgenRandom,
        config: &OreConfiguration,
        targets: &ResolvedOreTargets,
        pos: BlockPos,
    ) -> bool {
        if config.discard_chance_on_air_exposure <= 0.0 {
            return sections.replace_ore_target_block_state(pos, |block_state| {
                targets.matching_replacement(registry, block_state, pos.y())
            });
        }

        let block_state = sections.ore_target_block_state(pos);
        let Some(replacement) = targets.matching_replacement(registry, block_state, pos.y()) else {
            return false;
        };
        let can_place = Self::should_skip_air_check(random, config.discard_chance_on_air_exposure)
            || !Self::is_adjacent_to_air_in_bulk(sections, registry, pos);
        can_place && sections.set_block_state(pos, replacement)
    }

    pub(in crate::worldgen::feature) fn should_skip_air_check(
        random: &mut WorldgenRandom,
        discard_chance_on_air_exposure: f32,
    ) -> bool {
        if discard_chance_on_air_exposure <= 0.0 {
            true
        } else if discard_chance_on_air_exposure >= 1.0 {
            false
        } else {
            random.next_f32() >= discard_chance_on_air_exposure
        }
    }

    pub(in crate::worldgen::feature) fn is_adjacent_to_air(
        region: &WorldGenRegion<'_>,
        registry: &Registry,
        pos: BlockPos,
    ) -> bool {
        Direction::ALL.into_iter().any(|direction| {
            let neighbor = region.block_state(pos.relative(direction));
            Self::is_air_block_state(registry, neighbor)
        })
    }

    pub(in crate::worldgen::feature) fn is_adjacent_to_air_in_bulk(
        sections: &mut WorldGenBulkSectionAccess<'_, '_, '_>,
        registry: &Registry,
        pos: BlockPos,
    ) -> bool {
        Direction::ALL.into_iter().any(|direction| {
            let neighbor = sections.ore_neighbor_block_state(pos.relative(direction));
            Self::is_air_block_state(registry, neighbor)
        })
    }

    pub(in crate::worldgen::feature) fn is_air_block_state(
        registry: &Registry,
        state: BlockStateId,
    ) -> bool {
        let Some(block) = registry.blocks.by_state_id(state) else {
            panic!("feature received invalid block state id {}", state.0);
        };
        block.config.is_air
    }
}

/// The Y range that an ore vein covers in each block column of its square footprint.
struct OreColumns {
    min_x: i32,
    min_z: i32,
    width: usize,
    used_min_x: usize,
    used_max_x: usize,
    used_min_z: usize,
    used_max_z: usize,
    /// Indexed by X, then Z; `(i16::MAX, i16::MIN)` marks empty columns.
    y_ranges: SmallVec<[(i16, i16); INLINE_ORE_COLUMNS]>,
}

struct OreColumn {
    x: i32,
    z: i32,
    y_range: RangeInclusive<i32>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct PendingOreSectionKey {
    chunk_x: i32,
    chunk_z: i32,
    section_index: usize,
}

struct PendingOreSection {
    key: PendingOreSectionKey,
    positions: SmallVec<[PackedSectionBlockPos; 256]>,
}

#[derive(Clone, Copy)]
struct FlatOreStateMatch {
    input: BlockStateId,
    min_y: i32,
    max_y: i32,
    replacement: BlockStateId,
}

struct ResolvedOreTargets {
    targets: SmallVec<[ResolvedOreTarget; 2]>,
    /// Pre-flattened `(input_state, y_range, replacement_state)` table when all targets reduce to
    /// `Block`/`Tag`/`AnyOf` with optional `HeightRange` constraints (at most [`MAX_FLAT_ORE_STATES`] entries).
    flat_state_matches: Option<SmallVec<[FlatOreStateMatch; MAX_FLAT_ORE_STATES]>>,
}

enum ResolvedOreTargetsRef<'a> {
    Borrowed(&'a ResolvedOreTargets),
    Owned(Box<ResolvedOreTargets>),
}

impl Deref for ResolvedOreTargetsRef<'_> {
    type Target = ResolvedOreTargets;

    #[inline]
    fn deref(&self) -> &Self::Target {
        match self {
            Self::Borrowed(targets) => targets,
            Self::Owned(targets) => targets,
        }
    }
}

struct ResolvedOreTarget {
    matcher: ResolvedOreRuleTest,
    state: BlockStateId,
}

enum ResolvedOreRuleTest {
    AlwaysTrue,
    Block(usize),
    Tag(SmallVec<[usize; 8]>),
    HeightRange(i32, i32),
    Not(Box<ResolvedOreRuleTest>),
    AllOf(Vec<ResolvedOreRuleTest>),
    AnyOf(Vec<ResolvedOreRuleTest>),
}

impl OreColumns {
    /// Collects the columns whose block centers lie inside a vein node.
    fn from_vein_nodes(
        vein_nodes: &[[f64; 4]],
        (min_x, min_z): (i32, i32),
        width: i32,
        allowed_y: RangeInclusive<i32>,
    ) -> Self {
        /// Safety margin so floating-point rounding in `sqrt` can never falsely skip a
        /// boundary column that would extend an existing Y range.
        const SQRT_SKIP_EPSILON: f64 = 1e-6;

        let max_x = min_x + width - 1;
        let max_z = min_z + width - 1;
        let width = width as usize;
        let allowed_min_y = *allowed_y.start();
        let allowed_max_y = *allowed_y.end();
        let mut columns = Self {
            min_x,
            min_z,
            width,
            used_min_x: usize::MAX,
            used_max_x: 0,
            used_min_z: usize::MAX,
            used_max_z: 0,
            y_ranges: smallvec::smallvec![EMPTY_ORE_Y_RANGE; width * width],
        };

        // Process larger spheres first so smaller overlapping nodes skip `sqrt()` whenever
        // their vertical reach is already contained inside the column's current Y range.
        let mut active_nodes = SmallVec::<[[f64; 4]; 32]>::new();
        for &node in vein_nodes {
            if node[3] >= 0.0 {
                active_nodes.push(node);
            }
        }
        active_nodes.sort_unstable_by(|a, b| b[3].total_cmp(&a[3]));

        for &[center_x, center_y, center_z, radius] in &active_nodes {
            let radius_sq = radius * radius;
            let cy_half = center_y - 0.5;
            let node_min_x = fast_floor(center_x - radius).max(min_x);
            let node_min_z = fast_floor(center_z - radius).max(min_z);
            let node_max_x = fast_floor(center_x + radius).clamp(node_min_x, max_x);
            let node_max_z = fast_floor(center_z + radius).clamp(node_min_z, max_z);

            for x in node_min_x..=node_max_x {
                let dx = f64::from(x) + 0.5 - center_x;
                let remaining_after_x = radius_sq - dx * dx;
                if remaining_after_x <= 0.0 {
                    continue;
                }

                let lx = (x - min_x) as usize;
                let row_start = lx * width;
                let mut row_min_lz = usize::MAX;
                let mut row_max_lz = 0usize;

                for z in node_min_z..=node_max_z {
                    let dz = f64::from(z) + 0.5 - center_z;
                    let remaining = remaining_after_x - dz * dz;
                    if remaining <= 0.0 {
                        continue;
                    }

                    let lz = (z - min_z) as usize;
                    let y_range = &mut columns.y_ranges[row_start + lz];
                    let (cur_lo, cur_hi) = (i32::from(y_range.0), i32::from(y_range.1));
                    if cur_lo <= cur_hi {
                        let cannot_lower = cur_lo <= allowed_min_y || {
                            let need_lo = cy_half - f64::from(cur_lo - 1) - SQRT_SKIP_EPSILON;
                            need_lo > 0.0 && remaining <= need_lo * need_lo
                        };
                        let cannot_raise = cur_hi >= allowed_max_y || {
                            let need_hi = f64::from(cur_hi + 1) - cy_half - SQRT_SKIP_EPSILON;
                            need_hi > 0.0 && remaining <= need_hi * need_hi
                        };
                        if cannot_lower && cannot_raise {
                            continue;
                        }
                    }

                    let half_span = remaining.sqrt();
                    let lo = (fast_floor(cy_half - half_span) + 1).max(allowed_min_y);
                    let hi = (fast_ceil(cy_half + half_span) - 1).min(allowed_max_y);
                    if lo <= hi {
                        y_range.0 = y_range.0.min(lo as i16);
                        y_range.1 = y_range.1.max(hi as i16);
                        row_min_lz = row_min_lz.min(lz);
                        row_max_lz = row_max_lz.max(lz);
                    }
                }

                if row_min_lz <= row_max_lz {
                    columns.used_min_x = columns.used_min_x.min(lx);
                    columns.used_max_x = columns.used_max_x.max(lx);
                    columns.used_min_z = columns.used_min_z.min(row_min_lz);
                    columns.used_max_z = columns.used_max_z.max(row_max_lz);
                }
            }
        }

        columns
    }

    /// Returns the covered columns ordered by X, then Z.
    fn iter(&self) -> impl Iterator<Item = OreColumn> + '_ {
        let x_range = if self.used_min_x <= self.used_max_x {
            self.used_min_x..self.used_max_x + 1
        } else {
            0..0
        };
        let z_range = if self.used_min_z <= self.used_max_z {
            self.used_min_z..self.used_max_z + 1
        } else {
            0..0
        };
        x_range.flat_map(move |lx| {
            let row_start = lx * self.width;
            let x = self.min_x + lx as i32;
            z_range.clone().filter_map(move |lz| {
                let (min_y, max_y) = self.y_ranges[row_start + lz];
                (min_y <= max_y).then(|| OreColumn {
                    x,
                    z: self.min_z + lz as i32,
                    y_range: i32::from(min_y)..=i32::from(max_y),
                })
            })
        })
    }
}

impl ResolvedOreTargets {
    fn for_feature(
        registry: &Registry,
        feature_id: Option<usize>,
        config: &OreConfiguration,
    ) -> ResolvedOreTargetsRef<'static> {
        if let Some(id) = feature_id
            && REGISTRY
                .get()
                .is_some_and(|global| ptr::eq(registry, global))
        {
            let table = GLOBAL_ORE_TARGETS.get_or_init(|| {
                let mut entries = Vec::with_capacity(registry.configured_features.len());
                for (_, entry) in registry.configured_features.iter() {
                    let resolved = match &entry.kind {
                        ConfiguredFeatureKind::Ore(cfg)
                        | ConfiguredFeatureKind::ScatteredOre(cfg) => {
                            Some(Self::from_config(registry, cfg))
                        }
                        _ => None,
                    };
                    entries.push(resolved);
                }
                entries
            });
            if let Some(Some(cached)) = table.get(id) {
                return ResolvedOreTargetsRef::Borrowed(cached);
            }
        }

        ResolvedOreTargetsRef::Owned(Box::new(Self::from_config(registry, config)))
    }

    fn from_config(registry: &Registry, config: &OreConfiguration) -> Self {
        let mut targets = SmallVec::with_capacity(config.targets.len());
        for target in &config.targets {
            let matcher = Self::resolve_rule_test(registry, &target.target);
            let state = WorldgenStateResolver::feature_block_state_from_data(
                registry,
                &target.state,
                "ore feature",
            );
            targets.push(ResolvedOreTarget { matcher, state });
        }

        let flat_state_matches = Self::flatten_state_matches(registry, &targets);
        Self {
            targets,
            flat_state_matches,
        }
    }

    fn flatten_state_matches(
        registry: &Registry,
        targets: &[ResolvedOreTarget],
    ) -> Option<SmallVec<[FlatOreStateMatch; MAX_FLAT_ORE_STATES]>> {
        fn collect_rule(
            registry: &Registry,
            rule: &ResolvedOreRuleTest,
            min_y: i32,
            max_y: i32,
            replacement: BlockStateId,
            flat: &mut SmallVec<[FlatOreStateMatch; MAX_FLAT_ORE_STATES]>,
        ) -> bool {
            if min_y > max_y {
                return true;
            }
            let mut push_block = |block_id: usize| -> bool {
                let Some(&base_state) = registry.blocks.block_to_base_state.get(block_id) else {
                    return false;
                };
                let Some(block) = registry.blocks.by_id(block_id) else {
                    return false;
                };
                for offset in 0..block.state_count() {
                    let state = BlockStateId(base_state + offset);
                    if flat.iter().any(|existing| {
                        existing.input == state
                            && existing.min_y <= min_y
                            && existing.max_y >= max_y
                    }) {
                        continue;
                    }
                    if flat.len() >= MAX_FLAT_ORE_STATES {
                        return false;
                    }
                    flat.push(FlatOreStateMatch {
                        input: state,
                        min_y,
                        max_y,
                        replacement,
                    });
                }
                true
            };

            match rule {
                ResolvedOreRuleTest::Block(block_id) => push_block(*block_id),
                ResolvedOreRuleTest::Tag(block_ids) => block_ids.iter().copied().all(push_block),
                ResolvedOreRuleTest::AnyOf(rules) => rules
                    .iter()
                    .all(|sub| collect_rule(registry, sub, min_y, max_y, replacement, flat)),
                ResolvedOreRuleTest::AllOf(rules) => {
                    let mut eff_min = min_y;
                    let mut eff_max = max_y;
                    let mut block_rule = None;
                    for sub in rules {
                        match sub {
                            ResolvedOreRuleTest::HeightRange(lo, hi) => {
                                eff_min = eff_min.max(*lo);
                                eff_max = eff_max.min(*hi);
                            }
                            ResolvedOreRuleTest::AlwaysTrue => {}
                            other => {
                                if block_rule.is_some() {
                                    return false;
                                }
                                block_rule = Some(other);
                            }
                        }
                    }
                    let Some(block_rule) = block_rule else {
                        return false;
                    };
                    collect_rule(registry, block_rule, eff_min, eff_max, replacement, flat)
                }
                ResolvedOreRuleTest::AlwaysTrue
                | ResolvedOreRuleTest::HeightRange(_, _)
                | ResolvedOreRuleTest::Not(_) => false,
            }
        }

        let mut flat = SmallVec::<[FlatOreStateMatch; MAX_FLAT_ORE_STATES]>::new();
        for target in targets {
            if !collect_rule(
                registry,
                &target.matcher,
                i32::MIN,
                i32::MAX,
                target.state,
                &mut flat,
            ) {
                return None;
            }
        }

        Some(flat)
    }

    fn resolve_rule_test(registry: &Registry, test: &StructureRuleTestData) -> ResolvedOreRuleTest {
        match test {
            StructureRuleTestData::AlwaysTrue => ResolvedOreRuleTest::AlwaysTrue,
            StructureRuleTestData::BlockMatch { block } => {
                let block_ref = registry
                    .blocks
                    .by_key(block)
                    .unwrap_or_else(|| panic!("unknown ore target block {block}"));
                ResolvedOreRuleTest::Block(steel_registry::RegistryEntry::id(block_ref))
            }
            StructureRuleTestData::TagMatch { tag } => {
                let block_ids = registry
                    .blocks
                    .iter_tag(tag)
                    .map(steel_registry::RegistryEntry::id)
                    .collect();
                ResolvedOreRuleTest::Tag(block_ids)
            }
            StructureRuleTestData::HeightMatch {
                min_inclusive,
                max_inclusive,
            } => ResolvedOreRuleTest::HeightRange(*min_inclusive, *max_inclusive),
            StructureRuleTestData::Not { rule } => {
                ResolvedOreRuleTest::Not(Box::new(Self::resolve_rule_test(registry, rule)))
            }
            StructureRuleTestData::AllOf { rules } => ResolvedOreRuleTest::AllOf(
                rules
                    .iter()
                    .map(|rule| Self::resolve_rule_test(registry, rule))
                    .collect(),
            ),
            StructureRuleTestData::AnyOf { rules } => ResolvedOreRuleTest::AnyOf(
                rules
                    .iter()
                    .map(|rule| Self::resolve_rule_test(registry, rule))
                    .collect(),
            ),
            other => unreachable!("ore rule test target does not support {other:?}"),
        }
    }

    fn first_match(&self, block_id: usize, y: i32) -> Option<&ResolvedOreTarget> {
        self.targets
            .iter()
            .find(|target| target.matches(block_id, y))
    }

    #[inline]
    fn is_height_dependent_in_y_range(&self, min_y: i32, max_y: i32) -> bool {
        if let Some(flat) = &self.flat_state_matches {
            return flat.iter().any(|entry| {
                let always_true = entry.min_y <= min_y && entry.max_y >= max_y;
                let always_false = entry.max_y < min_y || entry.min_y > max_y;
                !(always_true || always_false)
            });
        }
        self.targets
            .iter()
            .any(|target| ResolvedOreTarget::rule_is_height_dependent(&target.matcher))
    }

    #[inline]
    fn matching_replacement(
        &self,
        registry: &Registry,
        state: BlockStateId,
        y: i32,
    ) -> Option<BlockStateId> {
        if let Some(flat) = &self.flat_state_matches {
            for entry in flat {
                if entry.input == state && y >= entry.min_y && y <= entry.max_y {
                    return Some(entry.replacement);
                }
            }
            return None;
        }
        self.matching_replacement_slow(registry, state, y)
    }

    #[cold]
    #[inline(never)]
    fn matching_replacement_slow(
        &self,
        registry: &Registry,
        state: BlockStateId,
        y: i32,
    ) -> Option<BlockStateId> {
        let block_id = Self::block_id_for_state(registry, state);
        self.first_match(block_id, y).map(|target| target.state)
    }

    #[inline]
    fn block_id_for_state(registry: &Registry, state: BlockStateId) -> usize {
        let Some(&block_id) = registry.blocks.state_to_block_id.get(state.0 as usize) else {
            panic!("ore feature received invalid block state id {}", state.0);
        };
        block_id
    }
}

impl ResolvedOreTarget {
    fn rule_is_height_dependent(rule: &ResolvedOreRuleTest) -> bool {
        match rule {
            ResolvedOreRuleTest::AlwaysTrue
            | ResolvedOreRuleTest::Block(_)
            | ResolvedOreRuleTest::Tag(_) => false,
            ResolvedOreRuleTest::HeightRange(_, _) => true,
            ResolvedOreRuleTest::Not(rule) => Self::rule_is_height_dependent(rule),
            ResolvedOreRuleTest::AllOf(rules) | ResolvedOreRuleTest::AnyOf(rules) => {
                rules.iter().any(Self::rule_is_height_dependent)
            }
        }
    }

    #[inline]
    fn matches(&self, block_id: usize, y: i32) -> bool {
        Self::matches_rule(&self.matcher, block_id, y)
    }

    #[inline]
    fn matches_rule(rule: &ResolvedOreRuleTest, block_id: usize, y: i32) -> bool {
        match rule {
            ResolvedOreRuleTest::AlwaysTrue => true,
            ResolvedOreRuleTest::Block(target_block_id) => block_id == *target_block_id,
            ResolvedOreRuleTest::Tag(block_ids) => block_ids.contains(&block_id),
            ResolvedOreRuleTest::HeightRange(min_inclusive, max_inclusive) => {
                (*min_inclusive..=*max_inclusive).contains(&y)
            }
            ResolvedOreRuleTest::Not(rule) => !Self::matches_rule(rule, block_id, y),
            ResolvedOreRuleTest::AllOf(rules) => rules
                .iter()
                .all(|rule| Self::matches_rule(rule, block_id, y)),
            ResolvedOreRuleTest::AnyOf(rules) => rules
                .iter()
                .any(|rule| Self::matches_rule(rule, block_id, y)),
        }
    }
}

#[inline]
fn fast_ceil(value: f64) -> i32 {
    let truncated = value as i32;
    truncated + i32::from(value > f64::from(truncated))
}

#[inline]
fn pending_ore_section_positions<'a>(
    sections: &'a mut SmallVec<[PendingOreSection; 8]>,
    active: &mut Option<(PendingOreSectionKey, usize)>,
    key: PendingOreSectionKey,
) -> &'a mut SmallVec<[PackedSectionBlockPos; 256]> {
    if let Some((active_key, active_idx)) = *active
        && active_key == key
    {
        return &mut sections[active_idx].positions;
    }

    pending_ore_section_positions_slow(sections, active, key)
}

#[cold]
fn pending_ore_section_positions_slow<'a>(
    sections: &'a mut SmallVec<[PendingOreSection; 8]>,
    active: &mut Option<(PendingOreSectionKey, usize)>,
    key: PendingOreSectionKey,
) -> &'a mut SmallVec<[PackedSectionBlockPos; 256]> {
    if let Some(idx) = sections.iter().position(|section| section.key == key) {
        *active = Some((key, idx));
        return &mut sections[idx].positions;
    }

    let idx = sections.len();
    sections.push(PendingOreSection {
        key,
        positions: SmallVec::new(),
    });
    *active = Some((key, idx));
    &mut sections[idx].positions
}

#[cfg(test)]
mod tests {
    use steel_registry::feature::{
        BlockStateData, ConfiguredFeatureKind, OreConfiguration, OreTarget,
    };
    use steel_registry::structure_processor::StructureRuleTestData;
    use steel_registry::{REGISTRY, init_vanilla_registry, vanilla_blocks};
    use steel_utils::BlockStateId;

    use super::{OreColumns, ResolvedOreTargets};

    #[test]
    fn ore_columns_fill_the_gap_between_overlapping_nodes() {
        let nodes = [[2.5, 0.5, 2.5, 1.1], [2.5, 6.5, 2.5, 1.1]];

        let columns = OreColumns::from_vein_nodes(&nodes, (0, 0), 5, 0..=6)
            .iter()
            .map(|column| (column.x, column.z, column.y_range))
            .collect::<Vec<_>>();

        assert_eq!(
            columns,
            [
                (1, 2, 0..=6),
                (2, 1, 0..=6),
                (2, 2, 0..=6),
                (2, 3, 0..=6),
                (3, 2, 0..=6),
            ]
        );
    }

    #[test]
    fn ore_columns_match_scalar_sphere_membership() {
        let nodes = [
            [-5.25, -3.5, 4.75, 2.3],
            [-3.0, -2.0, 6.0, 3.0],
            [-1.8, -1.25, 7.1, 1.7],
        ];
        let min_x = -12;
        let min_z = -2;
        let width = 18;
        let allowed_y = -10..=10;

        let actual: Vec<_> =
            OreColumns::from_vein_nodes(&nodes, (min_x, min_z), width, allowed_y.clone())
                .iter()
                .map(|c| (c.x, c.z, c.y_range))
                .collect();

        // Brute-force scalar reference matching vanilla's exact sphere test.
        let mut expected = Vec::new();
        for x in min_x..min_x + width {
            for z in min_z..min_z + width {
                let mut lo = i32::MAX;
                let mut hi = i32::MIN;
                for y in allowed_y.clone() {
                    let inside = nodes.iter().any(|&[cx, cy, cz, r]| {
                        let dx = (f64::from(x) + 0.5 - cx) / r;
                        let dy = (f64::from(y) + 0.5 - cy) / r;
                        let dz = (f64::from(z) + 0.5 - cz) / r;
                        dx * dx + dy * dy + dz * dz < 1.0
                    });
                    if inside {
                        lo = lo.min(y);
                        hi = hi.max(y);
                    }
                }
                if lo <= hi {
                    expected.push((x, z, lo..=hi));
                }
            }
        }
        assert_eq!(actual, expected);
    }

    #[test]
    fn flat_ore_state_matches_preserve_first_match_precedence_and_vanilla_parity() {
        let _ = init_vanilla_registry();
        let registry = &*REGISTRY;

        // Overlapping targets: stone appears in both rules; first target must win.
        let config = OreConfiguration {
            targets: vec![
                OreTarget {
                    target: StructureRuleTestData::BlockMatch {
                        block: vanilla_blocks::STONE.key.clone(),
                    },
                    state: BlockStateData {
                        block: &vanilla_blocks::COAL_ORE,
                        properties: &[],
                    },
                },
                OreTarget {
                    target: StructureRuleTestData::TagMatch {
                        tag: steel_utils::Identifier::vanilla_static("base_stone_overworld"),
                    },
                    state: BlockStateData {
                        block: &vanilla_blocks::IRON_ORE,
                        properties: &[],
                    },
                },
            ],
            size: 8,
            discard_chance_on_air_exposure: 0.0,
        };
        let resolved = ResolvedOreTargets::from_config(registry, &config);
        assert!(resolved.flat_state_matches.is_some());

        for state_id in 0..registry.blocks.state_to_block_id.len() {
            let state = BlockStateId(state_id as u16);
            let block_id = ResolvedOreTargets::block_id_for_state(registry, state);
            let expected = resolved.first_match(block_id, 0).map(|t| t.state);
            assert_eq!(
                resolved.matching_replacement(registry, state, 0),
                expected,
                "state {state_id}"
            );
        }

        // Every vanilla ore configured feature flattens cleanly and matches general rule eval
        // across height boundaries (including y=3 vs y=4 for tuff height-specific rules).
        let mut ore_count = 0usize;
        for (_, entry) in registry.configured_features.iter() {
            let (ConfiguredFeatureKind::Ore(cfg) | ConfiguredFeatureKind::ScatteredOre(cfg)) =
                &entry.kind
            else {
                continue;
            };
            ore_count += 1;
            let resolved = ResolvedOreTargets::from_config(registry, cfg);
            assert!(
                resolved.flat_state_matches.is_some(),
                "expected vanilla ore {} to flatten",
                entry.key
            );
            assert!(
                !resolved.is_height_dependent_in_y_range(-64, -49),
                "feature {} should be height-independent below y=0",
                entry.key
            );
            assert!(
                !resolved.is_height_dependent_in_y_range(16, 31),
                "feature {} should be height-independent above y=15",
                entry.key
            );
            for y in [-32, 0, 3, 4, 16, 64] {
                for block in [
                    &vanilla_blocks::STONE,
                    &vanilla_blocks::GRANITE,
                    &vanilla_blocks::DEEPSLATE,
                    &vanilla_blocks::TUFF,
                    &vanilla_blocks::CALCITE,
                    &vanilla_blocks::PACKED_ICE,
                    &vanilla_blocks::NETHERRACK,
                    &vanilla_blocks::BLACKSTONE,
                    &vanilla_blocks::AIR,
                ] {
                    let state = block.default_state();
                    let block_id = ResolvedOreTargets::block_id_for_state(registry, state);
                    assert_eq!(
                        resolved.matching_replacement(registry, state, y),
                        resolved.first_match(block_id, y).map(|t| t.state),
                        "feature {} block {} y={y}",
                        entry.key,
                        block.key
                    );
                }
            }
        }
        assert!(ore_count > 20, "expected vanilla ore features");
    }
}
