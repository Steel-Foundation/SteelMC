//! Skeleton family entity implementations.

pub(crate) mod abstract_skeleton;
mod bogged;
mod parched;
#[expect(
    clippy::module_inception,
    reason = "the inner module is the vanilla Skeleton class inside the skeleton family module"
)]
mod skeleton;
mod stray;
mod wither_skeleton;

pub use bogged::BoggedEntity;
pub use parched::ParchedEntity;
pub use skeleton::SkeletonEntity;
pub use stray::StrayEntity;
pub use wither_skeleton::WitherSkeletonEntity;
