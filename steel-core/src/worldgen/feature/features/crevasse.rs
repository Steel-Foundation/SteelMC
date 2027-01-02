use std::collections::{BTreeMap, VecDeque};
use std::f32::consts::{PI, TAU};

use steel_math::length_squared_2d;

use crate::worldgen::feature::prelude::*;
use crate::worldgen::feature::runner::FeatureDecorationRunner;

/// Columns whose surface differs more than this from a neighbor's are left out.
const MAX_STEP_HEIGHT_DIFFERENCE: i32 = 1;
const MIN_RADIUS: f32 = 0.5;
const YAW_ACCELERATION_DECAY: f32 = 0.5;

/// Columns to carve by block X and Z, which is also the order vanilla carves them in.
type CarveColumns = BTreeMap<(i32, i32), CarveColumn>;

#[derive(Clone, Copy)]
struct CarveColumn {
    surface_pos: BlockPos,
    original_surface_block: BlockStateId,
    depth: i32,
}

impl CarveColumn {
    const fn bottom_y(self) -> i32 {
        self.surface_pos.y() - self.depth
    }

    const fn contains_y(self, y: i32) -> bool {
        y >= self.bottom_y() && y <= self.surface_pos.y()
    }
}

/// The path of one half of the crevasse, starting at the origin.
struct Branch {
    length: i32,
    carve_depth: i32,
    yaw: f32,
}

impl FeatureDecorationRunner {
    pub(in crate::worldgen::feature) fn place_crevasse_feature(
        region: &mut WorldGenRegion<'_>,
        registry: &Registry,
        random: &mut WorldgenRandom,
        config: &CrevasseConfiguration,
        origin: BlockPos,
    ) -> bool {
        let carve_depth = config.carve_depth.sample(random);
        if origin.y() <= region.min_y() + carve_depth {
            return false;
        }

        let yaw = random.next_f32() * TAU;
        let fill_depth = config.fill_depth.sample(random);
        let mut columns = CarveColumns::new();
        for yaw in [yaw, yaw + PI] {
            let branch = Branch {
                length: config.max_length / 2,
                carve_depth,
                yaw,
            };
            Self::append_crevasse_branch(
                &mut columns,
                region,
                registry,
                random,
                config,
                origin,
                branch,
            );
        }

        let columns = Self::connected_crevasse_columns(&columns, origin);
        if columns.len() < config.min_footprint {
            return false;
        }
        let Some(lowest_surface_y) = columns.values().map(|column| column.surface_pos.y()).min()
        else {
            return false;
        };

        let fill_level = (origin.y() - fill_depth).min(lowest_surface_y - 1);
        for &column in columns.values() {
            Self::carve_crevasse_column(
                region, registry, random, config, &columns, column, fill_level,
            );
        }
        true
    }

    fn append_crevasse_branch(
        columns: &mut CarveColumns,
        region: &WorldGenRegion<'_>,
        registry: &Registry,
        random: &mut WorldgenRandom,
        config: &CrevasseConfiguration,
        origin: BlockPos,
        branch: Branch,
    ) {
        let mut cursor_x = f64::from(origin.x());
        let mut cursor_z = f64::from(origin.z());
        let mut surface_y = origin.y();
        let mut yaw = branch.yaw;
        let mut yaw_acceleration = 0.0_f32;

        for step in 0..branch.length {
            cursor_x += f64::from(yaw).cos();
            cursor_z += f64::from(yaw).sin();
            let turn_direction = random.next_gaussian() as f32;
            let turn_magnitude = random.next_f32();
            yaw_acceleration = yaw_acceleration * YAW_ACCELERATION_DECAY
                + turn_direction * turn_magnitude * config.twistiness;
            yaw += yaw_acceleration * config.turn_factor;

            let center = BlockPos::new(fast_floor(cursor_x), surface_y, fast_floor(cursor_z));
            let Some(surface) = Self::find_carvable_surface(
                region,
                registry,
                config,
                center,
                config.cursor_surface_search_range,
            ) else {
                continue;
            };
            surface_y = surface.y();

            let progress = step as f32 / branch.length as f32;
            let taper = 1.0 - progress * config.tapering;
            let radius = (config.max_width as f32 * 0.5 * taper).max(MIN_RADIUS);
            let max_depth = ((branch.carve_depth as f32 * taper) as i32).max(1);
            Self::append_crevasse_disk(
                columns, region, registry, config, surface, radius, max_depth,
            );
        }
    }

    fn append_crevasse_disk(
        columns: &mut CarveColumns,
        region: &WorldGenRegion<'_>,
        registry: &Registry,
        config: &CrevasseConfiguration,
        center: BlockPos,
        radius: f32,
        max_depth: i32,
    ) {
        let expanded_radius = radius.ceil() as i32;
        for dx in -expanded_radius..=expanded_radius {
            for dz in -expanded_radius..=expanded_radius {
                if length_squared_2d(dx, dz) as f32 > radius * radius {
                    continue;
                }
                let column_center = center.offset(dx, 0, dz);
                let key = (column_center.x(), column_center.z());
                if columns.contains_key(&key) {
                    continue;
                }
                let Some(surface_pos) = Self::find_carvable_surface(
                    region,
                    registry,
                    config,
                    column_center,
                    config.column_surface_search_range,
                ) else {
                    continue;
                };

                let mut depth = 0;
                while depth + 1 < max_depth
                    && BlockStateProviderEvaluator::test_block_predicate(
                        region,
                        registry,
                        &config.carvable_blocks,
                        surface_pos.offset(0, -(depth + 1), 0),
                    )
                {
                    depth += 1;
                }
                columns.insert(
                    key,
                    CarveColumn {
                        surface_pos,
                        original_surface_block: region.block_state(surface_pos),
                        depth,
                    },
                );
            }
        }
    }

