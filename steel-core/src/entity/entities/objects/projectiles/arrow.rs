//! Arrow projectile entity: potion contents carried by the pickup stack, the
//! synced effect color, the tipped-arrow decay, and the post-hurt effect.

use std::sync::{Arc, Weak};

use glam::DVec3;
use parking_lot::{MappedMutexGuard, MutexGuard};

use steel_macros::entity_behavior;
use steel_registry::data_components::PotionContents;
use steel_registry::data_components::vanilla_components::{
    INTANGIBLE_PROJECTILE, POTION_CONTENTS, POTION_DURATION_SCALE,
};
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::item_stack::ItemStack;
use steel_registry::mob_effect_instance::MobEffectInstance;
use steel_registry::vanilla_entity_data::{AbstractArrowEntityData, ArrowEntityData};
use steel_registry::{sound_events, vanilla_entities, vanilla_items};
use steel_utils::entity_events::EntityStatus;
use steel_utils::locks::SyncMutex;

use crate::enchantment_helper;
use crate::entity::EntityTable;
use crate::entity::potion_contents::to_runtime_instance;
use crate::entity::prelude::*;
use crate::entity::projectile::arrow::{self, AbstractArrow};
use crate::entity::projectile::{ArrowBase, ArrowPickup, ProjectileProps, ProjectileTable};
use crate::entity::{EntityBase, EntityProps, Living, LivingEntityRef, ProjectileBase};
use crate::world::World;

/// Ticks a tipped arrow must stay in the ground before its effect decays.
const EXPOSED_POTION_DECAY_TIME: i32 = 600;

/// Effect color used when the arrow carries no potion effect.
const NO_EFFECT_COLOR: i32 = -1;

/// Spawn offset below the shooter's eye.
const SPAWN_EYE_OFFSET: f64 = 0.1;

/// A plain (possibly tipped) arrow.
#[entity_behavior(class = "Arrow")]
#[derive(Entity)]
#[entity(save = arrow::save, load = arrow::load)]
pub struct ArrowEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    #[entity(component)]
    projectile_base: ProjectileBase,
    #[entity(component)]
    arrow_base: ArrowBase,
    /// Synced data carrying arrow flags and the potion effect color.
    entity_data: SyncMutex<ArrowEntityData>,
}

impl FromEntityBase for ArrowEntity {
    fn from_base(base: EntityBase, entity_type: EntityTypeRef) -> Self {
        Self {
            base,
            entity_type,
            projectile_base: ProjectileBase::new(),
            arrow_base: ArrowBase::new(
                &sound_events::ENTITY_ARROW_HIT,
                ItemStack::with_count(&vanilla_items::ARROW, 1),
            ),
            entity_data: SyncMutex::new(ArrowEntityData::new()),
        }
    }
}

impl EntityTable for ArrowEntity {
    type Layer = AbstractArrowLayer;
    const ENTITY: EntityProps<Self> = EntityProps {
        tick: Self::entity_tick,
        ..arrow::entity_props()
    };
}

impl ProjectileTable for ArrowEntity {
    const PROJECTILE: ProjectileProps<Self> = arrow::projectile_props();
}

impl AbstractArrow for ArrowEntity {
    fn abstract_arrow_data(&self) -> MappedMutexGuard<'_, AbstractArrowEntityData> {
        MutexGuard::map(self.entity_data.lock(), |data| data.abstract_arrow_mut())
    }

    fn set_pickup_item_stack(&self, item_stack: ItemStack) {
        self.arrow_base().set_pickup_item_stack(item_stack);
        self.update_color();
    }

    fn do_post_hurt_effects(&self, mob: &Living<'_>) {
        let source = self.effect_source();
        let contents = self.get_potion_contents();
        let duration_scale = self.get_potion_duration_scale();
        for effect in contents.all_effects() {
            let scaled = effect.with_scaled_duration(duration_scale);
            mob.add_mob_effect_with_source(
                to_runtime_instance(&scaled, scaled.duration()),
                source.as_deref(),
            );
        }
    }
}

impl ArrowEntity {
    fn entity_tick(&self) {
        arrow::tick(self);

        if self.in_ground()
            && self.in_ground_time() != 0
            && self.get_potion_contents() != PotionContents::empty()
            && self.in_ground_time() >= EXPOSED_POTION_DECAY_TIME
        {
            self.broadcast_entity_event(EntityStatus::TippedArrow);
            self.set_pickup_item_stack(ItemStack::new(&vanilla_items::ARROW));
        }
    }

    /// Creates a fired arrow at the shooter's eye, owned by the shooter.
    #[must_use]
    pub fn from_owner(
        id: i32,
        world: Weak<World>,
        shooter: LivingEntityRef<'_>,
        pickup_item_stack: &mut ItemStack,
        weapon: Option<&ItemStack>,
        is_crit: bool,
    ) -> Arc<Self> {
        let position = shooter.entity().position();
        let spawn_position = DVec3::new(
            position.x,
            shooter.entity().eye_y() - SPAWN_EYE_OFFSET,
            position.z,
        );

        let entity = Self::new(&vanilla_entities::ARROW, id, spawn_position, world);
        entity
            .arrow_base()
            .set_pickup_item_stack(pickup_item_stack.clone());
        entity.apply_components_from_item_stack(pickup_item_stack);

        if pickup_item_stack.has(INTANGIBLE_PROJECTILE) {
            pickup_item_stack.remove(INTANGIBLE_PROJECTILE);
            entity.arrow_base().set_pickup(ArrowPickup::CreativeOnly);
        }

        if is_crit {
            entity.set_crit_arrow(true);
        }

        // Skip the piercing roll for an empty weapon instead of panicking on a
        // caller bug.
        if let Some(weapon) = weapon
            && !weapon.is_empty()
        {
            let pierce_level = enchantment_helper::get_piercing_count(
                weapon,
                &entity.arrow_base().pickup_item_stack(),
            );
            entity.arrow_base().set_weapon(Some(weapon.clone()));
            if pierce_level > 0 {
                entity.set_pierce_level(pierce_level as i8);
            }
        }

        entity.projectile().set_owner(Some(shooter.entity()));
        entity.update_color();
        entity
    }

    fn get_potion_contents(&self) -> PotionContents {
        self.arrow_base()
            .pickup_item_stack()
            .get(POTION_CONTENTS)
            .cloned()
            .unwrap_or_default()
    }

    fn get_potion_duration_scale(&self) -> f32 {
        self.arrow_base()
            .pickup_item_stack()
            .get(POTION_DURATION_SCALE)
            .copied()
            .unwrap_or(1.0)
    }

    fn update_color(&self) {
        let contents = self.get_potion_contents();
        let color = if contents == PotionContents::empty() {
            NO_EFFECT_COLOR
        } else {
            contents.get_color()
        };
        self.entity_data.lock().id_effect_color.set(color);
    }

    /// Adds an effect to the arrow's pickup stack.
    pub fn add_effect(&self, effect: MobEffectInstance) {
        let mut stack = self.arrow_base().pickup_item_stack();
        let contents = stack.get(POTION_CONTENTS).cloned().unwrap_or_default();
        stack.set(POTION_CONTENTS, contents.with_effect_added(effect));
        self.set_pickup_item_stack(stack);
    }

    /// Returns this arrow's synced effect color (`ID_EFFECT_COLOR`).
    #[must_use]
    pub fn get_color(&self) -> i32 {
        *self.entity_data.lock().id_effect_color.get()
    }
}
