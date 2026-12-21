use smallvec::SmallVec;

use steel_registry::vanilla_block_tags::BlockTag;

use super::{TreeBounds, TreePlacement};
use crate::java_block_pos_set::JavaBlockPosSet;
use crate::worldgen::feature::prelude::*;
use crate::worldgen::feature::runner::FeatureDecorationRunner;

const LEAF_DISTANCE_LIMIT: usize = 7;
/// Inline bitset capacity (1024 bits = 128 B) covers typical trees without heap allocation.
const TREE_BITSET_INLINE_WORDS: usize = 16;

/// Dense 3D voxel occupancy bitset mirroring vanilla's `BitSetDiscreteVoxelShape`.
struct TreeShapeBitset {
    min_x: i32,
    min_y: i32,
    min_z: i32,
    size_x: usize,
    size_y: usize,
    size_z: usize,
    words: SmallVec<[u64; TREE_BITSET_INLINE_WORDS]>,
}

impl TreeShapeBitset {
    fn new(bounds: TreeBounds) -> Self {
        let size_x = (bounds.max_x - bounds.min_x + 1) as usize;
        let size_y = (bounds.max_y - bounds.min_y + 1) as usize;
        let size_z = (bounds.max_z - bounds.min_z + 1) as usize;
        let word_count = (size_x * size_y * size_z).div_ceil(u64::BITS as usize);
        Self {
            min_x: bounds.min_x,
            min_y: bounds.min_y,
            min_z: bounds.min_z,
            size_x,
            size_y,
            size_z,
            words: SmallVec::from_elem(0, word_count),
        }
    }

    #[inline]
    fn bit_index(&self, pos: BlockPos) -> Option<usize> {
        let lx = pos.x().checked_sub(self.min_x)?;
        let ly = pos.y().checked_sub(self.min_y)?;
        let lz = pos.z().checked_sub(self.min_z)?;
        if lx < 0 || ly < 0 || lz < 0 {
            return None;
        }
        let (lx, ly, lz) = (lx as usize, ly as usize, lz as usize);
        if lx >= self.size_x || ly >= self.size_y || lz >= self.size_z {
            return None;
        }
        Some((lx * self.size_y + ly) * self.size_z + lz)
    }

    #[inline]
    fn insert_pos(&mut self, pos: BlockPos) {
        if let Some(index) = self.bit_index(pos) {
            self.words[index >> 6] |= 1u64 << (index & 63);
        }
    }

    #[inline]
    fn contains_pos(&self, pos: BlockPos) -> bool {
        self.bit_index(pos)
            .is_some_and(|index| (self.words[index >> 6] & (1u64 << (index & 63))) != 0)
    }

    #[inline]
    fn contains_local(&self, lx: usize, ly: usize, lz: usize) -> bool {
        let index = (lx * self.size_y + ly) * self.size_z + lz;
        (self.words[index >> 6] & (1u64 << (index & 63))) != 0
    }
}

