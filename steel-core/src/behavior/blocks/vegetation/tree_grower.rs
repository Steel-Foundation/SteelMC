use std::sync::{Arc, LazyLock};

use rand::{Rng, RngExt};

use steel_registry::blocks::block_state_ext::BlockStateExt;
use steel_registry::feature::{ConfiguredFeature, ConfiguredFeatureKind};
use steel_registry::vanilla_block_tags::BlockTag;
use steel_registry::{REGISTRY, vanilla_configured_features};
use steel_utils::random::weighted_random::{get_total_weight, get_weighted_item};
use steel_utils::random::worldgen_random::WorldgenRandom;
use steel_utils::types::UpdateFlags;
use steel_utils::{BlockPos, BlockStateId};
use steel_worldgen::biomes::obfuscate_biome_seed;

use crate::fluid::state::{fluid_state_to_block, get_fluid_state};
use crate::world::{LevelReader, World};
use crate::worldgen::feature::{FeatureDecorationRunner, no_nested_features};

type FeatureRef = &'static LazyLock<ConfiguredFeature>;

/// Vanilla flags `818` used when removing a sapling before placing its tree.
const REMOVE_SAPLING_FLAGS: UpdateFlags = UpdateFlags::UPDATE_CLIENTS
    .union(UpdateFlags::UPDATE_KNOWN_SHAPE)
    .union(UpdateFlags::UPDATE_SUPPRESS_DROPS)
    .union(UpdateFlags::UPDATE_SKIP_BLOCK_ENTITY_SIDEEFFECTS)
    .union(UpdateFlags::UPDATE_SKIP_ON_PLACE);

/// A vanilla `WeightedList` of tree features: each entry is picked with probability
/// `weight / total weight`. Empty means the grower has no tree of that kind.
type WeightedFeatures = &'static [(FeatureRef, i32)];

/// The tree features a [`TreeGrower`] can grow; one row of vanilla's `TreeGrower` constants.
struct TreeGrowerData {
    /// The regular tree.
    trees: WeightedFeatures,
    /// Grown from a 2x2 square of saplings.
    mega_trees: WeightedFeatures,
    /// Bee-nest variants, used instead of `trees` when flowers are nearby.
    flower_trees: WeightedFeatures,
    /// Source of the minimum height for the bonemeal build-height check.
    shortest_tree_type: Option<FeatureRef>,
}

static OAK: TreeGrowerData = TreeGrowerData {
    trees: &[
        (&vanilla_configured_features::OAK, 9),
        (&vanilla_configured_features::FANCY_OAK, 1),
    ],
    mega_trees: &[],
    flower_trees: &[
        (&vanilla_configured_features::OAK_BEES_005, 9),
        (&vanilla_configured_features::FANCY_OAK_BEES_005, 1),
    ],
    shortest_tree_type: Some(&vanilla_configured_features::OAK),
};

static SPRUCE: TreeGrowerData = TreeGrowerData {
    trees: &[(&vanilla_configured_features::SPRUCE, 1)],
    mega_trees: &[
        (&vanilla_configured_features::MEGA_SPRUCE, 1),
        (&vanilla_configured_features::MEGA_PINE, 1),
    ],
    flower_trees: &[],
    shortest_tree_type: Some(&vanilla_configured_features::SPRUCE),
};

static MANGROVE: TreeGrowerData = TreeGrowerData {
    trees: &[
        (&vanilla_configured_features::MANGROVE, 15),
        (&vanilla_configured_features::TALL_MANGROVE, 85),
    ],
    mega_trees: &[],
    flower_trees: &[],
    shortest_tree_type: Some(&vanilla_configured_features::MANGROVE),
};

static AZALEA: TreeGrowerData = TreeGrowerData {
    trees: &[(&vanilla_configured_features::AZALEA_TREE, 1)],
    mega_trees: &[],
    flower_trees: &[],
    shortest_tree_type: Some(&vanilla_configured_features::AZALEA_TREE),
};

static BIRCH: TreeGrowerData = TreeGrowerData {
    trees: &[(&vanilla_configured_features::BIRCH, 1)],
    mega_trees: &[],
    flower_trees: &[(&vanilla_configured_features::BIRCH_BEES_005, 1)],
    shortest_tree_type: Some(&vanilla_configured_features::BIRCH),
};

