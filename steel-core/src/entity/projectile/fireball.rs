//! Vanilla `Fireball`: a hurting projectile shown as an item.
//!
//! The item lives in the entity's generated synced data, which starts as a
//! fire charge; the [`FireballItem`] component saves it.

use steel_registry::item_stack::ItemStack;
use steel_registry::vanilla_entity_data::FireballEntityData;
use steel_registry::vanilla_items;

pub use crate::entity::component::FireballItem;
use crate::entity::component::{Components as _, Has};
use crate::entity::layer::FireballLayer;
use crate::entity::projectile::hurting;
use crate::entity::{Entity, EntityProps, ProjectileProps};

pub(in crate::entity) fn default_stack() -> ItemStack {
    ItemStack::new(&vanilla_items::FIRE_CHARGE)
}

/// An entity seen as a vanilla `Fireball`.
#[derive(Clone, Copy)]
pub struct Fireball<'a> {
    entity: &'a dyn Entity,
}

impl<'a> Fireball<'a> {
    pub(in crate::entity) const fn new(entity: &'a dyn Entity) -> Self {
        Self { entity }
    }

    /// Returns `entity` as a fireball, if it is one.
    #[must_use]
    pub fn of(entity: &'a dyn Entity) -> Option<Self> {
        entity.query::<FireballItem>().map(|_| Self::new(entity))
    }

    fn with_synced<R>(&self, f: impl FnOnce(&mut FireballEntityData) -> R) -> Option<R> {
        let synced = self.entity.synced_data()?;
        let mut data = synced.lock_data();
        data.fireball_layer_mut().map(f)
    }

    /// The item this fireball is shown as.
    #[must_use]
    pub fn item(&self) -> ItemStack {
        self.with_synced(|data| data.item_stack.get().clone())
            .unwrap_or_else(default_stack)
    }

    /// Shows this fireball as a single `item`, or as a fire charge when
    /// `item` is empty.
    pub fn set_item(&self, item: &ItemStack) {
        let item = if item.is_empty() {
            default_stack()
        } else {
            item.copy_with_count(1)
        };
        self.with_synced(|data| data.item_stack.set(item));
    }
}

/// A concrete vanilla `Fireball` type.
pub trait Parts: hurting::HurtingProjectile + Has<FireballItem> {
    /// Returns this entity as a fireball.
    fn fireball(&self) -> Fireball<'_>;
}

impl<E: hurting::HurtingProjectile + Has<FireballItem>> Parts for E {
    fn fireball(&self) -> Fireball<'_> {
        Fireball::new(self)
    }
}

/// `Fireball`'s overrides of the entity properties.
#[must_use]
pub const fn entity_props<E: Parts>() -> EntityProps<E, FireballLayer> {
    EntityProps {
        play_entity_on_fire_extinguished_sound: |_| {},
        ..hurting::entity_props().inherited()
    }
}

/// `Fireball` overrides no projectile property.
#[must_use]
pub const fn projectile_props<E: Parts>() -> ProjectileProps<E, FireballLayer> {
    hurting::projectile_props().inherited()
}
