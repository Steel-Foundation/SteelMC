//! Vanilla `Skeleton`, including its powder-snow conversion to a stray.

use steel_macros::entity_behavior;
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::sound_events;
use steel_registry::vanilla_entity_data::SkeletonEntityData;
use steel_registry::{level_events, vanilla_entities};
use steel_utils::Downcast as _;
use steel_utils::locks::SyncMutex;

use super::StrayEntity;
use crate::entity::abstract_skeleton as skeleton_layer;
use crate::entity::prelude::*;
use crate::entity::{
    ConversionId, ConversionTracker, Enemy, EntityBase, EntityProps, EntityTable, LivingEntityBase,
    LivingProps, LivingTable, Mob, MobBase, MobProps, MobTable, RangedAttackMob, SharedEntity,
    SkeletonBase, SkeletonProps, SkeletonTable, SpawnRule, mob, monster,
};

const FREEZING_TIME_TICKS: i32 = 140;
const STRAY_CONVERSION_TIME_TICKS: i32 = 300;
const FREEZING_TIME_TAG: &str = "FreezingTime";
const STRAY_CONVERSION_TIME_TAG: &str = "StrayConversionTime";

/// A skeleton: a bow-armed undead monster that freezes into a stray.
#[entity_behavior(class = "Skeleton", spawn_rule)]
#[derive(Entity)]
pub struct SkeletonEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    #[entity(component)]
    living_base: LivingEntityBase,
    #[entity(component)]
    mob_base: MobBase,
    #[entity(component)]
    skeleton_base: SkeletonBase,
    #[entity(component)]
    freezing_tracker: ConversionTracker,
    entity_data: SyncMutex<SkeletonEntityData>,
}

impl FromEntityBase for SkeletonEntity {
    fn from_base(base: EntityBase, entity_type: EntityTypeRef) -> Self {
        let mut entity_data = SkeletonEntityData::new();
        let living_base = LivingEntityBase::new(entity_type, &mut entity_data);
        let entity = Self {
            base,
            entity_type,
            living_base,
            mob_base: MobBase::new(skeleton_layer::construct),
            skeleton_base: SkeletonBase::new(),
            entity_data: SyncMutex::new(entity_data),
            freezing_tracker: ConversionTracker::new(
                ConversionId::new(
                    |data| {
                        data.skeleton_layer()
                            .is_some_and(|skeleton| *skeleton.stray_conversion.get())
                    },
                    |data, converting| {
                        if let Some(skeleton) = data.skeleton_layer_mut() {
                            skeleton.stray_conversion.set(converting);
                        }
                    },
                ),
                &vanilla_entities::STRAY,
                level_events::SOUND_SKELETON_TO_STRAY,
                Self::is_afflicted_by_freezing,
                FREEZING_TIME_TAG,
                FREEZING_TIME_TICKS,
                STRAY_CONVERSION_TIME_TAG,
                STRAY_CONVERSION_TIME_TICKS,
                Some(|converted, _| {
                    if let Some(stray) = converted.downcast_ref::<StrayEntity>() {
                        skeleton_layer::reassess_weapon_goal(stray);
                    }
                }),
            ),
        };
        skeleton_layer::reassess_weapon_goal(&entity);
        entity
    }
}

impl Enemy for SkeletonEntity {}

impl SkeletonTable for SkeletonEntity {
    const SKELETON: SkeletonProps<Self> = SkeletonProps::new();
}

impl EntityTable for SkeletonEntity {
    type Layer = AbstractSkeletonLayer;
    const ENTITY: EntityProps<Self> = EntityProps {
        tick: Self::entity_tick,
        can_freeze: |_| false,
        ..skeleton_layer::entity_props()
    };
}

impl LivingTable for SkeletonEntity {
    const LIVING: LivingProps<Self> = LivingProps {
        hurt_sound: |_, _| Some(&sound_events::ENTITY_SKELETON_HURT),
        death_sound: |_| Some(&sound_events::ENTITY_SKELETON_DEATH),
        ..skeleton_layer::living_props()
    };
}

impl MobTable for SkeletonEntity {
    const MOB: MobProps<Self> = MobProps {
        ambient_sound: |_| Some(&sound_events::ENTITY_SKELETON_AMBIENT),
        ..skeleton_layer::mob_props()
    };
}

impl RangedAttackMob for SkeletonEntity {
    fn perform_ranged_attack(&self, target: &SharedEntity, power: f32) {
        skeleton_layer::perform_ranged_attack(self, target, power);
    }
}

impl SkeletonEntity {
    pub(crate) const SPAWN_RULE: SpawnRule = |entity_type, level, spawn_reason, pos, random| {
        monster::check_monster_spawn_rules(entity_type, level, spawn_reason, pos, random)
    };

    // Freezing runs before the living tick, as in vanilla.
    fn entity_tick(&self) {
        self.freezing_tracker.tick(&self.mob());
        mob::tick(self);
    }

    fn is_afflicted_by_freezing(mob: &Mob<'_>) -> bool {
        mob.is_in_powder_snow()
    }
}
