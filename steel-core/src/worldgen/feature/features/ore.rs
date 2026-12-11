use std::f32::consts::PI;
use std::time::Instant;

use smallvec::SmallVec;

use steel_math::{round_f32, trig};
use steel_utils::PackedSectionBlockPos;
use steel_worldgen::state_resolver::WorldgenStateResolver;

use crate::worldgen::feature::instrumentation::OreFeatureProfile;
use crate::worldgen::feature::prelude::*;
use crate::worldgen::feature::runner::FeatureDecorationRunner;

impl FeatureDecorationRunner {
    pub(in crate::worldgen::feature) fn place_ore_feature(
        region: &mut WorldGenRegion<'_>,
        registry: &Registry,
        random: &mut WorldgenRandom,
        config: &OreConfiguration,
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
        let size_y = 2 * (2 + max_radius);

        if !region.any_height_at_least(
            HeightmapType::OceanFloorWg,
            (x_start, z_start),
            (x_start + size_xz, z_start + size_xz),
            y_start,
        ) {
            return false;
        }

        Self::do_place_ore(
            region, registry, random, config, x0, x1, z0, z1, y0, y1, x_start, y_start, z_start,
            size_xz, size_y,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        reason = "mirrors vanilla ore vein placement inputs"
    )]
    pub(in crate::worldgen::feature) fn do_place_ore(
        region: &mut WorldGenRegion<'_>,
        registry: &Registry,
        random: &mut WorldgenRandom,
        config: &OreConfiguration,
        x0: f64,
        x1: f64,
        z0: f64,
        z1: f64,
        y0: f64,
        y1: f64,
        x_start: i32,
        y_start: i32,
        z_start: i32,
        size_xz: i32,
        size_y: i32,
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

        let vein_nodes_slice = vein_nodes.as_mut_slice();
        for i1 in 0..size.saturating_sub(1) {
            if vein_nodes_slice[i1][3] <= 0.0 {
                continue;
            }

            let n1_x = vein_nodes_slice[i1][0];
            let n1_y = vein_nodes_slice[i1][1];
            let n1_z = vein_nodes_slice[i1][2];
            let n1_r = vein_nodes_slice[i1][3];
            for node2 in &mut vein_nodes_slice[i1 + 1..] {
                if node2[3] <= 0.0 {
                    continue;
                }

                let dx = n1_x - node2[0];
                let dy = n1_y - node2[1];
                let dz = n1_z - node2[2];
                let dr = n1_r - node2[3];
                if dr * dr > dx * dx + dy * dy + dz * dz {
                    if dr > 0.0 {
                        node2[3] = -1.0;
                    } else {
                        vein_nodes_slice[i1][3] = -1.0;
                        break;
                    }
                }
            }
        }

        let Some(search_volume) = OreSearchVolume::new(size_xz, size_y) else {
            return false;
        };
        let profile = OreFeatureProfile::new(config.size);
        let mut placed = 0_u64;
        let mut tested = OreTestedPositions::with_capacity(search_volume.tested_position_count);
        let targets = ResolvedOreTargets::from_config(registry, config);
        let batch_no_air_exposure = config.discard_chance_on_air_exposure <= 0.0;
        let mut pending_no_air_sections = SmallVec::<[PendingOreSection; 8]>::new();
        let min_y = region.min_y();
        let height = region.height();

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
                    search_volume,
                    vein_nodes,
                    x_start,
                    y_start,
                    z_start,
                    min_y,
                    height,
                    batch_no_air_exposure,
                    &mut tested,
                    &mut pending_no_air_sections,
                )
            } else {
                Self::collect_ore_candidates::<false>(
                    &mut sections,
                    registry,
                    random,
                    config,
                    &targets,
                    search_volume,
                    vein_nodes,
                    x_start,
                    y_start,
                    z_start,
                    min_y,
                    height,
                    batch_no_air_exposure,
                    &mut tested,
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
                let height_dependent = targets.is_height_dependent();
                let mut last_lookup: Option<(BlockStateId, Option<BlockStateId>)> = None;
                for pending_section in &pending_no_air_sections {
                    placed += sections.replace_ore_target_block_states_in_section(
                        pending_section.key.chunk_x,
                        pending_section.key.chunk_z,
                        pending_section.key.section_index,
                        &pending_section.positions,
                        |block_state, y| {
                            if !height_dependent
                                && let Some((cached_state, cached_replacement)) = last_lookup
                                && cached_state == block_state
                            {
                                return cached_replacement;
                            }
                            let replacement =
                                targets.matching_replacement(registry, block_state, y);
                            if !height_dependent {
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
        clippy::too_many_lines,
        reason = "keeps the vanilla ore candidate loop monomorphized without hiding state"
    )]
    fn collect_ore_candidates<const PROFILE: bool>(
        sections: &mut WorldGenBulkSectionAccess<'_, '_, '_>,
        registry: &Registry,
        random: &mut WorldgenRandom,
        config: &OreConfiguration,
        targets: &ResolvedOreTargets,
        search_volume: OreSearchVolume,
        vein_nodes: SmallVec<[[f64; 4]; 32]>,
        x_start: i32,
        y_start: i32,
        z_start: i32,
        min_y: i32,
        height: i32,
        batch_no_air_exposure: bool,
        tested: &mut OreTestedPositions,
        pending_no_air_sections: &mut SmallVec<[PendingOreSection; 8]>,
    ) -> u64 {
        let mut placed = 0_u64;
        let mut y_distances_squared = SmallVec::<[f64; 16]>::new();
        let mut z_distances_squared = SmallVec::<[f64; 16]>::new();

        for node in vein_nodes {
            let radius = node[3];
            if radius < 0.0 {
                continue;
            }

            let x_min = fast_floor(node[0] - radius).max(x_start);
            let z_min = fast_floor(node[2] - radius).max(z_start);
            let x_max = fast_floor(node[0] + radius).max(x_min);
            let z_max = fast_floor(node[2] + radius).max(z_min);
            let raw_y_min = fast_floor(node[1] - radius).max(y_start);
            let raw_y_max = fast_floor(node[1] + radius).max(raw_y_min);
            let y_min = raw_y_min.max(min_y);
            let y_max = raw_y_max.min(min_y + height - 1);
            if y_min > y_max {
                continue;
            }

            // Each axis distance is independent of the other coordinates.
            // Keep the division and the X/Y/Z addition order for boundary points.
            y_distances_squared.clear();
            y_distances_squared.extend((y_min..=y_max).map(|y| {
                let distance = (f64::from(y) + 0.5 - node[1]) / radius;
                distance * distance
            }));
            z_distances_squared.clear();
            z_distances_squared.extend((z_min..=z_max).map(|z| {
                let distance = (f64::from(z) + 0.5 - node[2]) / radius;
                distance * distance
            }));

            let y_dists = y_distances_squared.as_slice();
            let z_dists = z_distances_squared.as_slice();
            let z_offset_start = i64::from(z_min) - i64::from(z_start);
            let max_tested_index = search_volume.index_from_offsets(
                i64::from(x_max) - i64::from(x_start),
                i64::from(y_max) - i64::from(y_start),
                i64::from(z_max) - i64::from(z_start),
            );
            let size_xz_y_usize = usize::try_from(search_volume.size_xz_y).ok();
            let direct_tested = max_tested_index.is_some() && size_xz_y_usize.is_some();
            if let Some(max_index) = max_tested_index {
                tested.ensure_index_capacity(max_index);
            }
            let z_step = size_xz_y_usize.unwrap_or(0);
            let mut active_section: Option<(PendingOreSectionKey, usize)> = None;

            if !PROFILE && batch_no_air_exposure && direct_tested {
                collect_batched_ore_node_candidates(
                    node[0],
                    radius,
                    x_min,
                    x_max,
                    y_min,
                    z_min,
                    x_start,
                    y_start,
                    min_y,
                    search_volume.size_xz,
                    z_offset_start * search_volume.size_xz_y,
                    z_step,
                    y_dists,
                    z_dists,
                    tested.words.as_mut_slice(),
                    pending_no_air_sections,
                    &mut active_section,
                );
                continue;
            }

            for x in x_min..=x_max {
                let x_offset = i64::from(x) - i64::from(x_start);
                let x_distance = (f64::from(x) + 0.5 - node[0]) / radius;
                let x_distance_squared = x_distance * x_distance;
                if x_distance_squared >= 1.0 {
                    continue;
                }
                let chunk_x = SectionPos::block_to_section_coord(x);
                let local_x = (x & 15) as u8;

                for (y_step, &y_distance_squared) in y_dists.iter().enumerate() {
                    let x_y_distance_squared = x_distance_squared + y_distance_squared;
                    if x_y_distance_squared >= 1.0 {
                        continue;
                    }
                    let y = y_min + y_step as i32;
                    let y_offset = i64::from(y) - i64::from(y_start);
                    let xy_index = x_offset + y_offset * search_volume.size_xz;
                    let section_index = ((y - min_y) as usize) >> 4;
                    let local_y = (y & 15) as u8;

                    let mut z_offset = z_offset_start;
                    for (z_step_i, &z_distance_squared) in z_dists.iter().enumerate() {
                        if x_y_distance_squared + z_distance_squared < 1.0 {
                            if PROFILE {
                                sections.record_ore_candidate_position();
                            }
                            let tested_index = if direct_tested {
                                (xy_index + z_offset * search_volume.size_xz_y) as usize
                            } else {
                                let Some(index) =
                                    search_volume.index_from_offsets(x_offset, y_offset, z_offset)
                                else {
                                    z_offset += 1;
                                    continue;
                                };
                                index
                            };
                            if tested.insert(tested_index) {
                                if PROFILE {
                                    sections.record_ore_unique_position();
                                }
                                let z = z_min + z_step_i as i32;
                                if batch_no_air_exposure {
                                    let section_key = PendingOreSectionKey {
                                        chunk_x,
                                        chunk_z: SectionPos::block_to_section_coord(z),
                                        section_index,
                                    };
                                    let Some(pos) = PackedSectionBlockPos::from_local_xyz(
                                        local_x,
                                        local_y,
                                        (z & 15) as u8,
                                    ) else {
                                        panic!("masked ore section-local position escaped section");
                                    };
                                    push_pending_ore_position_cached(
                                        pending_no_air_sections,
                                        &mut active_section,
                                        section_key,
                                        pos,
                                    );
                                } else {
                                    let pos = BlockPos::new(x, y, z);
                                    if sections.can_write_to_pos(pos) {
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
                            }
                        }
                        z_offset += 1;
                    }
                }
            }
        }

        placed
    }

    pub(in crate::worldgen::feature) fn place_scattered_ore_feature(
        region: &mut WorldGenRegion<'_>,
        registry: &Registry,
        random: &mut WorldgenRandom,
        config: &OreConfiguration,
        origin: BlockPos,
    ) -> bool {
        assert!(
            config.size >= 0,
            "scattered ore size {} is negative",
            config.size
        );

        let targets = ResolvedOreTargets::from_config(registry, config);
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
        let block_id = ResolvedOreTargets::block_id_for_state(registry, block_state);
        for target in targets.iter() {
            if Self::can_place_resolved_ore(region, registry, random, config, target, pos, block_id)
            {
                return region.set_block_state(pos, target.state, UpdateFlags::UPDATE_CLIENTS);
            }
        }

        false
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
        let block_id = ResolvedOreTargets::block_id_for_state(registry, block_state);
        for target in targets.iter() {
            if Self::can_place_resolved_ore_in_bulk(
                sections, registry, random, config, target, pos, block_id,
            ) {
                return sections.set_block_state(pos, target.state);
            }
        }

        false
    }

    fn can_place_resolved_ore(
        region: &WorldGenRegion<'_>,
        registry: &Registry,
        random: &mut WorldgenRandom,
        config: &OreConfiguration,
        target: &ResolvedOreTarget,
        pos: BlockPos,
        block_id: usize,
    ) -> bool {
        if !target.matches(block_id, pos.y()) {
            return false;
        }

        if Self::should_skip_air_check(random, config.discard_chance_on_air_exposure) {
            return true;
        }

        !Self::is_adjacent_to_air(region, registry, pos)
    }

    fn can_place_resolved_ore_in_bulk(
        sections: &mut WorldGenBulkSectionAccess<'_, '_, '_>,
        registry: &Registry,
        random: &mut WorldgenRandom,
        config: &OreConfiguration,
        target: &ResolvedOreTarget,
        pos: BlockPos,
        block_id: usize,
    ) -> bool {
        if !target.matches(block_id, pos.y()) {
            return false;
        }

        if Self::should_skip_air_check(random, config.discard_chance_on_air_exposure) {
            return true;
        }

        !Self::is_adjacent_to_air_in_bulk(sections, registry, pos)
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

struct OreTestedPositions {
    words: SmallVec<[u64; 16]>,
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

struct ResolvedOreTargets {
    targets: SmallVec<[ResolvedOreTarget; 2]>,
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

#[derive(Clone, Copy)]
struct OreSearchVolume {
    size_xz: i64,
    size_xz_y: i64,
    tested_position_count: usize,
}

impl OreSearchVolume {
    fn new(size_xz: i32, size_y: i32) -> Option<Self> {
        let size_xz = i64::from(size_xz);
        let size_y = i64::from(size_y);
        if size_xz <= 0 || size_y <= 0 {
            return None;
        }

        let size_xz_y = size_xz.checked_mul(size_y)?;
        let tested_position_count = usize::try_from(size_xz_y.checked_mul(size_xz)?).ok()?;
        Some(Self {
            size_xz,
            size_xz_y,
            tested_position_count,
        })
    }

    #[inline]
    fn index_from_offsets(self, x_offset: i64, y_offset: i64, z_offset: i64) -> Option<usize> {
        if x_offset < 0 || y_offset < 0 || z_offset < 0 {
            return None;
        }

        // Matches vanilla OreFeature's BitSet index layout.
        let index = x_offset + y_offset * self.size_xz + z_offset * self.size_xz_y;
        usize::try_from(index).ok()
    }
}

impl ResolvedOreTargets {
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

        Self { targets }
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

    fn iter(&self) -> impl Iterator<Item = &ResolvedOreTarget> {
        self.targets.iter()
    }

    fn is_height_dependent(&self) -> bool {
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
        let block_id = Self::block_id_for_state(registry, state);
        self.targets
            .iter()
            .find_map(|target| target.matches(block_id, y).then_some(target.state))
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

#[inline(never)]
#[expect(
    clippy::too_many_arguments,
    reason = "isolated hot inner loop to prevent register spills inside do_place_ore"
)]
fn collect_batched_ore_node_candidates(
    node_x: f64,
    radius: f64,
    x_min: i32,
    x_max: i32,
    y_min: i32,
    z_min: i32,
    x_start: i32,
    y_start: i32,
    min_y: i32,
    size_xz: i64,
    z_base_offset: i64,
    z_step: usize,
    y_dists: &[f64],
    z_dists: &[f64],
    tested_words: &mut [u64],
    pending_no_air_sections: &mut SmallVec<[PendingOreSection; 8]>,
    active_section: &mut Option<(PendingOreSectionKey, usize)>,
) {
    for x in x_min..=x_max {
        let x_distance = (f64::from(x) + 0.5 - node_x) / radius;
        let x_distance_squared = x_distance * x_distance;
        if x_distance_squared >= 1.0 {
            continue;
        }
        let x_offset = i64::from(x) - i64::from(x_start);
        let chunk_x = SectionPos::block_to_section_coord(x);
        let local_x = (x & 15) as u8;

        for (y_step, &y_distance_squared) in y_dists.iter().enumerate() {
            let x_y_distance_squared = x_distance_squared + y_distance_squared;
            if x_y_distance_squared >= 1.0 {
                continue;
            }
            let y = y_min + y_step as i32;
            let y_offset = i64::from(y) - i64::from(y_start);
            let section_index = ((y - min_y) as usize) >> 4;
            let local_y = (y & 15) as u8;
            let mut tested_index = (x_offset + y_offset * size_xz + z_base_offset) as usize;

            for (z_step_i, &z_distance_squared) in z_dists.iter().enumerate() {
                if x_y_distance_squared + z_distance_squared < 1.0 {
                    let word_index = tested_index / u64::BITS as usize;
                    let mask = 1_u64 << (tested_index % u64::BITS as usize);
                    let word = &mut tested_words[word_index];
                    if *word & mask == 0 {
                        *word |= mask;
                        let z = z_min + z_step_i as i32;
                        let section_key = PendingOreSectionKey {
                            chunk_x,
                            chunk_z: SectionPos::block_to_section_coord(z),
                            section_index,
                        };
                        let Some(pos) =
                            PackedSectionBlockPos::from_local_xyz(local_x, local_y, (z & 15) as u8)
                        else {
                            panic!("masked ore section-local position escaped section");
                        };
                        push_pending_ore_position_cached(
                            pending_no_air_sections,
                            active_section,
                            section_key,
                            pos,
                        );
                    }
                }
                tested_index += z_step;
            }
        }
    }
}

#[inline]
fn push_pending_ore_position_cached(
    sections: &mut SmallVec<[PendingOreSection; 8]>,
    active: &mut Option<(PendingOreSectionKey, usize)>,
    key: PendingOreSectionKey,
    pos: PackedSectionBlockPos,
) {
    if let Some((active_key, active_idx)) = *active
        && active_key == key
    {
        sections[active_idx].positions.push(pos);
        return;
    }

    push_pending_ore_position_slow(sections, active, key, pos);
}

#[cold]
fn push_pending_ore_position_slow(
    sections: &mut SmallVec<[PendingOreSection; 8]>,
    active: &mut Option<(PendingOreSectionKey, usize)>,
    key: PendingOreSectionKey,
    pos: PackedSectionBlockPos,
) {
    if let Some((idx, section)) = sections
        .iter_mut()
        .enumerate()
        .find(|(_, section)| section.key == key)
    {
        section.positions.push(pos);
        *active = Some((key, idx));
        return;
    }

    let idx = sections.len();
    sections.push(PendingOreSection {
        key,
        positions: smallvec::smallvec![pos],
    });
    *active = Some((key, idx));
}

impl OreTestedPositions {
    fn with_capacity(bit_count: usize) -> Self {
        Self {
            words: smallvec::smallvec![0; bit_count.div_ceil(u64::BITS as usize)],
        }
    }

    fn ensure_index_capacity(&mut self, max_index: usize) {
        let required_words = max_index / u64::BITS as usize + 1;
        if required_words > self.words.len() {
            self.words.resize(required_words, 0);
        }
    }

    #[inline]
    fn insert(&mut self, index: usize) -> bool {
        let word_index = index / u64::BITS as usize;
        if word_index >= self.words.len() {
            self.grow_for_word(word_index);
        }

        let mask = 1_u64 << (index % u64::BITS as usize);
        let word = &mut self.words[word_index];
        if *word & mask != 0 {
            return false;
        }

        *word |= mask;
        true
    }

    #[cold]
    fn grow_for_word(&mut self, word_index: usize) {
        self.words.resize(word_index + 1, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::{OreSearchVolume, OreTestedPositions};

    #[test]
    fn ore_tested_position_index_matches_vanilla_layout() {
        let volume = OreSearchVolume::new(4, 6);
        assert_eq!(
            volume.and_then(|volume| volume.index_from_offsets(2, 3, 1)),
            Some(38)
        );
    }

    #[test]
    fn ore_tested_position_index_keeps_vanilla_inclusive_edge_layout() {
        let volume = OreSearchVolume::new(4, 6);
        assert_eq!(
            volume.and_then(|volume| volume.index_from_offsets(4, 0, 0)),
            Some(4)
        );
        assert_eq!(
            volume.and_then(|volume| volume.index_from_offsets(0, 1, 0)),
            Some(4)
        );
    }

    #[test]
    fn ore_tested_positions_deduplicate_and_grow() {
        let mut tested = OreTestedPositions::with_capacity(1);
        assert!(tested.insert(0));
        assert!(!tested.insert(0));
        assert!(tested.insert(130));
        assert!(!tested.insert(130));
    }
}
