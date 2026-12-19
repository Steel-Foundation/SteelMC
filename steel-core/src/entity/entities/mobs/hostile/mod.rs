//! Hostile mobs.

mod blaze;
mod endermite;
pub(crate) mod skeleton;

pub use blaze::BlazeEntity;
pub use endermite::EndermiteEntity;
pub use skeleton::{
    BoggedEntity, ParchedEntity, SkeletonEntity, StrayEntity, WitherSkeletonEntity,
};
