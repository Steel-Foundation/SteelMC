//! Typed worldgen feature registry data.
//!
//! These types mirror vanilla's configured feature, placed feature, placement
//! modifier, provider, predicate, and tree-shape data after build-time decoding.
//! Runtime data stores typed registry refs where the referenced vanilla entry is
//! known at build time.

use glam::IVec3;

use steel_utils::{
    Direction, Identifier, Rotation,
    value_providers::{
        FloatProvider, HeightProvider, IntProvider, UniformIntProvider, VerticalAnchor,
    },
};

use super::{ConfiguredFeatureEntryRef, PlacedFeatureEntryRef};
use crate::TagRef;
use crate::blocks::{Block, BlockRef};
use crate::fluid::FluidRef;

/// A configured feature reference, either a registry entry or an inline configured feature.
#[derive(Debug, Clone)]
pub enum ConfiguredFeatureRef {
    /// Registry-backed configured feature.
    Reference(ConfiguredFeatureEntryRef),
    /// Inline configured feature.
    Inline(Box<ConfiguredFeatureKind>),
}

/// A placed feature reference, either a registry entry or an inline placed feature.
#[derive(Debug, Clone)]
pub enum PlacedFeatureRef {
    /// Registry-backed placed feature.
    Reference(PlacedFeatureEntryRef),
    /// Inline placed feature.
    Inline(Box<PlacedFeatureData>),
}

/// A placed feature: configured feature plus ordered placement modifiers.
#[derive(Debug, Clone)]
pub struct PlacedFeatureData {
    /// Configured feature reference.
    pub feature: ConfiguredFeatureRef,
    /// Ordered placement modifier chain.
    pub placement: Vec<PlacementModifier>,
}

/// A configured feature kind with its typed configuration.
#[derive(Debug, Clone)]
#[expect(
    clippy::large_enum_variant,
    reason = "typed feature configs are registry data moved by reference; boxing individual variants would add noise before placement implementations use them"
)]
pub enum ConfiguredFeatureKind {
    Bamboo(BambooConfiguration),
    BasaltColumns(BasaltColumnsConfiguration),
    BasaltPillar,
    BlockBlob(BlockBlobConfiguration),
    BlockColumn(BlockColumnConfiguration),
    BlockPile(BlockPileConfiguration),
    BlueIce,
    BonusChest,
    ChorusPlant,
    CoralClaw {
        feature: PlacedFeatureRef,
    },
    CoralMushroom,
    CoralTree {
        feature: PlacedFeatureRef,
    },
    DeltaFeature(DeltaFeatureConfiguration),
    DesertWell,
    Disk(DiskConfiguration),
    DripstoneCluster(DripstoneClusterConfiguration),
    EndGateway(EndGatewayConfiguration),
    EndIsland,
    EndPlatform,
    EndPodium {
        active: bool,
    },
    EndSpike(EndSpikeConfiguration),
    FallenTree(FallenTreeConfiguration),
    Fossil(FossilConfiguration),
    FreezeTopLayer,
    Geode(GeodeConfiguration),
    GlowstoneBlob,
    HugeBrownMushroom(HugeMushroomConfiguration),
    HugeFungus(HugeFungusConfiguration),
    HugeRedMushroom(HugeMushroomConfiguration),
    Iceberg(BlockStateData),
    Kelp,
    Lake(LakeConfiguration),
    LargeDripstone(LargeDripstoneConfiguration),
    MonsterRoom,
    NoOp,
    MultifaceGrowth(MultifaceGrowthConfiguration),
    NetherForestVegetation(NetherForestVegetationConfiguration),
    NetherrackReplaceBlobs(NetherrackReplaceBlobsConfiguration),
    /// Places every placed feature in the set at the same origin.
    Overlay {
        features: Vec<PlacedFeatureRef>,
    },
    Ore(OreConfiguration),
    ProjectedRandomPatchySquare(ProjectedRandomPatchySquareConfiguration),
    PointedDripstone(PointedDripstoneConfiguration),
    RandomNeighborSpread(RandomNeighborSpreadConfiguration),
    RandomBooleanSelector(RandomBooleanSelectorConfiguration),
    RandomSelector(RandomSelectorConfiguration),
    RootSystem(RootSystemConfiguration),
    ScatteredOre(OreConfiguration),
    SculkPatch(SculkPatchConfiguration),
    SeaPickle(SeaPickleConfiguration),
    Seagrass(SeagrassConfiguration),
    Sequence(CompositeFeatureConfiguration),
    SimpleBlock(SimpleBlockConfiguration),
    SingleBlockPillar(SingleBlockPillarConfiguration),
    SteppedColumnCluster(SteppedColumnClusterConfiguration),
    SimpleRandomSelector(SimpleRandomSelectorConfiguration),
    Speleothem(SpeleothemConfiguration),
    SpeleothemCluster(SpeleothemClusterConfiguration),
    Spike(SpikeConfiguration),
    SpringFeature(SpringConfiguration),
    Template(TemplateFeatureConfiguration),
    Tree(TreeConfiguration),
    TwistingVines(TwistingVinesConfiguration),
    UnderwaterMagma(UnderwaterMagmaConfiguration),
    VegetationPatch(VegetationPatchConfiguration),
    Vines,
    VoidStartPlatform,
    WaterloggedVegetationPatch(VegetationPatchConfiguration),
    WeightedRandomSelector(WeightedRandomFeatureConfiguration),
    WeepingVines,
}

