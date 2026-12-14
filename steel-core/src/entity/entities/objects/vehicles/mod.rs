//! Vehicle entities.

pub mod abstract_minecart;
mod chest_minecart;
mod furnace_minecart;
mod minecart;
mod minecart_behavior;
mod spawner_minecart;
mod tnt_minecart;
pub mod vehicle_entity;

pub use abstract_minecart::{AbstractMinecart, AbstractMinecartBase, AbstractMinecartProps};
pub(crate) use abstract_minecart::{CreateMinecartError, create_minecart};
pub use chest_minecart::ChestMinecartEntity;
pub use furnace_minecart::FurnaceMinecartEntity;
pub use minecart::MinecartEntity;
pub use minecart_behavior::MinecartBehavior;
pub use spawner_minecart::SpawnerMinecartEntity;
pub use tnt_minecart::TntMinecartEntity;
pub use vehicle_entity::Vehicle;

#[cfg(test)]
#[path = "tests/support.rs"]
pub(in crate::entity) mod test_support;