static JUNGLE: TreeGrowerData = TreeGrowerData {
    trees: &[(&vanilla_configured_features::JUNGLE_TREE_NO_VINE, 1)],
    mega_trees: &[(&vanilla_configured_features::MEGA_JUNGLE_TREE, 1)],
    flower_trees: &[],
    shortest_tree_type: Some(&vanilla_configured_features::JUNGLE_TREE_NO_VINE),
};

static ACACIA: TreeGrowerData = TreeGrowerData {
    trees: &[(&vanilla_configured_features::ACACIA, 1)],
    mega_trees: &[],
    flower_trees: &[],
    shortest_tree_type: Some(&vanilla_configured_features::ACACIA),
};

static CHERRY: TreeGrowerData = TreeGrowerData {
    trees: &[(&vanilla_configured_features::CHERRY, 1)],
    mega_trees: &[],
    flower_trees: &[(&vanilla_configured_features::CHERRY_BEES_005, 1)],
    shortest_tree_type: Some(&vanilla_configured_features::CHERRY),
};

static DARK_OAK: TreeGrowerData = TreeGrowerData {
    trees: &[],
    mega_trees: &[(&vanilla_configured_features::DARK_OAK, 1)],
    flower_trees: &[],
    shortest_tree_type: None,
};

static PALE_OAK: TreeGrowerData = TreeGrowerData {
    trees: &[],
    mega_trees: &[(&vanilla_configured_features::PALE_OAK_BONEMEAL, 1)],
    flower_trees: &[],
    shortest_tree_type: None,
};

static POPLAR: TreeGrowerData = TreeGrowerData {
    trees: &[
        (&vanilla_configured_features::RED_POPLAR, 1),
        (&vanilla_configured_features::ORANGE_POPLAR, 1),
        (&vanilla_configured_features::YELLOW_POPLAR, 1),
    ],
    mega_trees: &[],
    flower_trees: &[],
    shortest_tree_type: Some(&vanilla_configured_features::RED_POPLAR),
};

/// Which trees a sapling or propagule grows into; vanilla `TreeGrower`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TreeGrower {
    /// Oak or fancy oak, with bee nest variants near flowers.
    Oak,
    /// Spruce, or mega spruce/pine from a 2x2.
    Spruce,
    /// Birch, with a bee nest variant near flowers.
    Birch,
    /// Jungle tree, or mega jungle tree from a 2x2.
    Jungle,
    /// Acacia.
    Acacia,
    /// Cherry, with a bee nest variant near flowers.
    Cherry,
    /// Dark oak; only grows from a 2x2.
    DarkOak,
    /// Pale oak; only grows from a 2x2.
    PaleOak,
    /// Mangrove or tall mangrove, grown from a propagule.
    Mangrove,
    /// Azalea tree, grown from an azalea bush.
    Azalea,
    /// Red, orange or yellow poplar.
    Poplar,
}