/// Block refs decoded from vanilla's single-or-list codec shape at build time.
#[derive(Debug, Clone)]
pub struct BlockRefList(pub Vec<BlockRef>);

/// Fluid refs decoded from vanilla's single-or-list codec shape at build time.
#[derive(Debug, Clone)]
pub struct FluidRefList(pub Vec<FluidRef>);

/// Block holder set decoded from vanilla's holder-set codec shape at build time.
#[derive(Debug, Clone)]
pub enum BlockHolderSet {
    Tag(TagRef<Block>),
    Entries(Vec<BlockRef>),
}

/// Block state data emitted by the feature generator without baking a state id.
#[derive(Debug, Clone)]
pub struct BlockStateData {
    /// Referenced block entry.
    pub block: BlockRef,
    /// Explicit state properties from the extracted feature config.
    pub properties: &'static [(&'static str, &'static str)],
}

/// Fluid state data emitted by the feature generator without runtime key lookup.
#[derive(Debug, Clone)]
pub struct FluidStateData {
    /// Referenced fluid entry.
    pub fluid: FluidRef,
    /// Explicit state properties from the extracted feature config.
    pub properties: &'static [(&'static str, &'static str)],
}

/// Block position offset.
pub type Offset = IVec3;

/// Block predicates used by placement modifiers and feature configs.
#[derive(Debug, Clone)]
pub enum BlockPredicate {
    True,
    AllOf {
        predicates: Vec<BlockPredicate>,
    },
    AnyOf {
        predicates: Vec<BlockPredicate>,
    },
    Not {
        predicate: Box<BlockPredicate>,
    },
    MatchingBlockTag {
        tag: TagRef<Block>,
        offset: Offset,
    },
    MatchingBlocks {
        blocks: BlockRefList,
        offset: Offset,
    },
    MatchingFluids {
        fluids: FluidRefList,
        offset: Offset,
    },
    Solid {
        offset: Offset,
    },
    WouldSurvive {
        state: BlockStateData,
        offset: Offset,
    },
    Replaceable {
        offset: Offset,
    },
    HasSturdyFace {
        direction: Direction,
        offset: Offset,
    },
    InsideWorldBounds {
        offset: Offset,
    },
    HeightRange {
        min_inclusive: VerticalAnchor,
        max_inclusive: VerticalAnchor,
    },
    VolumeMatch {
        min: Offset,
        max: Offset,
        matches: Box<BlockPredicate>,
    },
}

/// A registered `worldgen/block_state_provider` entry.
#[derive(Debug)]
pub struct BlockStateProvider {
    /// Registry key.
    pub key: Identifier,
    /// Typed provider data.
    pub kind: BlockStateProviderKind,
    /// Build-time-baked `BlockStateProvider.DIRECT_CODEC` encoding, for the registry sync packet.
    pub nbt: fn() -> simdnbt::owned::NbtCompound,
    /// Cached registry ID.
    pub id: std::sync::OnceLock<usize>,
}

/// Read-only reference to a registered [`BlockStateProvider`].
pub type BlockStateProviderRef = &'static BlockStateProvider;

/// Block-state provider used by features.
#[derive(Debug, Clone)]
pub enum BlockStateProviderKind {
    /// Registry-backed block-state provider.
    Reference(BlockStateProviderRef),
    Simple {
        state: BlockStateData,
    },
    Weighted {
        entries: Vec<WeightedBlockState>,
    },
    RotatedBlock {
        state: Box<BlockStateProviderKind>,
        direction: Option<Direction>,
    },
    RandomizedInt {
        property: String,
        source: Box<BlockStateProviderKind>,
        values: IntProvider,
    },
    RuleBased {
        fallback: Option<Box<BlockStateProviderKind>>,
        rules: Vec<RuleBasedStateProviderRule>,
    },
    Noise(NoiseProvider),
    NoiseThreshold(NoiseThresholdProvider),
    DualNoise(DualNoiseProvider),
    /// Copies the properties of the block being replaced onto the sourced state.
    CopyProperties {
        source: Box<BlockStateProviderKind>,
    },
    /// Picks a random block from a holder set (default state, no properties).
    RandomBlock {
        blocks: BlockHolderSet,
    },
}

