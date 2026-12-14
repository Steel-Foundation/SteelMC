pub(super) use std::sync::LazyLock;

pub(super) use rustc_hash::FxHashSet;

pub(super) use steel_math::{fast_floor, lerp};
pub(super) use steel_registry::biome::{BiomeRef, TemperatureModifier};
pub(super) use steel_registry::blocks::{
    Block, BlockRef, block_state_ext::BlockStateExt as _, properties::BambooLeaves,
    properties::BlockStateProperties, properties::CreakingHeartState, properties::DoubleBlockHalf,
    properties::SpeleothemThickness, properties::WallSide, shapes,
};
pub(super) use steel_registry::feature::{
    AttachedToLeavesDecorator, AttachedToLogsDecorator, BambooConfiguration,
    BasaltColumnsConfiguration, BendingTrunkPlacer, BlobFoliagePlacer, BlockBlobConfiguration,
    BlockColumnConfiguration, BlockHolderSet, BlockPileConfiguration, BlockPredicate,
    BlockStateData, BlockStateProviderKind, CherryFoliagePlacer, CherryTrunkPlacer,
    ConfiguredFeatureKind, ConfiguredFeatureRef, DeltaFeatureConfiguration, DiskConfiguration,
    DripstoneClusterConfiguration, EndGatewayConfiguration, EndSpike, EndSpikeConfiguration,
    FallenTreeConfiguration, FeatureHeightmap, FeatureSize, FluidStateData, FoliagePlacer,
    FossilConfiguration, GeodeBlockSettings, GeodeConfiguration, HugeFungusConfiguration,
    HugeMushroomConfiguration, LakeConfiguration, LargeDripstoneConfiguration,
    MangroveRootPlacement, MangroveRootPlacer, MultifaceGrowthConfiguration,
    NetherForestVegetationConfiguration, NetherrackReplaceBlobsConfiguration, OreConfiguration,
    PlaceOnGroundDecorator, PlacedFeatureData, PlacedFeatureEntryRef, PlacedFeatureRef,
    PlacementModifier, PointedDripstoneConfiguration, PoplarFoliagePlacer, PoplarTrunkPlacer,
    ProjectedRandomPatchySquareConfiguration, RandomNeighborSpreadConfiguration,
    RandomSpreadFoliagePlacer, RootPlacer, RootSystemConfiguration, SculkPatchConfiguration,
    SeaPickleConfiguration, SeagrassConfiguration, SimpleBlockConfiguration,
    SingleBlockPillarConfiguration, SpeleothemClusterConfiguration, SpeleothemConfiguration,
    SpikeConfiguration, SpringConfiguration, SteppedColumnClusterConfiguration, TreeConfiguration,
    TreeDecorator, TrunkPlacer, TwistingVinesConfiguration, UnderwaterMagmaConfiguration,
    UpwardsBranchingTrunkPlacer, VegetationPatchConfiguration, VerticalSurface,
};
pub(super) use steel_registry::fluid::{FluidRef, FluidState, FluidStateExt as _};
pub(super) use steel_registry::structure_processor::StructureRuleTestData;
pub(super) use steel_registry::{
    REGISTRY, Registry, RegistryEntry as _, RegistryExt as _, Tag, TagRef, TaggedRegistryExt as _,
    vanilla_blocks, vanilla_fluids,
};
pub(super) use steel_utils::axis::Axis;
pub(super) use steel_utils::random::{
    Random as _, RandomSource, legacy_random::LegacyRandom, worldgen_random::WorldgenRandom,
};
pub(super) use steel_utils::types::UpdateFlags;
pub(super) use steel_utils::value_providers::IntProvider;
pub(super) use steel_utils::{BlockPos, BlockStateId, Direction, Identifier, Rotation, SectionPos};
pub(super) use steel_worldgen::noise::{NormalNoise, PerlinSimplexNoise};

pub(super) use crate::behavior::BLOCK_BEHAVIORS;
pub(super) use crate::chunk::heightmap::HeightmapType;
pub(super) use crate::chunk::status::ChunkStatus;
pub(super) use crate::fluid::state::get_fluid_state_from_block;
pub(super) use crate::world::{LevelAccessor, LevelReader};
pub(super) use crate::worldgen::generator::vanilla::fuzzed_biome_at_block;
pub(super) use crate::worldgen::region::{WorldGenBulkSectionAccess, WorldGenRegion};

pub(super) const DECORATION_STEP_COUNT: usize = 11;

pub(super) use crate::block_state_provider::BlockStateProviderEvaluator;
