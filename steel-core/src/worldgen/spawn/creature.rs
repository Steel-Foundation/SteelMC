use steel_utils::random::Random;

use crate::entity::EntityFactory;

use super::{Placement, finalize::SpawnGroupFactory};

/// A creature that participates in chunk-generation spawning.
pub(crate) struct WorldgenCreature {
    pub(crate) placement: Placement,
    pub(crate) factory: EntityFactory,
    pub(crate) spawn_group: SpawnGroupFactory,
}

/// One weighted entry of a biome's ordered creature spawn list.
pub(crate) struct WorldgenCreatureSpawn {
    pub(crate) creature: &'static WorldgenCreature,
    pub(crate) count: SpawnCount,
    pub(crate) cumulative_weight: i32,
}

impl WorldgenCreatureSpawn {
    pub(super) fn select<'a>(list: &'a [Self], random: &mut impl Random) -> Option<&'a Self> {
        let total_weight = list.last()?.cumulative_weight;
        if total_weight == 0 {
            return None;
        }

        let selection = random.next_i32_bounded(total_weight);
        list.iter()
            .find(|entry| selection < entry.cumulative_weight)
    }
}

pub(crate) enum SpawnCount {
    Constant(i32),
    Uniform { min: i32, max: i32 },
}

impl SpawnCount {
    pub(super) fn sample(&self, random: &mut impl Random) -> i32 {
        match *self {
            Self::Constant(count) => count,
            Self::Uniform { min, max } => random.next_i32_between(min, max),
        }
    }
}
