//! Passive entity implementations.

mod abstract_cow;
/// Those mobs are passive creatures that run away when attacked by a player.
mod chicken;
pub(crate) mod cow;
mod mooshroom;
mod pig;
mod sheep;
mod squid;

pub use chicken::ChickenEntity;
pub use cow::CowEntity;
pub use mooshroom::MushroomCowEntity;
pub use pig::PigEntity;
pub use sheep::SheepEntity;
pub use squid::SquidEntity;
