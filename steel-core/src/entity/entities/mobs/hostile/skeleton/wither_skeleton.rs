//! Vanilla `WitherSkeleton`, the Nether fortress melee variant.

use std::sync::Arc;

use steel_macros::entity_behavior;
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::item_stack::ItemStack;
use steel_registry::vanilla_entity_data::WitherSkeletonEntityData;
use steel_registry::vanilla_item_tags::ItemTag;
use steel_registry::{
    REGISTRY, TaggedRegistryExt as _, sound_events, vanilla_attributes, vanilla_entities,
    vanilla_items, vanilla_mob_effects,
};
use steel_utils::TICKS_PER_SECOND;
use steel_utils::locks::SyncMutex;

use crate::entity::abstract_skeleton as skeleton_layer;
use crate::entity::ai::goal::NearestAttackableTargetGoal;
use crate::entity::ai::path::PathType;
use crate::entity::prelude::*;
use crate::entity::{
    Enemy, EntityBase, EntityProps, EntitySpawnReason, EntityTable, Living, LivingEntityBase,
    LivingProps, LivingTable, MobBase, MobEffectInstance, MobProps, MobTable, RangedAttackMob,
    SharedEntity, SkeletonBase, SkeletonProps, SkeletonTable, SpawnGroupData, SpawnRule,
    living_entity, mob, monster,
};
use crate::inventory::equipment::EquipmentSlot;
use crate::world::{DifficultyInstance, World};

const LAVA_PATHFINDING_MALUS: f32 = 8.0;
const ATTACK_DAMAGE: f64 = 4.0;
const WITHER_MELEE_DURATION_TICKS: i32 = 200;
const WITHER_ARROW_FIRE_TICKS: i32 = 100 * TICKS_PER_SECOND;

/// A wither skeleton: a Nether melee variant whose hits wither.
#[entity_behavior(class = "WitherSkeleton", spawn_rule)]
#[derive(Entity)]
pub struct WitherSkeletonEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    #[entity(component)]
    living_base: LivingEntityBase,
    #[entity(component)]
    mob_base: MobBase,
    #[entity(component)]
    skeleton_base: SkeletonBase,
    entity_data: SyncMutex<WitherSkeletonEntityData>,
}

impl FromEntityBase for WitherSkeletonEntity {
    fn from_base(base: EntityBase, entity_type: EntityTypeRef) -> Self {
        let mut entity_data = WitherSkeletonEntityData::new();
        let living_base = LivingEntityBase::new(entity_type, &mut entity_data);
        let entity = Self {
            base,
            entity_type,
            living_base,
            mob_base: MobBase::new(Self::construct),
            skeleton_base: SkeletonBase::new(),
            entity_data: SyncMutex::new(entity_data),
        };
        skeleton_layer::reassess_weapon_goal(&entity);
        entity
    }
}

impl Enemy for WitherSkeletonEntity {}

impl SkeletonTable for WitherSkeletonEntity {
    const SKELETON: SkeletonProps<Self> = SkeletonProps {
        step_sound: |_| &sound_events::ENTITY_WITHER_SKELETON_STEP,
        get_arrow: Self::get_arrow_wither,
        ..SkeletonProps::new()
    };
}

impl EntityTable for WitherSkeletonEntity {
    type Layer = AbstractSkeletonLayer;
    const ENTITY: EntityProps<Self> = EntityProps {
        ..skeleton_layer::entity_props()
    };
}

impl LivingTable for WitherSkeletonEntity {
    const LIVING: LivingProps<Self> = LivingProps {
        hurt_sound: |_, _| Some(&sound_events::ENTITY_WITHER_SKELETON_HURT),
        death_sound: |_| Some(&sound_events::ENTITY_WITHER_SKELETON_DEATH),
        can_be_affected: Self::living_can_be_affected,
        ..skeleton_layer::living_props()
    };
}