/// Weighted block-state provider entry.
#[derive(Debug, Clone)]
pub struct WeightedBlockState {
    pub data: BlockStateData,
    pub weight: i32,
}

/// Rule-based provider rule.
#[derive(Debug, Clone)]
pub struct RuleBasedStateProviderRule {
    pub if_true: BlockPredicate,
    pub then: BlockStateProviderKind,
}

/// `NormalNoise.Parameters`, embedded in vanilla feature providers.
///
/// `normalize` is modeled as a plain bool (`enabled`/`disabled`, matching
/// vanilla's `Codec.BOOL` branch) — the deprecated `"legacy"` string form
/// never appears in extracted data.
#[derive(Debug, Clone)]
pub struct FeatureNoiseParameters {
    pub base_amplitude: f64,
    pub base_octave: i32,
    pub octave_count: i32,
    pub normalize: bool,
    pub amplitude_modifiers: Vec<f64>,
}

#[derive(Debug, Clone)]
pub struct NoiseProvider {
    pub noise: FeatureNoiseParameters,
    pub scale: f32,
    pub seed: i64,
    pub states: Vec<BlockStateData>,
}

#[derive(Debug, Clone)]
pub struct NoiseThresholdProvider {
    pub noise: FeatureNoiseParameters,
    pub scale: f32,
    pub seed: i64,
    pub threshold: f32,
    pub high_chance: f32,
    pub default_state: BlockStateData,
    pub low_states: Vec<BlockStateData>,
    pub high_states: Vec<BlockStateData>,
}

#[derive(Debug, Clone)]
pub struct DualNoiseProvider {
    pub noise: FeatureNoiseParameters,
    pub scale: f32,
    pub seed: i64,
    pub slow_noise: FeatureNoiseParameters,
    pub slow_scale: f32,
    pub states: Vec<BlockStateData>,
    pub variety: [i32; 2],
}

/// Feature placement modifiers.
#[derive(Debug, Clone)]
pub enum PlacementModifier {
    Biome,
    BlockPredicateFilter {
        predicate: BlockPredicate,
    },
    Count {
        count: IntProvider,
    },
    CountOnEveryLayer {
        count: IntProvider,
    },
    EnvironmentScan {
        direction_of_search: Direction,
        target_condition: BlockPredicate,
        allowed_search_condition: Option<BlockPredicate>,
        max_steps: i32,
    },
    FixedPlacement {
        positions: Vec<Offset>,
    },
    HeightRange {
        height: HeightProvider,
    },
    Heightmap {
        heightmap: FeatureHeightmap,
    },
    InSquare,
    Offset {
        x: IntProvider,
        y: IntProvider,
        z: IntProvider,
    },
    RandomlySelected {
        placements: Vec<PlacementModifier>,
    },
    RandomChance {
        chance: f32,
    },
    Cuboid {
        xz_size: IntProvider,
        y_size: IntProvider,
        include_edges: bool,
        include_interior: bool,
    },
    NoiseBasedCount {
        noise_to_count_ratio: i32,
        noise_factor: f64,
        noise_offset: f64,
    },
    NoiseThresholdCount {
        noise_level: f64,
        below_noise: i32,
        above_noise: i32,
    },
    RandomOffset {
        xz_spread: IntProvider,
        y_spread: IntProvider,
    },
    RarityFilter {
        chance: i32,
    },
    SurfaceRelativeThresholdFilter {
        heightmap: FeatureHeightmap,
        min_inclusive: Option<i32>,
        max_inclusive: Option<i32>,
    },
    SurfaceWaterDepthFilter {
        max_water_depth: i32,
    },
}

/// Heightmap names used by placed feature modifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeatureHeightmap {
    WorldSurface,
    MotionBlocking,
    MotionBlockingNoLeaves,
    OceanFloor,
    WorldSurfaceWg,
    OceanFloorWg,
}

#[derive(Debug, Clone)]
pub struct BambooConfiguration {
    pub probability: f32,
}

#[derive(Debug, Clone)]
pub struct BasaltColumnsConfiguration {
    pub height: IntProvider,
    pub reach: IntProvider,
}

#[derive(Debug, Clone)]
pub struct BlockBlobConfiguration {
    pub state: BlockStateData,
    pub can_place_on: BlockPredicate,
}

#[derive(Debug, Clone)]
pub struct BlockColumnConfiguration {
    pub direction: Direction,
    pub allowed_placement: BlockPredicate,
    pub layers: Vec<BlockColumnLayer>,
    pub prioritize_tip: bool,
}

#[derive(Debug, Clone)]
pub struct BlockColumnLayer {
    pub height: IntProvider,
    pub provider: BlockStateProviderKind,
}