impl TreeGrower {
    fn data(self) -> &'static TreeGrowerData {
        match self {
            Self::Oak => &OAK,
            Self::Spruce => &SPRUCE,
            Self::Birch => &BIRCH,
            Self::Jungle => &JUNGLE,
            Self::Acacia => &ACACIA,
            Self::Cherry => &CHERRY,
            Self::DarkOak => &DARK_OAK,
            Self::PaleOak => &PALE_OAK,
            Self::Mangrove => &MANGROVE,
            Self::Azalea => &AZALEA,
            Self::Poplar => &POPLAR,
        }
    }

    /// Base trunk height of the regular tree, or `None` for growers without one
    /// (dark oak and pale oak only grow mega trees).
    #[must_use]
    pub fn minimum_height(self) -> Option<i32> {
        let ConfiguredFeatureKind::Tree(config) = &self.data().shortest_tree_type?.kind else {
            return None;
        };
        Some(config.trunk_placer.base_height())
    }

    /// Grows the sapling at `pos` into a tree, trying a mega tree first if it is in a 2x2.
    /// Returns whether a tree was placed; on failure the sapling is restored.
    pub fn grow_tree(
        self,
        world: &Arc<World>,
        pos: BlockPos,
        state: BlockStateId,
        rng: &mut dyn Rng,
    ) -> bool {
        if let Some(placed) = self.try_grow_mega_tree(world, pos, state, rng) {
            return placed;
        }

        let has_flowers = Self::has_flowers(world, pos);
        let Some(feature) = self.configured_feature(rng, has_flowers) else {
            return false;
        };

        let ConfiguredFeatureKind::Tree(config) = &feature.kind else {
            return false;
        };

        let empty_block = fluid_state_to_block(get_fluid_state(world, pos));
        world.set_block(pos, empty_block, REMOVE_SAPLING_FLAGS);
        let mut level = Arc::clone(world);
        let mut worldgen_random = WorldgenRandom::from_seed(rng.random());
        if FeatureDecorationRunner::place_tree_feature(
            &mut level,
            &REGISTRY,
            &mut worldgen_random,
            config,
            pos,
            obfuscate_biome_seed(world.seed()),
            no_nested_features,
        ) {
            return true;
        }
        world.set_block(pos, state, UpdateFlags::UPDATE_NONE);
        false
    }

    fn try_grow_mega_tree(
        self,
        world: &Arc<World>,
        pos: BlockPos,
        state: BlockStateId,
        rng: &mut dyn Rng,
    ) -> Option<bool> {
        let mega_feature = self.configured_mega_feature(rng)?;

        let ConfiguredFeatureKind::Tree(config) = &mega_feature.kind else {
            return None;
        };

        let saplings = Self::find_two_by_two_saplings(world, pos, state)?;

        for (p, _) in saplings {
            world.set_block(
                p,
                fluid_state_to_block(get_fluid_state(world, p)),
                REMOVE_SAPLING_FLAGS,
            );
        }

        let mut worldgen_random = WorldgenRandom::from_seed(rng.random());
        let mut level = Arc::clone(world);
        if FeatureDecorationRunner::place_tree_feature(
            &mut level,
            &REGISTRY,
            &mut worldgen_random,
            config,
            pos.offset(saplings[0].0.x(), 0, saplings[0].0.z()),
            obfuscate_biome_seed(world.seed()),
            no_nested_features,
        ) {
            return Some(true);
        }

        for (p, s) in saplings {
            world.set_block(p, s, UpdateFlags::UPDATE_NONE);
        }

        Some(false)
    }

    fn configured_feature(
        self,
        rng: &mut dyn Rng,
        has_flowers: bool,
    ) -> Option<&'static LazyLock<ConfiguredFeature>> {
        let data = self.data();

        if has_flowers && let Some(feature) = Self::pick(data.flower_trees, rng) {
            return Some(feature);
        }

        Self::pick(data.trees, rng)
    }

    fn configured_mega_feature(
        self,
        rng: &mut dyn Rng,
    ) -> Option<&'static LazyLock<ConfiguredFeature>> {
        Self::pick(self.data().mega_trees, rng)
    }

    fn find_two_by_two_saplings(
        world: &dyn LevelReader,
        pos: BlockPos,
        state: BlockStateId,
    ) -> Option<[(BlockPos, BlockStateId); 4]> {
        let block = state.get_block();
        for dx in [0, -1] {
            for dz in [0, -1] {
                let saplings = [
                    pos.offset(dx, 0, dz),
                    pos.offset(dx + 1, 0, dz),
                    pos.offset(dx, 0, dz + 1),
                    pos.offset(dx + 1, 0, dz + 1),
                ]
                .map(|p| (p, world.get_block_state(p)));

                if saplings.iter().all(|(_, s)| s.get_block() == block) {
                    return Some(saplings);
                }
            }
        }
        None
    }

    fn has_flowers(world: &dyn LevelReader, pos: BlockPos) -> bool {
        BlockPos::between_closed(pos.offset(-2, -1, -2), pos.offset(2, 1, 2)).any(|p| {
            world
                .get_block_state(p)
                .get_block()
                .has_tag(BlockTag::FLOWERS)
        })
    }

    /// Whether bonemeal can grow the sapling at `pos`; mega-only growers need a 2x2 square.
    /// Checks list emptiness instead of vanilla's null random picks (same result, no RNG).
    #[must_use]
    pub fn can_grow(self, world: &dyn LevelReader, pos: BlockPos, state: BlockStateId) -> bool {
        let data = self.data();

        if !data.trees.is_empty() && data.mega_trees.is_empty() {
            return true;
        }
        if Self::find_two_by_two_saplings(world, pos, state).is_some() {
            return true;
        }
        false
    }

    fn pick(list: WeightedFeatures, rng: &mut dyn Rng) -> Option<FeatureRef> {
        let total = get_total_weight(list, |(_, weight)| *weight);
        if total == 0 {
            return None;
        }
        let index = rng.random_range(0..total);
        get_weighted_item(list, index, |(_, weight)| *weight).map(|(feature, _)| *feature)
    }
}