impl FeatureDecorationRunner {
    pub(super) fn update_tree_leaves(
        region: &mut impl LevelAccessor,
        bounds: TreeBounds,
        placement: &TreePlacement,
    ) {
        let mut shape = TreeShapeBitset::new(bounds);
        for pos in placement
            .decorations
            .java_order()
            .copied()
            .chain(placement.roots.java_order().copied())
        {
            shape.insert_pos(pos);
        }

        let mut frontiers = (0..LEAF_DISTANCE_LIMIT)
            .map(|_| JavaBlockPosSet::default())
            .collect::<Vec<_>>();
        for pos in placement.trunks.java_order().copied() {
            frontiers[0].insert(pos);
        }
        let mut smallest_distance = 0;

        loop {
            while smallest_distance < LEAF_DISTANCE_LIMIT && frontiers[smallest_distance].is_empty()
            {
                smallest_distance += 1;
            }
            if smallest_distance >= LEAF_DISTANCE_LIMIT {
                break;
            }

            let Some(pos) = take_frontier_position(&mut frontiers[smallest_distance]) else {
                continue;
            };
            if !bounds.contains(pos) {
                continue;
            }

            if smallest_distance != 0 {
                let state = region.get_block_state(pos);
                if state
                    .try_get_value(&BlockStateProperties::DISTANCE)
                    .is_some()
                {
                    let distance = smallest_distance as u8;
                    Self::set_tree_block(
                        region,
                        pos,
                        state.set_value(&BlockStateProperties::DISTANCE, distance),
                    );
                }
            }

            shape.insert_pos(pos);

            for direction in Self::VANILLA_DIRECTION_VALUES {
                let neighbor_pos = pos.relative(direction);
                if !bounds.contains(neighbor_pos) || shape.contains_pos(neighbor_pos) {
                    continue;
                }

                let state = region.get_block_state(neighbor_pos);
                let Some(distance) = Self::tree_optional_leaf_distance_at(state) else {
                    continue;
                };
                let new_distance = distance.min((smallest_distance + 1) as u8);
                if new_distance < LEAF_DISTANCE_LIMIT as u8 {
                    frontiers[usize::from(new_distance)].insert(neighbor_pos);
                    smallest_distance = smallest_distance.min(usize::from(new_distance));
                }
            }
        }

        Self::update_tree_shape_at_edge(region, bounds, &shape);
    }

    fn update_tree_shape_at_edge(
        region: &mut impl LevelAccessor,
        bounds: TreeBounds,
        shape: &TreeShapeBitset,
    ) {
        let mut scheduled_leaf_ticks = TreeShapeBitset::new(bounds);

        for lx in 0..shape.size_x {
            let x = bounds.min_x + lx as i32;
            for ly in 0..shape.size_y {
                let y = bounds.min_y + ly as i32;
                let mut last_full = false;
                for lz in 0..=shape.size_z {
                    let full = lz < shape.size_z && shape.contains_local(lx, ly, lz);
                    if !last_full && full {
                        Self::update_tree_shape_face(
                            region,
                            &mut scheduled_leaf_ticks,
                            BlockPos::new(x, y, bounds.min_z + lz as i32),
                            Direction::North,
                        );
                    }
                    if last_full && !full {
                        Self::update_tree_shape_face(
                            region,
                            &mut scheduled_leaf_ticks,
                            BlockPos::new(x, y, bounds.min_z + lz as i32 - 1),
                            Direction::South,
                        );
                    }
                    last_full = full;
                }
            }
        }

        for lz in 0..shape.size_z {
            let z = bounds.min_z + lz as i32;
            for lx in 0..shape.size_x {
                let x = bounds.min_x + lx as i32;
                let mut last_full = false;
                for ly in 0..=shape.size_y {
                    let full = ly < shape.size_y && shape.contains_local(lx, ly, lz);
                    if !last_full && full {
                        Self::update_tree_shape_face(
                            region,
                            &mut scheduled_leaf_ticks,
                            BlockPos::new(x, bounds.min_y + ly as i32, z),
                            Direction::Down,
                        );
                    }
                    if last_full && !full {
                        Self::update_tree_shape_face(
                            region,
                            &mut scheduled_leaf_ticks,
                            BlockPos::new(x, bounds.min_y + ly as i32 - 1, z),
                            Direction::Up,
                        );
                    }
                    last_full = full;
                }
            }
        }

        for ly in 0..shape.size_y {
            let y = bounds.min_y + ly as i32;
            for lz in 0..shape.size_z {
                let z = bounds.min_z + lz as i32;
                let mut last_full = false;
                for lx in 0..=shape.size_x {
                    let full = lx < shape.size_x && shape.contains_local(lx, ly, lz);
                    if !last_full && full {
                        Self::update_tree_shape_face(
                            region,
                            &mut scheduled_leaf_ticks,
                            BlockPos::new(bounds.min_x + lx as i32, y, z),
                            Direction::West,
                        );
                    }
                    if last_full && !full {
                        Self::update_tree_shape_face(
                            region,
                            &mut scheduled_leaf_ticks,
                            BlockPos::new(bounds.min_x + lx as i32 - 1, y, z),
                            Direction::East,
                        );
                    }
                    last_full = full;
                }
            }
        }
    }

