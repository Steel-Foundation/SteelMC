//! Vanilla `Stray`, the cold-weather skeleton that fires slowness arrows.

use steel_macros::entity_behavior;
use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::item_stack::ItemStack;
use steel_registry::mob_effect_instance::MobEffectInstance;
use steel_registry::sound_events;
use steel_registry::vanilla_blocks;
use steel_registry::vanilla_entity_data::StrayEntityData;
use steel_registry::vanilla_mob_effects;
use steel_utils::Downcast as _;
use steel_utils::locks::SyncMutex;

use crate::entity::abstract_skeleton as skeleton_layer;
use crate::entity::entities::ArrowEntity;
use crate::entity::prelude::*;
use crate::entity::{
    Enemy, EntityBase, EntityProps, EntityTable, LivingEntityBase, LivingProps, LivingTable,
    MobBase, MobProps, MobTable, RangedAttackMob, SharedEntity, SkeletonBase, SkeletonProps,
    SkeletonTable, SpawnRule, monster,
};

const SLOWNESS_DURATION_TICKS: i32 = 600;

/// A stray: a cold-weather skeleton that fires slowness arrows.
#[entity_behavior(class = "Stray", spawn_rule)]
#[derive(Entity)]
pub struct StrayEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    #[entity(component)]
    living_base: LivingEntityBase,
    #[entity(component)]
    mob_base: MobBase,
    #[entity(component)]
    skeleton_base: SkeletonBase,
    entity_data: SyncMutex<StrayEntityData>,
}

impl FromEntityBase for StrayEntity {
    fn from_base(base: EntityBase, entity_type: EntityTypeRef) -> Self {
        let mut entity_data = StrayEntityData::new();
        let living_base = LivingEntityBase::new(entity_type, &mut entity_data);
        let entity = Self {
            base,
            entity_type,
            living_base,
            mob_base: MobBase::new(skeleton_layer::construct),
            skeleton_base: SkeletonBase::new(),
            entity_data: SyncMutex::new(entity_data),
        };
        skeleton_layer::reassess_weapon_goal(&entity);
        entity
    }
}

impl Enemy for StrayEntity {}

impl SkeletonTable for StrayEntity {
    const SKELETON: SkeletonProps<Self> = SkeletonProps {
        step_sound: |_| &sound_events::ENTITY_STRAY_STEP,
        get_arrow: Self::get_arrow_stray,
        ..SkeletonProps::new()
    };
}

impl EntityTable for StrayEntity {
    type Layer = AbstractSkeletonLayer;
    const ENTITY: EntityProps<Self> = EntityProps {
        ..skeleton_layer::entity_props()
    };
}

impl LivingTable for StrayEntity {
    const LIVING: LivingProps<Self> = LivingProps {
        hurt_sound: |_, _| Some(&sound_events::ENTITY_STRAY_HURT),
        death_sound: |_| Some(&sound_events::ENTITY_STRAY_DEATH),
        ..skeleton_layer::living_props()
    };
}

impl MobTable for StrayEntity {
    const MOB: MobProps<Self> = MobProps {
        ambient_sound: |_| Some(&sound_events::ENTITY_STRAY_AMBIENT),
        ..skeleton_layer::mob_props()
    };
}

impl RangedAttackMob for StrayEntity {
    fn perform_ranged_attack(&self, target: &SharedEntity, power: f32) {
        skeleton_layer::perform_ranged_attack(self, target, power);
    }
}

impl StrayEntity {
    /// Dark enough for monsters and, outside spawners, open to the sky above
    /// any powder snow covering the position.
    pub(crate) const SPAWN_RULE: SpawnRule = |entity_type, level, spawn_reason, pos, random| {
        let mut above = pos.above();
        while level.get_block_state(above).get_block() == &vanilla_blocks::POWDER_SNOW {
            above = above.above();
        }

        monster::check_monster_spawn_rules(entity_type, level, spawn_reason, pos, random)
            && (spawn_reason.is_spawner() || level.can_see_sky(above.below()))
    };

    fn get_arrow_stray(
        &self,
        shooter: &SharedEntity,
        projectile: &mut ItemStack,
        power: f32,
        firing_weapon: Option<&ItemStack>,
    ) -> Option<SharedEntity> {
        let arrow = skeleton_layer::get_arrow(self, shooter, projectile, power, firing_weapon)?;
        if let Some(arrow) = arrow.downcast_ref::<ArrowEntity>() {
            arrow.add_effect(MobEffectInstance::simple(
                vanilla_mob_effects::SLOWNESS,
                SLOWNESS_DURATION_TICKS,
                0,
            ));
        }
        Some(arrow)
    }
}
