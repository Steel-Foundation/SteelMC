//! Hostile mobs.

// TODO: Implement `Frostbite` once the zombie family exists.

mod blaze;
mod enderman;
mod endermite;
pub(crate) mod skeleton;

pub use blaze::BlazeEntity;
pub use enderman::EndermanEntity;
pub use endermite::EndermiteEntity;
pub use skeleton::{
    BoggedEntity, ParchedEntity, SkeletonEntity, StrayEntity, WitherSkeletonEntity,
};
