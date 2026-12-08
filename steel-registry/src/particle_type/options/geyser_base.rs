use crate::particle_type::ParticleOptions;
use simdnbt::owned::NbtCompound;
use std::io::Cursor;
use steel_utils::serial::{ReadFrom, WriteTo};
use steel_utils::{DowncastType, DowncastTypeKey};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GeyserBaseParticleOptions {
    water_blocks: i32,
    burst_impulse_base: f32,
}

impl GeyserBaseParticleOptions {
    #[must_use]
    pub const fn new(water_blocks: i32, burst_impulse_base: f32) -> Self {
        Self {
            water_blocks,
            burst_impulse_base,
        }
    }

    #[must_use]
    pub const fn water_blocks(&self) -> i32 {
        self.water_blocks
    }

    #[must_use]
    pub const fn burst_impulse_base(&self) -> f32 {
        self.burst_impulse_base
    }
}

// SAFETY: This Steel-owned key uniquely identifies the concrete particle payload.
unsafe impl DowncastType for GeyserBaseParticleOptions {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:particle_options/geyser_base");
}

impl ParticleOptions for GeyserBaseParticleOptions {
    fn read_network(data: &mut Cursor<&[u8]>) -> std::io::Result<Self> {
        Ok(Self::new(i32::read(data)?, f32::read(data)?))
    }

    fn write_network(&self, writer: &mut Vec<u8>) -> std::io::Result<()> {
        self.water_blocks.write(writer)?;
        self.burst_impulse_base.write(writer)
    }

    fn from_nbt(nbt: &NbtCompound) -> Result<Self, String> {
        todo!()
    }
}
