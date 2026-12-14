//! Vanilla `Giant`.

use steel_macros::entity_behavior;
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::vanilla_entity_data::GiantEntityData;
use steel_utils::BlockPos;
use steel_utils::locks::SyncMutex;

use crate::entity::monster::{self, Enemy};
use crate::entity::prelude::*;
use crate::entity::{
    EntityBase, EntityProps, EntityTable, LivingEntityBase, LivingProps, LivingTable, MobBase,
    MobProps, MobTable,
};
use crate::world::LevelReader as _;

/// A giant: a large hostile mob with no AI goals.
#[entity_behavior(class = "Giant")]
#[derive(Entity)]
pub struct GiantEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    #[entity(component)]
    living_base: LivingEntityBase,
    #[entity(component)]
    mob_base: MobBase,
    entity_data: SyncMutex<GiantEntityData>,
}

impl FromEntityBase for GiantEntity {
    fn from_base(base: EntityBase, entity_type: EntityTypeRef) -> Self {
        let mut entity_data = GiantEntityData::new();
        let living_base = LivingEntityBase::new(entity_type, &mut entity_data);
        Self {
            base,
            entity_type,
            living_base,
            mob_base: MobBase::new(monster::construct),
            entity_data: SyncMutex::new(entity_data),
        }
    }
}

impl Enemy for GiantEntity {}

impl EntityTable for GiantEntity {
    type Layer = MonsterLayer;
    const ENTITY: EntityProps<Self> = monster::entity_props();
}

impl LivingTable for GiantEntity {
    const LIVING: LivingProps<Self> = monster::living_props();
}

impl GiantEntity {
    /// Unlike `Monster`, `Giant` prefers brighter light levels.
    fn mob_walk_target_value(&self, pos: BlockPos) -> f32 {
        self.level()
            .map_or(0.0, |world| world.pathfinding_cost_from_light_levels(pos))
    }
}

impl MobTable for GiantEntity {
    const MOB: MobProps<Self> = MobProps {
        walk_target_value: Self::mob_walk_target_value,
        ..monster::mob_props()
    };
}
