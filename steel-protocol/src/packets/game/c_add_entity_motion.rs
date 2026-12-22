use std::io::{Result, Write};

use glam::DVec3;

use steel_macros::ClientPacket;
use steel_registry::packets::play::C_ADD_ENTITY_MOTION;
use steel_utils::{codec::VarInt, serial::WriteTo};

use super::write_lp_vec3;

/// Adds an impulse to the velocity of an entity the receiving client simulates.
#[derive(ClientPacket, Clone, Debug)]
#[packet_id(Play = C_ADD_ENTITY_MOTION)]
pub struct CAddEntityMotion {
    pub entity_id: i32,
    /// Added velocity in blocks per tick.
    pub impulse: DVec3,
}

impl CAddEntityMotion {
    #[must_use]
    pub const fn new(entity_id: i32, impulse: DVec3) -> Self {
        Self { entity_id, impulse }
    }
}

impl WriteTo for CAddEntityMotion {
    fn write(&self, writer: &mut impl Write) -> Result<()> {
        VarInt(self.entity_id).write(writer)?;
        write_lp_vec3(writer, self.impulse)
    }
}
