//! Spectral arrow projectile entity: a plain arrow whose post-hurt effect is a
//! configurable-duration glowing instance.

use std::sync::{Arc, Weak};

use glam::DVec3;
use parking_lot::{MappedMutexGuard, MutexGuard};
use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;
use steel_macros::entity_behavior;
use steel_registry::data_components::vanilla_components::INTANGIBLE_PROJECTILE;
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::item_stack::ItemStack;
use steel_registry::vanilla_entity_data::{AbstractArrowEntityData, SpectralArrowEntityData};
use steel_registry::{sound_events, vanilla_entities, vanilla_items, vanilla_mob_effects};
use steel_utils::locks::SyncMutex;
use steel_utils::nbt::NbtValueInput as _;

use crate::enchantment_helper;
use crate::entity::EntityTable;
use crate::entity::prelude::*;
use crate::entity::projectile::arrow::{self, Parts as ArrowParts};
use crate::entity::projectile::{ArrowBase, ArrowPickup, ProjectileProps, ProjectileTable};
use crate::entity::{
    EntityBase, EntityProps, Living, LivingEntityRef, MobEffectInstance, ProjectileBase,
};
use crate::world::World;

/// Default glowing duration applied on hit.
const DEFAULT_DURATION: i32 = 200;

/// Spawn offset below the shooter's eye.
const SPAWN_EYE_OFFSET: f64 = 0.1;

/// A spectral arrow.
#[entity_behavior(class = "SpectralArrow")]
#[derive(Entity)]
#[entity(key = "steel:entity/spectral_arrow", constructors)]
#[entity(save = Self::save_spectral_arrow, load = Self::load_spectral_arrow)]
pub struct SpectralArrowEntity {
    #[entity(base)]
    base: EntityBase,
    #[entity(entity_type)]
    entity_type: EntityTypeRef,
    #[entity(component)]
    projectile_base: ProjectileBase,
    #[entity(component)]
    arrow_base: ArrowBase,
    /// Synced data carrying the shared arrow flags.
    #[entity(synced)]
    entity_data: SyncMutex<SpectralArrowEntityData>,
    /// Glowing duration applied on hit, persisted as `Duration`.
    duration: SyncMutex<i32>,
}

impl EntityTable for SpectralArrowEntity {
    const ENTITY: EntityProps<Self> = arrow::entity_props();
}

impl ProjectileTable for SpectralArrowEntity {
    const PROJECTILE: ProjectileProps<Self> = arrow::projectile_props();
}

impl ArrowParts for SpectralArrowEntity {
    fn abstract_arrow_data(&self) -> MappedMutexGuard<'_, AbstractArrowEntityData> {
        MutexGuard::map(self.entity_data.lock(), |data| data.abstract_arrow_mut())
    }

    fn do_post_hurt_effects(&self, mob: &Living<'_>) {
        let source = self.effect_source();
        let duration = *self.duration.lock();
        mob.add_mob_effect_with_source(
            MobEffectInstance::with_duration(vanilla_mob_effects::GLOWING, duration, 0),
            source.as_deref(),
        );
    }
}

impl SpectralArrowEntity {
    fn from_base(base: EntityBase, entity_type: EntityTypeRef) -> Self {
        Self {
            base,
            entity_type,
            projectile_base: ProjectileBase::new(),
            arrow_base: ArrowBase::new(
                &sound_events::ENTITY_ARROW_HIT,
                ItemStack::with_count(&vanilla_items::SPECTRAL_ARROW, 1),
            ),
            entity_data: SyncMutex::new(SpectralArrowEntityData::new()),
            duration: SyncMutex::new(DEFAULT_DURATION),
        }
    }

    fn save_spectral_arrow(&self, nbt: &mut NbtCompound) {
        arrow::save(self, nbt);
        nbt.insert("Duration", *self.duration.lock());
    }

    fn load_spectral_arrow(&self, nbt: BorrowedNbtCompoundView<'_, '_>) {
        arrow::load(self, nbt);
        *self.duration.lock() = nbt.int_value("Duration").unwrap_or(DEFAULT_DURATION);
    }

    /// Creates a fired spectral arrow at the shooter's eye, owned by the shooter.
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

        let entity = Self::new(&vanilla_entities::SPECTRAL_ARROW, id, spawn_position, world);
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
        entity
    }
}
