//! Vanilla `Skeleton`, including its powder-snow conversion to a stray.

use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;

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
    ConversionParams, ConversionStatus, ConversionTracker, Enemy, EntityBase, EntityProps,
    EntityTable, LivingEntityBase, LivingProps, LivingTable, Mob, MobBase, MobProps, MobTable,
    RangedAttackMob, SharedEntity, SkeletonBase, SkeletonProps, SkeletonTable, mob,
};

const FREEZING_TIME_TICKS: i32 = 140;
const STRAY_CONVERSION_TIME_TICKS: i32 = 300;
const FREEZING_TIME_TAG: &str = "FreezingTime";
const STRAY_CONVERSION_TIME_TAG: &str = "StrayConversionTime";

/// A skeleton: a bow-armed undead monster that freezes into a stray.
#[entity_behavior(class = "Skeleton")]
#[derive(Entity)]
#[entity(save = Self::save_skeleton, load = Self::load_skeleton)]
pub struct SkeletonEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    #[entity(component)]
    living_base: LivingEntityBase,
    #[entity(component)]
    mob_base: MobBase,
    #[entity(component)]
    skeleton_base: SkeletonBase,
    entity_data: SyncMutex<SkeletonEntityData>,
    freezing_tracker: SyncMutex<ConversionTracker>,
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
            freezing_tracker: SyncMutex::new(ConversionTracker::new(
                FREEZING_TIME_TICKS,
                STRAY_CONVERSION_TIME_TICKS,
            )),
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
    // Freezing runs before the living tick, as in vanilla.
    fn entity_tick(&self) {
        self.tick_freezing_conversion();
        mob::tick(self);
    }

    fn is_afflicted_by_freezing(&self) -> bool {
        self.is_in_powder_snow() && !self.living().is_wearing_freeze_immune_wearables()
    }

    fn tick_freezing_conversion(&self) {
        if self.level().is_none() || !self.is_alive() || self.mob().is_no_ai() {
            return;
        }

        let afflicted = self.is_afflicted_by_freezing();
        let status = {
            let mut tracker = self.freezing_tracker.lock();
            let status = tracker.tick(afflicted);
            let converting = tracker.is_converting();
            drop(tracker);
            let mut data = self.entity_data.lock();
            if *data.stray_conversion.get() != converting {
                data.stray_conversion.set(converting);
            }
            status
        };
        if status != ConversionStatus::Converted {
            return;
        }

        let after_conversion = |converted: &Mob<'_>| {
            if let Some(stray) = converted.downcast_ref::<StrayEntity>() {
                skeleton_layer::reassess_weapon_goal(stray);
            }
            if converted.is_silent() {
                return;
            }
            let Some(level) = converted.level() else {
                return;
            };
            level.level_event(
                level_events::SOUND_SKELETON_TO_STRAY,
                converted.block_position(),
                0,
                None,
            );
        };
        self.mob().convert_to(
            &vanilla_entities::STRAY,
            ConversionParams::single(true, true),
            Some(&after_conversion),
        );
    }

    fn save_skeleton(&self, nbt: &mut NbtCompound) {
        let afflicted = self.is_afflicted_by_freezing();
        self.freezing_tracker.lock().save(
            nbt,
            afflicted,
            FREEZING_TIME_TAG,
            STRAY_CONVERSION_TIME_TAG,
        );
    }

    fn load_skeleton(&self, nbt: BorrowedNbtCompoundView<'_, '_>) {
        let converting = {
            let mut tracker = self.freezing_tracker.lock();
            tracker.load(&nbt, FREEZING_TIME_TAG, STRAY_CONVERSION_TIME_TAG);
            tracker.is_converting()
        };
        self.entity_data.lock().stray_conversion.set(converting);
        skeleton_layer::reassess_weapon_goal(self);
    }
}