impl MobTable for WitherSkeletonEntity {
    const MOB: MobProps<Self> = MobProps {
        ambient_sound: |_| Some(&sound_events::ENTITY_WITHER_SKELETON_AMBIENT),
        preferred_weapon_type: |_| None,
        can_hold_item: Self::mob_can_hold_item,
        finalize_spawn: Self::mob_finalize_spawn,
        populate_default_equipment_slots: Self::mob_populate_equipment,
        do_hurt_target: Self::mob_do_hurt_target,
        ..skeleton_layer::mob_props()
    };
}

impl RangedAttackMob for WitherSkeletonEntity {
    fn perform_ranged_attack(&self, target: &SharedEntity, power: f32) {
        skeleton_layer::perform_ranged_attack(self, target, power);
    }
}

impl WitherSkeletonEntity {
    pub(crate) const SPAWN_RULE: SpawnRule = |entity_type, level, spawn_reason, pos, random| {
        monster::check_monster_spawn_rules(entity_type, level, spawn_reason, pos, random)
    };

    fn living_can_be_affected(&self, effect: &MobEffectInstance) -> bool {
        effect.effect() != vanilla_mob_effects::WITHER
            && living_entity::can_be_affected(self, effect)
    }

    fn construct(mob_base: &MobBase) {
        skeleton_layer::construct_with_targets(mob_base, |targets| {
            targets.add_goal(
                3,
                NearestAttackableTargetGoal::new(true, |target, _| {
                    target.entity_type() == &vanilla_entities::PIGLIN
                        || target.entity_type() == &vanilla_entities::PIGLIN_BRUTE
                }),
            );
        });
        mob_base
            .pathfinding_malus()
            .lock()
            .set(PathType::Lava, LAVA_PATHFINDING_MALUS);
    }

    fn mob_can_hold_item(&self, item_stack: &ItemStack) -> bool {
        !REGISTRY
            .items
            .is_in_tag(item_stack.item(), ItemTag::WITHER_SKELETON_DISLIKED_WEAPONS)
            && mob::can_hold_item(self, item_stack)
    }

    fn mob_populate_equipment(&self, _difficulty: DifficultyInstance) {
        self.living().living_base().equipment().lock().set(
            EquipmentSlot::MainHand,
            ItemStack::new(&vanilla_items::STONE_SWORD),
        );
    }

    fn mob_finalize_spawn(
        &self,
        world: &Arc<World>,
        difficulty: DifficultyInstance,
        spawn_reason: EntitySpawnReason,
        group_data: Option<SpawnGroupData>,
    ) -> Option<SpawnGroupData> {
        let group_data =
            skeleton_layer::finalize_spawn(self, world, difficulty, spawn_reason, group_data);
        self.living()
            .attributes()
            .lock()
            .set_base_value(vanilla_attributes::ATTACK_DAMAGE, ATTACK_DAMAGE);
        skeleton_layer::reassess_weapon_goal(self);
        group_data
    }

    fn get_arrow_wither(
        &self,
        shooter: &SharedEntity,
        projectile: &mut ItemStack,
        power: f32,
        firing_weapon: Option<&ItemStack>,
    ) -> Option<SharedEntity> {
        let arrow = skeleton_layer::get_arrow(self, shooter, projectile, power, firing_weapon)?;
        arrow.ignite_for_ticks(WITHER_ARROW_FIRE_TICKS);
        Some(arrow)
    }

    fn mob_do_hurt_target(&self, world: &World, target: &SharedEntity) -> bool {
        if !mob::do_hurt_target(self, world, target) {
            return false;
        }
        if let Some(target) = target.cast::<Living<'_>>() {
            target.add_mob_effect_with_source(
                MobEffectInstance::with_duration(
                    vanilla_mob_effects::WITHER,
                    WITHER_MELEE_DURATION_TICKS,
                    0,
                ),
                Some(self),
            );
        }
        true
    }
}