#[derive(Debug, Clone)]
pub struct BlockPileConfiguration {
    pub state_provider: BlockStateProviderKind,
}

#[derive(Debug, Clone)]
pub struct DeltaFeatureConfiguration {
    pub contents: BlockStateData,
    pub rim: BlockStateData,
    pub size: IntProvider,
    pub rim_size: IntProvider,
}

#[derive(Debug, Clone)]
pub struct DiskConfiguration {
    pub state_provider: BlockStateProviderKind,
    pub target: BlockPredicate,
    pub radius: IntProvider,
    pub half_height: i32,
}

/// `ProjectedRandomPatchySquare` — projects a random square patch of blocks
/// downward until `project_through` stops matching.
#[derive(Debug, Clone)]
pub struct ProjectedRandomPatchySquareConfiguration {
    pub block: BlockStateProviderKind,
    pub project_through: BlockPredicate,
    pub size: IntProvider,
    pub max_projection_height: i32,
}

/// `RandomNeighborSpreadFeature` — spreads a block outward from the origin
/// wherever exactly one accepted-neighbor block is adjacent.
#[derive(Debug, Clone)]
pub struct RandomNeighborSpreadConfiguration {
    pub block: BlockStateProviderKind,
    pub accepted_neighbors: BlockHolderSet,
    pub can_replace: BlockPredicate,
    pub attempts: IntProvider,
    pub xz_offset: IntProvider,
    pub y_offset: IntProvider,
}

/// `SingleBlockPillarFeature` — grows a pillar of one block, optionally
/// capped with another placed feature.
#[derive(Debug, Clone)]
pub struct SingleBlockPillarConfiguration {
    pub block: BlockStateProviderKind,
    pub can_replace: BlockPredicate,
    pub direction: Direction,
    pub chance_to_continue: f32,
    pub cap_feature: Option<PlacedFeatureRef>,
}

/// `SteppedColumnClusterFeature` — places a cluster of block columns of
/// varying height/reach (basalt pillars, dripstone-adjacent clusters).
#[derive(Debug, Clone)]
pub struct SteppedColumnClusterConfiguration {
    pub block: BlockStateProviderKind,
    pub continue_through: BlockPredicate,
    pub can_replace: BlockPredicate,
    pub cannot_place_on: BlockHolderSet,
    pub cluster_reach: IntProvider,
    pub column_count: IntProvider,
    pub column_reach: IntProvider,
    pub height: IntProvider,
}

#[derive(Debug, Clone)]
pub struct DripstoneClusterConfiguration {
    pub floor_to_ceiling_search_range: i32,
    pub height: IntProvider,
    pub radius: IntProvider,
    pub max_stalagmite_stalactite_height_diff: i32,
    pub height_deviation: i32,
    pub dripstone_block_layer_thickness: IntProvider,
    pub density: FloatProvider,
    pub wetness: FloatProvider,
    pub chance_of_dripstone_column_at_max_distance_from_center: f32,
    pub max_distance_from_center_affecting_height_bias: i32,
    pub max_distance_from_edge_affecting_chance_of_dripstone_column: i32,
}

#[derive(Debug, Clone)]
pub struct SpeleothemClusterConfiguration {
    pub base_block: BlockStateData,
    pub pointed_block: BlockStateData,
    pub replaceable_blocks: BlockHolderSet,
    pub floor_to_ceiling_search_range: i32,
    pub height: IntProvider,
    pub radius: IntProvider,
    pub max_stalagmite_stalactite_height_diff: i32,
    pub height_deviation: i32,
    pub speleothem_block_layer_thickness: IntProvider,
    pub density: FloatProvider,
    pub wetness: FloatProvider,
    pub chance_of_speleothem_at_max_distance_from_center: f32,
    pub max_distance_from_edge_affecting_chance_of_speleothem: i32,
    pub max_distance_from_center_affecting_height_bias: i32,
}

#[derive(Debug, Clone)]
pub struct SpeleothemConfiguration {
    pub base_block: BlockStateData,
    pub pointed_block: BlockStateData,
    pub replaceable_blocks: BlockHolderSet,
    pub chance_of_taller_generation: f32,
    pub chance_of_directional_spread: f32,
    pub chance_of_spread_radius2: f32,
    pub chance_of_spread_radius3: f32,
}

#[derive(Debug, Clone)]
pub struct EndGatewayConfiguration {
    pub exit: Option<Offset>,
    pub exact: bool,
}

#[derive(Debug, Clone)]
pub struct EndSpikeConfiguration {
    pub spikes: Vec<EndSpike>,
    pub crystal_invulnerable: bool,
    pub crystal_beam_target: Option<Offset>,
}

