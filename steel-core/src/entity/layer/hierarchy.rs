//! Layers: the vanilla class a type's property tables are built on.
//!
//! An entity type names its layer once, as [`EntityTable::Layer`]. Each of its
//! tables (`ENTITY`, `LIVING`, `MOB`, ...) is typed for that layer, so the
//! `..preset()` tail of a table has to be that layer's preset:
//! `..mob::living_props()` on a type whose layer is [`AnimalLayer`] does not
//! compile, and neither does an `AnimalTable` on a type whose layer is
//! [`MobLayer`].
//!
//! A layer's preset starts from its parent's with `.inherited()`, which only
//! accepts the direct parent and belongs in presets, not in entity types. The
//! preset chain of a table therefore walks the layer tree one layer at a time;
//! a layer whose class overrides nothing of a table passes its parent's preset
//! through.
//!
//! [`EntityTable::Layer`]: crate::entity::EntityTable::Layer

/// `Self` is the layer directly below `Parent`, like a vanilla class and the
/// class it `extends`.
pub trait Extends<Parent> {}

/// `Self` is `Ancestor` or a layer below it.
pub trait IsA<Ancestor> {}

/// Declares the layer tree: one marker per layer, with [`Extends`] for its
/// parent and [`IsA`] for itself and every ancestor.
macro_rules! layers {
    (@layer [$($ancestor:ident)*] [$($parent:ident)?]) => {};
    (
        @layer [$($ancestor:ident)*] [$($parent:ident)?]
        $name:ident $vanilla:literal { $($children:tt)* }
        $($siblings:tt)*
    ) => {
        #[doc = concat!("The layer of vanilla `", $vanilla, "`.")]
        pub struct $name;

        impl IsA<$name> for $name {}
        $( impl IsA<$ancestor> for $name {} )*
        $( impl Extends<$parent> for $name {} )?

        layers!(@layer [$($ancestor)* $name] [$name] $($children)*);
        layers!(@layer [$($ancestor)*] [$($parent)?] $($siblings)*);
    };
    ($($tree:tt)*) => {
        layers!(@layer [] [] $($tree)*);
    };
}

layers! {
    EntityLayer "Entity" {
        LivingLayer "LivingEntity" {
            MobLayer "Mob" {
                PathfinderLayer "PathfinderMob" {
                    AgeableLayer "AgeableMob" {
                        AnimalLayer "Animal" {
                            AbstractCowLayer "AbstractCow" {}
                        }
                    }
                    MonsterLayer "Monster" {
                        AbstractSkeletonLayer "AbstractSkeleton" {}
                    }
                }
            }
        }
        ProjectileLayer "Projectile" {
            ThrowableLayer "ThrowableProjectile" {
                ThrownPotionLayer "AbstractThrownPotion" {}
            }
            AbstractArrowLayer "AbstractArrow" {}
            HurtingProjectileLayer "AbstractHurtingProjectile" {
                FireballLayer "Fireball" {}
                AbstractWindChargeLayer "AbstractWindCharge" {}
            }
        }
        BlockAttachedLayer "BlockAttachedEntity" {}
        VehicleEntityLayer "VehicleEntity" {
            AbstractMinecartLayer "AbstractMinecart" {}
        }
        DisplayLayer "Display" {}
    }
}