    fn update_tree_shape_face(
        region: &mut impl LevelAccessor,
        scheduled_leaf_ticks: &mut TreeShapeBitset,
        pos: BlockPos,
        direction: Direction,
    ) {
        let neighbor_pos = pos.relative(direction);
        let state = region.get_block_state(pos);
        let neighbor_state = region.get_block_state(neighbor_pos);

        let new_state = if state.is_air() {
            state
        } else if state.get_block().has_tag(BlockTag::LEAVES) {
            // Leaves never mutate state in update_shape; handle once here instead of
            // duplicating tick scheduling through both the leaf helper and BLOCK_BEHAVIORS.
            Self::update_leaf_shape_at_edge(
                region,
                scheduled_leaf_ticks,
                pos,
                state,
                neighbor_state,
            );
            state
        } else {
            let updated = BLOCK_BEHAVIORS
                .get_behavior(state.get_block())
                .update_shape(state, region, pos, direction, neighbor_pos, neighbor_state);
            if state != updated {
                let _ = region.set_block_state(pos, updated, UpdateFlags::UPDATE_CLIENTS);
            }
            updated
        };

        if neighbor_state.is_air() {
            return;
        }
        if neighbor_state.get_block().has_tag(BlockTag::LEAVES) {
            Self::update_leaf_shape_at_edge(
                region,
                scheduled_leaf_ticks,
                neighbor_pos,
                neighbor_state,
                new_state,
            );
            return;
        }

        let new_neighbor_state = BLOCK_BEHAVIORS
            .get_behavior(neighbor_state.get_block())
            .update_shape(
                neighbor_state,
                region,
                neighbor_pos,
                direction.opposite(),
                pos,
                new_state,
            );
        if neighbor_state != new_neighbor_state {
            let _ = region.set_block_state(
                neighbor_pos,
                new_neighbor_state,
                UpdateFlags::UPDATE_CLIENTS,
            );
        }
    }

    fn update_leaf_shape_at_edge(
        region: &mut impl LevelAccessor,
        scheduled_leaf_ticks: &mut TreeShapeBitset,
        pos: BlockPos,
        state: BlockStateId,
        neighbor_state: BlockStateId,
    ) {
        let is_waterlogged = state.try_get_value(&BlockStateProperties::WATERLOGGED) == Some(true);
        if !is_waterlogged && scheduled_leaf_ticks.contains_pos(pos) {
            return;
        }

        let Some(distance) = state.try_get_value(&BlockStateProperties::DISTANCE) else {
            return;
        };

        if !Self::tree_can_schedule_tick_at(region, pos) {
            return;
        }

        if is_waterlogged {
            let _ = region.schedule_fluid_tick_default(pos, &vanilla_fluids::WATER, 5);
        }

        let distance_from_neighbor = Self::tree_leaf_distance_at(neighbor_state) + 1;
        if (distance_from_neighbor != 1 || distance != distance_from_neighbor)
            && region.schedule_block_tick_default(pos, state.get_block(), 1)
            && !is_waterlogged
        {
            scheduled_leaf_ticks.insert_pos(pos);
        }
    }

    fn tree_optional_leaf_distance_at(state: BlockStateId) -> Option<u8> {
        if state
            .get_block()
            .has_tag(BlockTag::PREVENTS_NEARBY_LEAF_DECAY)
        {
            return Some(0);
        }

        state.try_get_value(&BlockStateProperties::DISTANCE)
    }

    fn tree_leaf_distance_at(state: BlockStateId) -> u8 {
        Self::tree_optional_leaf_distance_at(state).unwrap_or(7)
    }

    fn tree_can_schedule_tick_at(region: &mut impl LevelAccessor, pos: BlockPos) -> bool {
        region.can_write_to_chunk(
            SectionPos::block_to_section_coord(pos.x()),
            SectionPos::block_to_section_coord(pos.z()),
        )
    }
}

fn take_frontier_position(frontier: &mut JavaBlockPosSet) -> Option<BlockPos> {
    frontier.pop_java_ordered_position()
}