#[derive(Debug, Clone)]
pub struct EndSpike {
    pub center_x: i32,
    pub center_z: i32,
    pub radius: i32,
    pub height: i32,
    pub guarded: bool,
}

#[derive(Debug, Clone)]
pub struct FallenTreeConfiguration {
    pub trunk_provider: BlockStateProviderKind,
    pub log_length: IntProvider,
    pub stump_decorators: Vec<TreeDecorator>,
    pub log_decorators: Vec<TreeDecorator>,
}

#[derive(Debug, Clone)]
pub struct FossilConfiguration {
    pub fossil_structures: Vec<Identifier>,
    pub overlay_structures: Vec<Identifier>,
    pub fossil_processors: Identifier,
    pub overlay_processors: Identifier,
    pub max_empty_corners_allowed: i32,
}

#[derive(Debug, Clone)]
pub struct GeodeConfiguration {
    pub blocks: GeodeBlockSettings,
    pub layers: GeodeLayerSettings,
    pub crack: GeodeCrackSettings,
    pub use_potential_placements_chance: f64,
    pub use_alternate_layer0_chance: f64,
    pub placements_require_layer0_alternate: bool,
    pub outer_wall_distance: IntProvider,
    pub distribution_points: IntProvider,
    pub point_offset: IntProvider,
    pub min_gen_offset: i32,
    pub max_gen_offset: i32,
    pub invalid_blocks_threshold: i32,
    pub noise_multiplier: f64,
}

#[derive(Debug, Clone)]
pub struct GeodeBlockSettings {
    pub filling_provider: BlockStateProviderKind,
    pub inner_layer_provider: BlockStateProviderKind,
    pub alternate_inner_layer_provider: BlockStateProviderKind,
    pub middle_layer_provider: BlockStateProviderKind,
    pub outer_layer_provider: BlockStateProviderKind,
    pub inner_placements: Vec<BlockStateData>,
    pub cannot_replace: TagRef<Block>,
    pub invalid_blocks: TagRef<Block>,
}

#[derive(Debug, Clone)]
pub struct GeodeLayerSettings {
    pub filling: f64,
    pub inner_layer: f64,
    pub middle_layer: f64,
    pub outer_layer: f64,
}

#[derive(Debug, Clone)]
pub struct GeodeCrackSettings {
    pub generate_crack_chance: f64,
    pub base_crack_size: f64,
    pub crack_point_offset: i32,
}

#[derive(Debug, Clone)]
pub struct HugeMushroomConfiguration {
    pub cap_provider: BlockStateProviderKind,
    pub stem_provider: BlockStateProviderKind,
    pub foliage_radius: i32,
    pub can_place_on: BlockPredicate,
}

#[derive(Debug, Clone)]
pub struct HugeFungusConfiguration {
    pub valid_base_block: BlockStateData,
    pub stem_state: BlockStateData,
    pub hat_state: BlockStateData,
    pub decor_state: BlockStateData,
    pub replaceable_blocks: BlockPredicate,
    pub planted: bool,
}

#[derive(Debug, Clone)]
pub struct LakeConfiguration {
    pub fluid: BlockStateProviderKind,
    pub barrier: BlockStateProviderKind,
    pub can_place_feature: BlockPredicate,
    pub can_replace_with_air_or_fluid: BlockPredicate,
    pub can_replace_with_barrier: BlockPredicate,
}

#[derive(Debug, Clone)]
pub struct LargeDripstoneConfiguration {
    pub replaceable_blocks: BlockHolderSet,
    pub floor_to_ceiling_search_range: i32,
    pub column_radius: IntProvider,
    pub height_scale: FloatProvider,
    pub max_column_radius_to_cave_height_ratio: f32,
    pub stalactite_bluntness: FloatProvider,
    pub stalagmite_bluntness: FloatProvider,
    pub wind_speed: FloatProvider,
    pub min_radius_for_wind: i32,
    pub min_bluntness_for_wind: f32,
}

#[derive(Debug, Clone)]
pub struct MultifaceGrowthConfiguration {
    pub block: BlockRef,
    pub search_range: i32,
    pub can_place_on_floor: bool,
    pub can_place_on_ceiling: bool,
    pub can_place_on_wall: bool,
    pub chance_of_spreading: f32,
    pub can_be_placed_on: Vec<BlockRef>,
}

#[derive(Debug, Clone)]
pub struct NetherForestVegetationConfiguration {
    pub state_provider: BlockStateProviderKind,
    pub spread_width: i32,
    pub spread_height: i32,
}

#[derive(Debug, Clone)]
pub struct NetherrackReplaceBlobsConfiguration {
    pub target: BlockStateData,
    pub state: BlockStateData,
    pub radius: IntProvider,
}

