use steel_utils::ChunkPos;

use super::prelude::*;
use super::runner::FeatureDecorationRunner;
use super::sorter::BiomeBitset;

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

    /// Checks the biome filter against the precomputed biomes of a registered feature.
    ///
    /// `all_neighborhood_biomes_allow` covers the 3x3 chunks around the region's center.
    pub(super) fn biome_allows_precomputed_feature(
        region: &WorldGenRegion<'_>,
        origin: BlockPos,
        allowed_biomes: &BiomeBitset,
        all_neighborhood_biomes_allow: bool,
    ) -> bool {
        let distance = (ChunkPos::from_block_pos(origin).0 - region.center().0).abs();
        if all_neighborhood_biomes_allow && distance.max_element() <= 1 {
            return true;
        }
        allowed_biomes.contains(region.biome(origin).id())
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
