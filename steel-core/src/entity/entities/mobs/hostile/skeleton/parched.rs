//! Vanilla `Parched`, the desert skeleton that fires weakness arrows.

use steel_macros::entity_behavior;
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::item_stack::ItemStack;
use steel_registry::mob_effect_instance::MobEffectInstance as RegistryMobEffectInstance;
use steel_registry::sound_events;
use steel_registry::vanilla_entity_data::ParchedEntityData;
use steel_registry::vanilla_mob_effects;
use steel_utils::Downcast as _;
use steel_utils::locks::SyncMutex;

use crate::entity::abstract_skeleton as skeleton_layer;
use crate::entity::entities::ArrowEntity;
use crate::entity::prelude::*;
use crate::entity::{
    Enemy, EntityBase, EntityProps, EntityTable, LivingEntityBase, LivingProps, LivingTable,
    MobBase, MobEffectInstance, MobProps, MobTable, RangedAttackMob, SharedEntity, SkeletonBase,
    SkeletonProps, SkeletonTable, SpawnRule, living_entity, monster,
};

const WEAKNESS_DURATION_TICKS: i32 = 600;
const HARD_ATTACK_INTERVAL: i32 = 50;
const ATTACK_INTERVAL: i32 = 70;

/// A parched: a desert skeleton that fires weakness arrows.
#[entity_behavior(class = "Parched", spawn_rule)]
#[derive(Entity)]
pub struct ParchedEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    #[entity(component)]
    living_base: LivingEntityBase,
    #[entity(component)]
    mob_base: MobBase,
    #[entity(component)]
    skeleton_base: SkeletonBase,
    entity_data: SyncMutex<ParchedEntityData>,
}

impl FromEntityBase for ParchedEntity {
    fn from_base(base: EntityBase, entity_type: EntityTypeRef) -> Self {
        let mut entity_data = ParchedEntityData::new();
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

impl Enemy for ParchedEntity {}

impl SkeletonTable for ParchedEntity {
    const SKELETON: SkeletonProps<Self> = SkeletonProps {
        hard_attack_interval: |_| HARD_ATTACK_INTERVAL,
        attack_interval: |_| ATTACK_INTERVAL,
        step_sound: |_| &sound_events::ENTITY_PARCHED_STEP,
        get_arrow: Self::get_arrow_parched,
        ..SkeletonProps::new()
    };
}

impl EntityTable for ParchedEntity {
    type Layer = AbstractSkeletonLayer;
    const ENTITY: EntityProps<Self> = EntityProps {
        ..skeleton_layer::entity_props()
    };
}

impl LivingTable for ParchedEntity {
    const LIVING: LivingProps<Self> = LivingProps {
        hurt_sound: |_, _| Some(&sound_events::ENTITY_PARCHED_HURT),
        death_sound: |_| Some(&sound_events::ENTITY_PARCHED_DEATH),
        can_be_affected: Self::living_can_be_affected,
        ..skeleton_layer::living_props()
    };
}

impl MobTable for ParchedEntity {
    const MOB: MobProps<Self> = MobProps {
        ambient_sound: |_| Some(&sound_events::ENTITY_PARCHED_AMBIENT),
        ..skeleton_layer::mob_props()
    };
}

impl RangedAttackMob for ParchedEntity {
    fn perform_ranged_attack(&self, target: &SharedEntity, power: f32) {
        skeleton_layer::perform_ranged_attack(self, target, power);
    }
}

impl ParchedEntity {
    /// Dark enough for monsters and, outside spawners, open to the sky.
    pub(crate) const SPAWN_RULE: SpawnRule = |entity_type, level, spawn_reason, pos, random| {
        monster::check_monster_spawn_rules(entity_type, level, spawn_reason, pos, random)
            && (spawn_reason.is_spawner() || level.can_see_sky(pos))
    };

    fn living_can_be_affected(&self, effect: &MobEffectInstance) -> bool {
        effect.effect() != vanilla_mob_effects::WEAKNESS
            && living_entity::can_be_affected(self, effect)
    }

    fn get_arrow_parched(
        &self,
        shooter: &SharedEntity,
        projectile: &mut ItemStack,
        power: f32,
        firing_weapon: Option<&ItemStack>,
    ) -> Option<SharedEntity> {
        let arrow = skeleton_layer::get_arrow(self, shooter, projectile, power, firing_weapon)?;
        if let Some(arrow) = arrow.downcast_ref::<ArrowEntity>() {
            arrow.add_effect(RegistryMobEffectInstance::simple(
                vanilla_mob_effects::WEAKNESS,
                WEAKNESS_DURATION_TICKS,
                0,
            ));
        }
        Some(arrow)
    }
}
