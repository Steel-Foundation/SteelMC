use crate::worldgen::feature::prelude::*;
use crate::worldgen::feature::runner::FeatureDecorationRunner;

impl FeatureDecorationRunner {
    pub(in crate::worldgen::feature) fn place_end_platform_feature(
        level: &impl LevelAccessor,
        origin: BlockPos,
    ) -> bool {
        Self::create_end_platform(level, origin);
        true
    }

    pub(in crate::worldgen::feature) fn create_end_platform(
        level: &impl LevelAccessor,
        origin: BlockPos,
    ) {
        let obsidian = vanilla_blocks::OBSIDIAN.default_state();
        let air = vanilla_blocks::AIR.default_state();

        for dz in -2..=2 {
            for dx in -2..=2 {
                for dy in -1..3 {
                    let pos = origin.offset(dx, dy, dz);
                    let state = if dy == -1 { obsidian } else { air };
                    if level.get_block_state(pos).get_block() != state.get_block() {
                        let _ = level.set_block_state(pos, state, UpdateFlags::UPDATE_ALL);
                    }
                }
            }
        }
    }
}