#[derive(Debug, Clone)]
pub struct OreConfiguration {
    pub targets: Vec<OreTarget>,
    pub size: i32,
    pub discard_chance_on_air_exposure: f32,
}

#[derive(Debug, Clone)]
pub struct OreTarget {
    /// Vanilla's shared `RuleTest` type (`net.minecraft.world.level.levelgen.structure.templatesystem.RuleTest`)
    /// — the same predicate tree used by structure processors' `input_predicate`/`location_predicate`.
    pub target: crate::structure::processor::data::StructureRuleTestData,
    pub state: BlockStateData,
}

#[derive(Debug, Clone)]
pub struct PointedDripstoneConfiguration {
    pub chance_of_taller_dripstone: f32,
    pub chance_of_directional_spread: f32,
    pub chance_of_spread_radius2: f32,
    pub chance_of_spread_radius3: f32,
}

#[derive(Debug, Clone)]
pub struct RandomBooleanSelectorConfiguration {
    pub feature_true: PlacedFeatureRef,
    pub feature_false: PlacedFeatureRef,
}

#[derive(Debug, Clone)]
pub struct RandomSelectorConfiguration {
    pub features: Vec<WeightedPlacedFeature>,
    pub default: PlacedFeatureRef,
}

#[derive(Debug, Clone)]
pub struct WeightedPlacedFeature {
    pub chance: f32,
    pub feature: PlacedFeatureRef,
}

#[derive(Debug, Clone)]
pub struct WeightedRandomFeatureConfiguration {
    pub features: Vec<WeightedRandomPlacedFeature>,
}

#[derive(Debug, Clone)]
pub struct WeightedRandomPlacedFeature {
    pub data: PlacedFeatureRef,
    pub weight: u32,
}

#[derive(Debug, Clone)]
pub struct SimpleRandomSelectorConfiguration {
    pub features: Vec<PlacedFeatureRef>,
}

#[derive(Debug, Clone)]
pub struct CompositeFeatureConfiguration {
    pub features: Vec<PlacedFeatureRef>,
}

#[derive(Debug, Clone)]
pub struct RootSystemConfiguration {
    pub feature: PlacedFeatureRef,
    pub required_vertical_space_for_tree: i32,
    pub level_test_distance: i32,
    pub max_level_deviation: i32,
    pub root_radius: i32,
    pub root_placement_attempts: i32,
    pub root_column_max_height: i32,
    pub hanging_root_radius: i32,
    pub hanging_roots_vertical_span: i32,
    pub hanging_root_placement_attempts: i32,
    pub allowed_vertical_water_for_tree: i32,
    pub root_state_provider: BlockStateProviderKind,
    pub hanging_root_state_provider: BlockStateProviderKind,
    pub root_replaceable: BlockHolderSet,
    pub allowed_tree_position: BlockPredicate,
}

#[derive(Debug, Clone)]
pub struct SculkPatchConfiguration {
    pub charge_count: i32,
    pub amount_per_charge: i32,
    pub spread_attempts: i32,
    pub growth_rounds: i32,
    pub spread_rounds: i32,
}

#[derive(Debug, Clone)]
pub struct SeaPickleConfiguration {
    pub count: IntProvider,
}

#[derive(Debug, Clone)]
pub struct SeagrassConfiguration {
    pub probability: f32,
}

#[derive(Debug, Clone)]
pub struct SimpleBlockConfiguration {
    pub to_place: BlockStateProviderKind,
    pub schedule_tick: bool,
}

#[derive(Debug, Clone)]
pub struct SpikeConfiguration {
    pub state: BlockStateData,
    pub can_place_on: BlockPredicate,
    pub can_replace: BlockPredicate,
}

#[derive(Debug, Clone)]
pub struct SpringConfiguration {
    pub state: FluidStateData,
    pub requires_block_below: bool,
    pub rock_count: i32,
    pub hole_count: i32,
    pub valid_blocks: BlockHolderSet,
}

#[derive(Debug, Clone)]
pub struct TemplateFeatureConfiguration {
    pub templates: Vec<WeightedTemplateEntry>,
    /// Structure processors applied after placing the template. Only the
    /// inline (`{"processors": [...]}`) shape appears in extracted data —
    /// a bare registry-reference string isn't modeled yet.
    pub processors: Option<crate::structure::processor::data::StructureProcessorListData>,
}

#[derive(Debug, Clone)]
pub struct WeightedTemplateEntry {
    pub data: TemplateEntry,
    pub weight: u32,
}

#[derive(Debug, Clone)]
pub struct TemplateEntry {
    pub id: Identifier,
    pub rotations: Vec<Rotation>,
}

