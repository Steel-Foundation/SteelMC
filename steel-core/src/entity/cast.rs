//! Type and capability queries on concrete and erased entities.

use std::any::try_as_dyn;

use steel_utils::{Downcast as _, DowncastType};

use crate::entity::layer::abstract_minecart::AbstractMinecart;
use crate::entity::layer::projectile::thrown_potion::ThrownPotionMethods;
use crate::entity::layer::{AbstractArrowLayer, PathfinderLayer};
use crate::entity::{
    AbstractMinecartMethods, AbstractWindCharge, Ageable, AgeableMethods, Animal, AnimalMethods,
    ContainerUser, Enemy, Entity, HangingEntity, ItemFrame, ItemSteerable, Leashable, Living,
    LivingMethods, Mob, MobMethods, NeutralMob, PartEntity, Projectile, ProjectileMethods,
    RangedAttackMob, Shearable, SkeletonMethods,
};

/// Type and capability queries for any entity, including `dyn Entity`.
pub trait EntityCast: Entity {
    /// Gets a concrete entity, trait capability, or borrowed layer view.
    ///
    /// For example, `entity.cast::<Player>()`, `entity.cast::<dyn Leashable>()`,
    /// and `entity.cast::<Living<'_>>()` query those three kinds of targets.
    #[must_use]
    fn cast<'a, T: EntityCastTarget<'a> + ?Sized>(&'a self) -> Option<T::Output> {
        T::from_entity(self.as_entity())
    }

    /// Checks whether this entity can be cast to the requested target.
    #[must_use]
    fn is_type<'a, T: EntityCastTarget<'a> + ?Sized>(&'a self) -> bool {
        self.cast::<T>().is_some()
    }
}

impl<E: Entity + ?Sized> EntityCast for E {}

/// The result and lookup for a target of [`EntityCast::cast`].
pub trait EntityCastTarget<'a> {
    /// The reference, view, or marker returned for a matching entity.
    type Output;

    /// Resolves this target on an entity.
    fn from_entity(entity: &'a dyn Entity) -> Option<Self::Output>;
}

impl<'a, T: Entity + DowncastType> EntityCastTarget<'a> for T {
    type Output = &'a T;

    fn from_entity(entity: &'a dyn Entity) -> Option<Self::Output> {
        entity.downcast_ref::<T>()
    }
}

macro_rules! capabilities {
    ($($capability:ident),+ $(,)?) => {
        /// A trait query dispatched through the entity's concrete implementation.
        #[doc(hidden)]
        #[non_exhaustive]
        pub enum EntityCapabilityQuery<'slot, 'entity> {
            $($capability(&'slot mut Option<&'entity (dyn $capability + 'static)>),)+
        }

        impl<'entity> EntityCapabilityQuery<'_, 'entity> {
            pub(super) fn resolve<E: Entity + ?Sized>(self, entity: &'entity E) {
                match self {
                    $(Self::$capability(slot) => *slot = try_as_dyn::<E, dyn $capability>(entity),)+
                }
            }
        }

        $(impl<'a> EntityCastTarget<'a> for dyn $capability {
            type Output = &'a Self;

            fn from_entity(entity: &'a dyn Entity) -> Option<Self::Output> {
                let mut result = None;
                entity.query_capability(EntityCapabilityQuery::$capability(&mut result));
                result
            }
        })+
    };
}

capabilities! {
    AbstractMinecartMethods,
    AbstractWindCharge,
    AgeableMethods,
    AnimalMethods,
    ContainerUser,
    Enemy,
    HangingEntity,
    ItemFrame,
    ItemSteerable,
    Leashable,
    LivingMethods,
    MobMethods,
    NeutralMob,
    PartEntity,
    ProjectileMethods,
    RangedAttackMob,
    Shearable,
    SkeletonMethods,
    ThrownPotionMethods,
}

macro_rules! layer_views {
    ($($view:ident),+ $(,)?) => {
        $(impl<'a> EntityCastTarget<'a> for $view<'a> {
            type Output = Self;

            fn from_entity(entity: &'a dyn Entity) -> Option<Self::Output> {
                Self::of(entity)
            }
        })+
    };
}

layer_views!(AbstractMinecart, Ageable, Animal, Living, Mob, Projectile);

impl<'a> EntityCastTarget<'a> for PathfinderLayer {
    type Output = Mob<'a>;

    fn from_entity(entity: &'a dyn Entity) -> Option<Self::Output> {
        entity.cast::<Mob<'_>>().filter(Mob::is_pathfinder)
    }
}

impl EntityCastTarget<'_> for AbstractArrowLayer {
    type Output = Self;

    fn from_entity(entity: &dyn Entity) -> Option<Self::Output> {
        entity.entity_type().is_abstract_arrow.then_some(Self)
    }
}
