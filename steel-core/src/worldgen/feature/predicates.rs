use steel_utils::ChunkPos;

use super::prelude::*;
use super::runner::FeatureDecorationRunner;
use super::sorter::BiomeBitset;

/// Block offsets relative to a chunk origin whose 8 fuzzed biome-quart corners all lie
/// inside the 3x3 chunk neighborhood `[center - 1, center + 1]`.
const FUZZED_NEIGHBORHOOD_MIN_OFFSET: i32 = -12;
const FUZZED_NEIGHBORHOOD_MAX_OFFSET: i32 = 27;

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

    #[inline]
    const fn pos_in_fuzzed_neighborhood(center: ChunkPos, pos: BlockPos) -> bool {
        let min_x = center.0.x * 16 + FUZZED_NEIGHBORHOOD_MIN_OFFSET;
        let max_x = center.0.x * 16 + FUZZED_NEIGHBORHOOD_MAX_OFFSET;
        let min_z = center.0.y * 16 + FUZZED_NEIGHBORHOOD_MIN_OFFSET;
        let max_z = center.0.y * 16 + FUZZED_NEIGHBORHOOD_MAX_OFFSET;
        pos.x() >= min_x && pos.x() <= max_x && pos.z() >= min_z && pos.z() <= max_z
    }

    pub(super) fn biome_allows_precomputed_feature(
        region: &WorldGenRegion<'_>,
        registry: &Registry,
        biome_zoom_seed: i64,
        origin: BlockPos,
        allowed_biomes: &BiomeBitset,
        all_neighborhood_biomes_allow: bool,
    ) -> bool {
        if all_neighborhood_biomes_allow
            && Self::pos_in_fuzzed_neighborhood(region.center(), origin)
        {
            return true;
        }
        let biome_id = usize::from(region.fuzzed_biome_id(biome_zoom_seed, origin));
        assert!(
            registry.biomes.by_id(biome_id).is_some(),
            "biome filter resolved unknown biome id {biome_id}"
        );
        allowed_biomes.contains(biome_id)
    }

    pub(super) fn biome_allows_feature(
        region: &WorldGenRegion<'_>,
        registry: &Registry,
        biome_zoom_seed: i64,
        origin: BlockPos,
        biome_filter_feature_key: Option<&Identifier>,
    ) -> bool {
        let biome_id = region.fuzzed_biome_id(biome_zoom_seed, origin);
        let Some(biome) = registry.biomes.by_id(usize::from(biome_id)) else {
            panic!("biome filter resolved unknown biome id {biome_id}");
        };
        let Some(target_feature_key) = biome_filter_feature_key else {
            panic!(
                "Tried to biome check an unregistered feature, or a feature that should not restrict the biome"
            );
        };

        biome
            .features
            .iter()
            .flatten()
            .any(|feature_key| feature_key == target_feature_key)
    }
}
