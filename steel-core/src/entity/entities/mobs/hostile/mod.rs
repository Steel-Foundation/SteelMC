//! Hostile entity implementations.
//!
//! Those mobs are aggressive creatures that attack players on sight.

/// Hostile blaze entity module.
pub mod blaze;
/// Hostile endermite entity module.
pub mod endermite;
pub use blaze::BlazeEntity;
pub use endermite::EndermiteEntity;

/// Hostile zombie family entity module.
pub mod zombie;
pub use zombie::{HuskEntity, ZombieEntity};
