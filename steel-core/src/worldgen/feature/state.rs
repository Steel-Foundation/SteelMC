use super::prelude::*;
use super::runner::FeatureDecorationRunner;

impl FeatureDecorationRunner {
    pub(super) fn block_matches_holder_set(block: BlockRef, blocks: &BlockHolderSet) -> bool {
        match blocks {
            BlockHolderSet::Tag(tag) => block.has_tag(*tag),
            BlockHolderSet::Entries(entries) => entries.contains(&block),
        }
    }

    pub(super) fn legacy_block_from_fluid_state(
        registry: &Registry,
        fluid_state: FluidState,
    ) -> BlockStateId {
        let Some(block) = registry.blocks.by_key(&fluid_state.fluid_id.block) else {
            panic!(
                "fluid {} references unknown legacy block {}",
                fluid_state.fluid_id.key, fluid_state.fluid_id.block
            );
        };

        let mut state = registry.blocks.get_default_state_id(block);
        if registry
            .blocks
            .try_get_property(state, &BlockStateProperties::LEVEL)
            .is_some()
        {
            state = BlockStateProviderEvaluator::set_int_property_by_name(
                registry,
                state,
                "level",
                i32::from(fluid_state.to_block_level()),
            );
        }
        state
    }
}