    /// Finds the highest carvable block with air above it around `center`.
    fn find_carvable_surface(
        region: &WorldGenRegion<'_>,
        registry: &Registry,
        config: &CrevasseConfiguration,
        center: BlockPos,
        search_range: i32,
    ) -> Option<BlockPos> {
        let top = center.offset(0, search_range / 2, 0);
        let min_y = region.min_y().max(top.y() - search_range);
        let mut is_above_air = region.block_state(top.above()).is_air();
        for y in (min_y..=top.y()).rev() {
            let pos = BlockPos::new(top.x(), y, top.z());
            if is_above_air
                && BlockStateProviderEvaluator::test_block_predicate(
                    region,
                    registry,
                    &config.carvable_blocks,
                    pos,
                )
            {
                return Some(pos);
            }
            is_above_air = region.block_state(pos).is_air();
        }
        None
    }

    fn has_steep_neighbor(columns: &CarveColumns, column: CarveColumn) -> bool {
        Direction::HORIZONTAL.into_iter().any(|direction| {
            let neighbor_pos = column.surface_pos.relative(direction);
            columns
                .get(&(neighbor_pos.x(), neighbor_pos.z()))
                .is_some_and(|neighbor| {
                    (column.surface_pos.y() - neighbor.surface_pos.y()).abs()
                        > MAX_STEP_HEIGHT_DIFFERENCE
                })
        })
    }

    /// Keeps the columns that connect to the origin without passing a steep step.
    fn connected_crevasse_columns(columns: &CarveColumns, origin: BlockPos) -> CarveColumns {
        let mut connected = CarveColumns::new();
        let mut pending = VecDeque::from([(origin.x(), origin.z())]);
        while let Some(key) = pending.pop_front() {
            if connected.contains_key(&key) {
                continue;
            }
            let Some(&column) = columns.get(&key) else {
                continue;
            };
            if Self::has_steep_neighbor(columns, column) {
                continue;
            }
            connected.insert(key, column);
            pending.extend(Direction::HORIZONTAL.map(|direction| {
                let neighbor_pos = column.surface_pos.relative(direction);
                (neighbor_pos.x(), neighbor_pos.z())
            }));
        }
        connected
    }

    fn carve_crevasse_column(
        region: &WorldGenRegion<'_>,
        registry: &Registry,
        random: &mut WorldgenRandom,
        config: &CrevasseConfiguration,
        columns: &CarveColumns,
        column: CarveColumn,
        fill_level: i32,
    ) {
        let air = vanilla_blocks::AIR.default_state();
        let bottom_y = column.bottom_y();
        let mut carved_any_block = false;
        for y in (bottom_y..=column.surface_pos.y()).rev() {
            let pos = BlockPos::new(column.surface_pos.x(), y, column.surface_pos.z());
            let fill_state = BlockStateProviderEvaluator::sample_block_state_provider_optional(
                region,
                registry,
                random,
                &config.fill_block,
                pos,
            )
            .filter(|_| y <= fill_level);
            if fill_state.is_none() && Self::would_expose_side_liquid(region, pos) {
                break;
            }

            let state = fill_state.unwrap_or(air);
            Self::seal_crevasse_sides(region, registry, config, columns, column, pos, state);
            let _ = region.set_block_state(pos, state, UpdateFlags::UPDATE_CLIENTS);
            if fill_state.is_some() && y == bottom_y {
                Self::seal_crevasse_block(region, registry, config, column, pos.below(), state);
            }
            carved_any_block = true;
        }

        if carved_any_block
            && let Some(state) = BlockStateProviderEvaluator::sample_block_state_provider_optional(
                region,
                registry,
                random,
                &config.surface_block,
                column.surface_pos,
            )
        {
            let _ = region.set_block_state(column.surface_pos, state, UpdateFlags::UPDATE_CLIENTS);
        }
    }

    fn would_expose_side_liquid(region: &WorldGenRegion<'_>, pos: BlockPos) -> bool {
        Direction::HORIZONTAL.into_iter().any(|direction| {
            let state = region.block_state(pos.relative(direction));
            !get_fluid_state_from_block(state).is_empty()
        })
    }

    /// Seals the sides of a carved block that do not open into another column.
    fn seal_crevasse_sides(
        region: &WorldGenRegion<'_>,
        registry: &Registry,
        config: &CrevasseConfiguration,
        columns: &CarveColumns,
        column: CarveColumn,
        pos: BlockPos,
        carved_state: BlockStateId,
    ) {
        for direction in Direction::HORIZONTAL {
            let neighbor_pos = pos.relative(direction);
            let is_carved = columns
                .get(&(neighbor_pos.x(), neighbor_pos.z()))
                .is_some_and(|neighbor| neighbor.contains_y(pos.y()));
            if !is_carved {
                Self::seal_crevasse_block(
                    region,
                    registry,
                    config,
                    column,
                    neighbor_pos,
                    carved_state,
                );
            }
        }
    }

    /// Replaces a block that would let the crevasse leak with the column's old surface block.
    fn seal_crevasse_block(
        region: &WorldGenRegion<'_>,
        registry: &Registry,
        config: &CrevasseConfiguration,
        column: CarveColumn,
        pos: BlockPos,
        carved_state: BlockStateId,
    ) {
        if BlockStateProviderEvaluator::test_block_predicate(
            region,
            registry,
            &config.acceptable_barrier,
            pos,
        ) || region.block_state(pos).get_block() == carved_state.get_block()
        {
            return;
        }
        let _ = region.set_block_state(
            pos,
            column.original_surface_block,
            UpdateFlags::UPDATE_CLIENTS,
        );
    }
}
