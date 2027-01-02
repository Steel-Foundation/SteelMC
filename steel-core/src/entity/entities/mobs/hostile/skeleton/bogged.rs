//! Vanilla `Bogged`, the sheared mushroom skeleton that fires poison arrows.

use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;

use steel_macros::entity_behavior;
use steel_protocol::packets::game::SoundSource;
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::item_stack::ItemStack;
use steel_registry::mob_effect_instance::MobEffectInstance;
use steel_registry::vanilla_entity_data::BoggedEntityData;
use steel_registry::vanilla_mob_effects;
use steel_registry::{sound_events, vanilla_items};
use steel_utils::Downcast as _;
use steel_utils::locks::SyncMutex;
use steel_utils::nbt::NbtValueInput as _;
use steel_utils::types::InteractionHand;

use crate::behavior::InteractionResult;
use crate::entity::abstract_skeleton as skeleton_layer;
use crate::entity::entities::ArrowEntity;
use crate::entity::mob;
use crate::entity::prelude::*;
use crate::entity::shearable::{self, Shearable};
use crate::entity::{
    Enemy, EntityBase, EntityProps, EntityTable, LivingEntityBase, LivingProps, LivingTable,
    MobBase, MobProps, MobTable, RangedAttackMob, SharedEntity, SkeletonBase, SkeletonProps,
    SkeletonTable, SpawnRule, monster,
};
use crate::loot::vanilla_loot_tables;
use crate::player::Player;
use crate::world::World;

const POISON_DURATION_TICKS: i32 = 100;
const HARD_ATTACK_INTERVAL: i32 = 50;
const ATTACK_INTERVAL: i32 = 70;

/// A bogged: a shearable mushroom skeleton that fires poison arrows.
#[entity_behavior(class = "Bogged", spawn_rule)]
#[derive(Entity)]
#[entity(save = Self::save_bogged, load = Self::load_bogged)]
pub struct BoggedEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    #[entity(component)]
    living_base: LivingEntityBase,
    #[entity(component)]
    mob_base: MobBase,
    #[entity(component)]
    skeleton_base: SkeletonBase,
    entity_data: SyncMutex<BoggedEntityData>,
}

impl FromEntityBase for BoggedEntity {
    fn from_base(base: EntityBase, entity_type: EntityTypeRef) -> Self {
        let mut entity_data = BoggedEntityData::new();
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

impl Enemy for BoggedEntity {}

impl SkeletonTable for BoggedEntity {
    const SKELETON: SkeletonProps<Self> = SkeletonProps {
        hard_attack_interval: |_| HARD_ATTACK_INTERVAL,
        attack_interval: |_| ATTACK_INTERVAL,
        step_sound: |_| &sound_events::ENTITY_BOGGED_STEP,
        get_arrow: Self::get_arrow_bogged,
        ..SkeletonProps::new()
    };
}

impl EntityTable for BoggedEntity {
    type Layer = AbstractSkeletonLayer;
    const ENTITY: EntityProps<Self> = EntityProps {
        ..skeleton_layer::entity_props()
    };
}

impl LivingTable for BoggedEntity {
    const LIVING: LivingProps<Self> = LivingProps {
        hurt_sound: |_, _| Some(&sound_events::ENTITY_BOGGED_HURT),
        death_sound: |_| Some(&sound_events::ENTITY_BOGGED_DEATH),
        ..skeleton_layer::living_props()
    };
}

impl MobTable for BoggedEntity {
    const MOB: MobProps<Self> = MobProps {
        ambient_sound: |_| Some(&sound_events::ENTITY_BOGGED_AMBIENT),
        mob_interact: Self::mob_interact_bogged,
        ..skeleton_layer::mob_props()
    };
}

impl RangedAttackMob for BoggedEntity {
    fn perform_ranged_attack(&self, target: &SharedEntity, power: f32) {
        skeleton_layer::perform_ranged_attack(self, target, power);
    }
}

impl Shearable for BoggedEntity {
    fn shear(&self, world: &World, sound_source: SoundSource, tool: &ItemStack) {
        world.play_sound_at(
            &sound_events::ENTITY_BOGGED_SHEAR,
            sound_source,
            self.position(),
            1.0,
            1.0,
            None,
        );

        let bounding_box = self.bounding_box();
        let height = bounding_box.max_y() - bounding_box.min_y();
        for drop in self
            .living()
            .shearing_loot(&vanilla_loot_tables::SHEARING_BOGGED, tool)
        {
            self.spawn_at_location(drop, height);
        }

        self.set_sheared(true);
    }

    fn ready_for_shearing(&self) -> bool {
        !self.is_sheared()
    }
}

impl BoggedEntity {
    pub(crate) const SPAWN_RULE: SpawnRule = |entity_type, level, spawn_reason, pos, random| {
        monster::check_monster_spawn_rules(entity_type, level, spawn_reason, pos, random)
    };

    /// Returns whether this bogged has already lost its mushrooms.
    pub fn is_sheared(&self) -> bool {
        *self.entity_data.lock().sheared.get()
    }

    /// Updates the synced sheared flag.
    pub fn set_sheared(&self, sheared: bool) {
        self.entity_data.lock().sheared.set(sheared);
    }

    fn mob_interact_bogged(&self, player: &Player, hand: InteractionHand) -> InteractionResult {
        let holds_shears = player
            .inventory
            .lock()
            .get_item_in_hand(hand)
            .is(&vanilla_items::SHEARS);
        if holds_shears && self.ready_for_shearing() {
            shearable::shear_by_player(self, player, hand);
            return InteractionResult::SuccessServer;
        }

        mob::mob_interact(self, player, hand)
    }

    fn get_arrow_bogged(
        &self,
        shooter: &SharedEntity,
        projectile: &mut ItemStack,
        power: f32,
        firing_weapon: Option<&ItemStack>,
    ) -> Option<SharedEntity> {
        let arrow = skeleton_layer::get_arrow(self, shooter, projectile, power, firing_weapon)?;
        if let Some(arrow) = arrow.downcast_ref::<ArrowEntity>() {
            arrow.add_effect(MobEffectInstance::simple(
                vanilla_mob_effects::POISON,
                POISON_DURATION_TICKS,
                0,
            ));
        }
        Some(arrow)
    }

    fn save_bogged(&self, nbt: &mut NbtCompound) {
        nbt.insert("sheared", i8::from(self.is_sheared()));
    }

    fn load_bogged(&self, nbt: BorrowedNbtCompoundView<'_, '_>) {
        self.set_sheared(nbt.byte_value("sheared").is_some_and(|value| value != 0));
    }
}
