//! Vanilla entity layers and their shared behavior and property presets.

pub(crate) mod ageable;
pub(crate) mod animal;
pub(crate) mod block_attached;
pub mod display;
pub mod entity;
pub(super) mod hierarchy;
pub(crate) mod living_entity;
pub(crate) mod mob;
pub(crate) mod monster;
pub(crate) mod neutral_mob;
pub mod projectile;
pub(crate) mod props;

pub use crate::entity::entities::objects::vehicles::{abstract_minecart, vehicle_entity};
pub use hierarchy::*;
