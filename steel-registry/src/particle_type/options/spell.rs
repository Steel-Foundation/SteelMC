use crate::particle_type::ParticleOptions;
use simdnbt::owned::NbtCompound;
use std::io::Cursor;
use steel_utils::serial::{ReadFrom, WriteTo};
use steel_utils::{DowncastType, DowncastTypeKey, RgbColor};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpellParticleOption {
    color: RgbColor,
    power: f32,
}

impl SpellParticleOption {
    #[must_use]
    pub const fn new(color: RgbColor, power: f32) -> Self {
        Self { color, power }
    }

    #[must_use]
    pub const fn color(&self) -> RgbColor {
        self.color
    }

    #[must_use]
    pub const fn power(&self) -> f32 {
        self.power
    }
}

// SAFETY: This Steel-owned key uniquely identifies the concrete particle payload.
unsafe impl DowncastType for SpellParticleOption {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:particle_options/spell");
}

impl ParticleOptions for SpellParticleOption {
    fn read_network(data: &mut Cursor<&[u8]>) -> std::io::Result<Self> {
        Ok(Self::new(RgbColor::read(data)?, f32::read(data)?))
    }

    fn write_network(&self, writer: &mut Vec<u8>) -> std::io::Result<()> {
        self.color.write(writer)?;
        self.power.write(writer)
    }

    fn from_nbt(nbt: &NbtCompound) -> Result<Self, String> {
        todo!()
    }
}