#[derive(Debug, Clone)]
pub struct TreeConfiguration {
    pub trunk_provider: BlockStateProviderKind,
    pub below_trunk_provider: BlockStateProviderKind,
    pub foliage_provider: BlockStateProviderKind,
    pub trunk_placer: TrunkPlacer,
    pub foliage_placer: FoliagePlacer,
    pub minimum_size: FeatureSize,
    pub decorators: Vec<TreeDecorator>,
    pub root_placer: Option<RootPlacer>,
    pub ignore_vines: bool,
}

#[derive(Debug, Clone)]
pub enum TrunkPlacer {
    Straight(TrunkPlacerBase),
    Giant(TrunkPlacerBase),
    Fancy(TrunkPlacerBase),
    Forking(TrunkPlacerBase),
    DarkOak(TrunkPlacerBase),
    MegaJungle(TrunkPlacerBase),
    Bending(BendingTrunkPlacer),
    UpwardsBranching(UpwardsBranchingTrunkPlacer),
    Cherry(CherryTrunkPlacer),
    Poplar(PoplarTrunkPlacer),
}

impl TrunkPlacer {
    /// The trunk height before the random `height_rand_a`/`height_rand_b` additions.
    #[must_use]
    pub const fn base_height(&self) -> i32 {
        match self {
            Self::Straight(placer)
            | Self::Giant(placer)
            | Self::Fancy(placer)
            | Self::Forking(placer)
            | Self::DarkOak(placer)
            | Self::MegaJungle(placer) => placer.base_height,
            Self::Bending(placer) => placer.base_height,
            Self::UpwardsBranching(placer) => placer.base_height,
            Self::Cherry(placer) => placer.base_height,
            Self::Poplar(placer) => placer.base_height,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PoplarTrunkPlacer {
    pub base_height: i32,
    pub height_rand_a: i32,
    pub height_rand_b: i32,
    pub trunk_height_above_branches: IntProvider,
    pub branch_amount: IntProvider,
}

#[derive(Debug, Clone)]
pub struct TrunkPlacerBase {
    pub base_height: i32,
    pub height_rand_a: i32,
    pub height_rand_b: i32,
}

#[derive(Debug, Clone)]
pub struct BendingTrunkPlacer {
    pub base_height: i32,
    pub height_rand_a: i32,
    pub height_rand_b: i32,
    pub min_height_for_leaves: i32,
    pub bend_length: IntProvider,
}

#[derive(Debug, Clone)]
pub struct UpwardsBranchingTrunkPlacer {
    pub base_height: i32,
    pub height_rand_a: i32,
    pub height_rand_b: i32,
    pub extra_branch_steps: IntProvider,
    pub extra_branch_length: IntProvider,
    pub place_branch_per_log_probability: f32,
    pub can_grow_through: TagRef<Block>,
}

#[derive(Debug, Clone)]
pub struct CherryTrunkPlacer {
    pub base_height: i32,
    pub height_rand_a: i32,
    pub height_rand_b: i32,
    pub branch_count: IntProvider,
    pub branch_horizontal_length: IntProvider,
    pub branch_start_offset_from_top: UniformIntProvider,
    pub branch_end_offset_from_top: IntProvider,
}

#[derive(Debug, Clone)]
pub enum FoliagePlacer {
    Blob(BlobFoliagePlacer),
    Spruce(SpruceFoliagePlacer),
    Pine(PineFoliagePlacer),
    Acacia(FoliagePlacerBase),
    Bush(BlobFoliagePlacer),
    Fancy(BlobFoliagePlacer),
    Jungle(BlobFoliagePlacer),
    MegaPine(MegaPineFoliagePlacer),
    DarkOak(FoliagePlacerBase),
    RandomSpread(RandomSpreadFoliagePlacer),
    Cherry(CherryFoliagePlacer),
    Poplar(PoplarFoliagePlacer),
}

#[derive(Debug, Clone)]
pub struct PoplarFoliagePlacer {
    pub radius: IntProvider,
    pub offset: IntProvider,
    pub height: IntProvider,
    pub side_hole_chance: f32,
}

#[derive(Debug, Clone)]
pub struct FoliagePlacerBase {
    pub radius: IntProvider,
    pub offset: IntProvider,
}

#[derive(Debug, Clone)]
pub struct BlobFoliagePlacer {
    pub radius: IntProvider,
    pub offset: IntProvider,
    pub height: IntProvider,
}

#[derive(Debug, Clone)]
pub struct SpruceFoliagePlacer {
    pub radius: IntProvider,
    pub offset: IntProvider,
    pub trunk_height: IntProvider,
}

#[derive(Debug, Clone)]
pub struct PineFoliagePlacer {
    pub radius: IntProvider,
    pub offset: IntProvider,
    pub height: IntProvider,
}

#[derive(Debug, Clone)]
pub struct MegaPineFoliagePlacer {
    pub radius: IntProvider,
    pub offset: IntProvider,
    pub crown_height: IntProvider,
}

#[derive(Debug, Clone)]
pub struct RandomSpreadFoliagePlacer {
    pub radius: IntProvider,
    pub offset: IntProvider,
    pub foliage_height: i32,
    pub leaf_placement_attempts: i32,
}

#[derive(Debug, Clone)]
pub struct CherryFoliagePlacer {
    pub radius: IntProvider,
    pub offset: IntProvider,
    pub height: IntProvider,
    pub wide_bottom_layer_hole_chance: f32,
    pub corner_hole_chance: f32,
    pub hanging_leaves_chance: f32,
    pub hanging_leaves_extension_chance: f32,
}

#[derive(Debug, Clone)]
pub enum FeatureSize {
    TwoLayers(TwoLayersFeatureSize),
    ThreeLayers(ThreeLayersFeatureSize),
}

#[derive(Debug, Clone)]
pub struct TwoLayersFeatureSize {
    pub limit: i32,
    pub lower_size: i32,
    pub upper_size: i32,
    pub min_clipped_height: Option<i32>,
}

#[derive(Debug, Clone)]
pub struct ThreeLayersFeatureSize {
    pub limit: i32,
    pub lower_size: i32,
    pub middle_size: i32,
    pub upper_limit: i32,
    pub upper_size: i32,
    pub min_clipped_height: Option<i32>,
}

#[derive(Debug, Clone)]
pub enum RootPlacer {
    Mangrove(MangroveRootPlacer),
}

#[derive(Debug, Clone)]
pub struct MangroveRootPlacer {
    pub trunk_offset_y: IntProvider,
    pub root_provider: BlockStateProviderKind,
    pub above_root_placement: AboveRootPlacement,
    pub mangrove_root_placement: MangroveRootPlacement,
}

#[derive(Debug, Clone)]
pub struct AboveRootPlacement {
    pub above_root_provider: BlockStateProviderKind,
    pub above_root_placement_chance: f32,
}

#[derive(Debug, Clone)]
pub struct MangroveRootPlacement {
    pub can_grow_through: TagRef<Block>,
    pub muddy_roots_in: Vec<Identifier>,
    pub muddy_roots_provider: BlockStateProviderKind,
    pub max_root_width: i32,
    pub max_root_length: i32,
    pub random_skew_chance: f32,
}

#[derive(Debug, Clone)]
pub enum TreeDecorator {
    AlterGround {
        provider: BlockStateProviderKind,
    },
    Beehive {
        probability: f32,
    },
    Cocoa {
        probability: f32,
    },
    CreakingHeart {
        probability: f32,
    },
    LeaveVine {
        probability: f32,
    },
    TrunkVine,
    AttachedToLeaves(AttachedToLeavesDecorator),
    AttachedToLogs(AttachedToLogsDecorator),
    PlaceOnGround(PlaceOnGroundDecorator),
    PaleMoss {
        leaves_probability: f32,
        trunk_probability: f32,
        ground_probability: f32,
    },
    ShelfMushroom {
        probability: f32,
    },
}

#[derive(Debug, Clone)]
pub struct AttachedToLeavesDecorator {
    pub probability: f32,
    pub exclusion_radius_xz: i32,
    pub exclusion_radius_y: i32,
    pub required_empty_blocks: i32,
    pub block_provider: BlockStateProviderKind,
    pub directions: Vec<Direction>,
}

#[derive(Debug, Clone)]
pub struct AttachedToLogsDecorator {
    pub probability: f32,
    pub block_provider: BlockStateProviderKind,
    pub directions: Vec<Direction>,
}

#[derive(Debug, Clone)]
pub struct PlaceOnGroundDecorator {
    pub block_state_provider: BlockStateProviderKind,
    pub tries: i32,
    pub radius: i32,
    pub height: i32,
}

#[derive(Debug, Clone)]
pub struct TwistingVinesConfiguration {
    pub spread_width: i32,
    pub spread_height: i32,
    pub max_height: i32,
}

#[derive(Debug, Clone)]
pub struct UnderwaterMagmaConfiguration {
    pub floor_search_range: i32,
    pub placement_radius_around_floor: i32,
    pub placement_probability_per_valid_position: f32,
}

#[derive(Debug, Clone)]
pub struct VegetationPatchConfiguration {
    pub replaceable: TagRef<Block>,
    pub ground_state: BlockStateProviderKind,
    pub vegetation_feature: PlacedFeatureRef,
    pub surface: VerticalSurface,
    pub depth: IntProvider,
    pub extra_bottom_block_chance: f32,
    pub vertical_range: i32,
    pub vegetation_chance: f32,
    pub xz_radius: IntProvider,
    pub extra_edge_column_chance: f32,
}

/// Vertical surface used by vegetation patches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerticalSurface {
    Floor,
    Ceiling,
}
