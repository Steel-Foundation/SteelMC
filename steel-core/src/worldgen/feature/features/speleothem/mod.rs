//! Vanilla speleothem features and the helpers they share.

use crate::worldgen::feature::prelude::*;
use crate::worldgen::feature::runner::FeatureDecorationRunner;

mod cluster;
mod large;
mod single;

/// Y levels of the solid blocks bounding a vertical gap; an open end has none.
#[derive(Clone, Copy)]
struct Column {
    floor: Option<i32>,
    ceiling: Option<i32>,
}

impl Column {
    /// Scans up and down from `pos`, or returns `None` when `pos` is not inside a column.
    fn scan(
        region: &WorldGenRegion<'_>,
        pos: BlockPos,
        search_range: i32,
        inside_column: impl Fn(BlockStateId) -> bool,
        valid_edge: impl Fn(BlockStateId) -> bool,
    ) -> Option<Self> {
        if !inside_column(region.block_state(pos)) {
            return None;
        }

        let scan_direction = |direction| {
            let mut pos = pos;
            for _ in 1..search_range {
                if !inside_column(region.block_state(pos)) {
                    break;
                }
                pos = pos.relative(direction);
            }
            valid_edge(region.block_state(pos)).then_some(pos.y())
        };

        Some(Self {
            ceiling: scan_direction(Direction::Up),
            floor: scan_direction(Direction::Down),
        })
    }

    const fn height(self) -> Option<i32> {
        match (self.floor, self.ceiling) {
            (Some(floor), Some(ceiling)) => Some(ceiling - floor - 1),
            _ => None,
        }
    }
}

impl FeatureDecorationRunner {
    #[expect(
        clippy::too_many_arguments,
        reason = "keeps vanilla speleothem growth parameters explicit"
    )]
    fn grow_speleothem(
        region: &mut WorldGenRegion<'_>,
        start_pos: BlockPos,
        tip_direction: Direction,
        height: i32,
        merged_tip: bool,
        base_block: BlockRef,
        pointed_block: BlockRef,
        replaceable_blocks: &BlockHolderSet,
        base_block_transformer: SpeleothemBaseBlockTransformer,
    ) {
        if !Self::is_speleothem_base(
            region.block_state(start_pos.relative(tip_direction.opposite())),
            base_block,
            replaceable_blocks,
        ) {
            return;
        }

        let mut pos = start_pos;
        Self::build_base_to_tip_speleothem_column(
            tip_direction,
            height,
            merged_tip,
            pointed_block,
            base_block_transformer,
            |state| {
                let state = Self::copy_waterlogged_from(region, pos, state);
                let _ = region.set_block_state(pos, state, UpdateFlags::UPDATE_CLIENTS);
                pos = pos.relative(tip_direction);
            },
        );
    }

    fn build_base_to_tip_speleothem_column(
        direction: Direction,
        total_length: i32,
        merged_tip: bool,
        pointed_block: BlockRef,
        base_block_transformer: SpeleothemBaseBlockTransformer,
        mut consumer: impl FnMut(BlockStateId),
    ) {
        for remaining_length in (1..=total_length).rev() {
            let is_column_base = remaining_length == total_length;
            let thickness = match remaining_length {
                1 if merged_tip => SpeleothemThickness::TipMerge,
                1 => SpeleothemThickness::Tip,
                2 => SpeleothemThickness::Frustum,
                _ if is_column_base => SpeleothemThickness::Base,
                _ => SpeleothemThickness::Middle,
            };

            let state = Self::create_pointed_speleothem(pointed_block, direction, thickness);
            let attaches = is_column_base
                && base_block_transformer == SpeleothemBaseBlockTransformer::SetAttached
                && state
                    .try_get_value(&BlockStateProperties::ATTACHED)
                    .is_some();
            consumer(if attaches {
                state.set_value(&BlockStateProperties::ATTACHED, true)
            } else {
                state
            });
        }
    }

    fn create_pointed_speleothem(
        pointed_block: BlockRef,
        direction: Direction,
        thickness: SpeleothemThickness,
    ) -> BlockStateId {
        pointed_block
            .default_state()
            .set_value(&BlockStateProperties::VERTICAL_DIRECTION, direction)
            .set_value(&BlockStateProperties::SPELEOTHEM_THICKNESS, thickness)
    }

    fn place_speleothem_base_block_if_possible(
        region: &mut WorldGenRegion<'_>,
        pos: BlockPos,
        base_block: BlockRef,
        replaceable_blocks: &BlockHolderSet,
    ) -> bool {
        if !Self::block_matches_holder_set(region.block_state(pos).get_block(), replaceable_blocks)
        {
            return false;
        }

        region.set_block_state(pos, base_block.default_state(), UpdateFlags::UPDATE_CLIENTS)
    }

    fn is_speleothem_base(
        state: BlockStateId,
        base_block: BlockRef,
        replaceable_blocks: &BlockHolderSet,
    ) -> bool {
        let block = state.get_block();
        block == base_block || Self::block_matches_holder_set(block, replaceable_blocks)
    }

    fn is_empty_or_water(state: BlockStateId) -> bool {
        state.is_air() || state.get_block() == &vanilla_blocks::WATER
    }

    fn is_empty_or_water_or_lava(state: BlockStateId) -> bool {
        Self::is_empty_or_water(state) || state.get_block() == &vanilla_blocks::LAVA
    }

    fn is_lava(region: &WorldGenRegion<'_>, pos: BlockPos) -> bool {
        region.block_state(pos).get_block() == &vanilla_blocks::LAVA
    }
}
