use super::prelude::*;
use super::runner::FeatureDecorationRunner;

impl FeatureDecorationRunner {
    pub(super) fn test_optional_block_predicate(
        level: &impl LevelReader,
        registry: &Registry,
        predicate: Option<&BlockPredicate>,
        origin: BlockPos,
    ) -> bool {
        predicate.is_none_or(|predicate| {
            BlockStateProviderEvaluator::test_block_predicate(level, registry, predicate, origin)
        })
    }

    pub(super) fn biome_allows_feature(
        region: &WorldGenRegion<'_>,
        origin: BlockPos,
        biome_filter_feature_key: Option<&Identifier>,
    ) -> bool {
        let Some(target_feature_key) = biome_filter_feature_key else {
            panic!(
                "Tried to biome check an unregistered feature, or a feature that should not restrict the biome"
            );
        };

        region
            .biome(origin)
            .features
            .iter()
            .flatten()
            .any(|feature_key| feature_key == target_feature_key)
    }
}
