use crate::particle_type::ParticleOptions;
use simdnbt::owned::NbtCompound;
use std::io::Cursor;
use steel_utils::serial::{ReadFrom, WriteTo};
use steel_utils::{DowncastType, DowncastTypeKey, RgbColor};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DustParticleOptions {
    color: RgbColor,
    scale: f32,
}

impl DustParticleOptions {
    #[must_use]
    pub const fn new(color: RgbColor, scale: f32) -> Self {
        Self {
            color,
            scale: scale.clamp(0.01, 4.0),
        }
    }

    #[must_use]
    pub const fn color(&self) -> RgbColor {
        self.color
    }

    #[must_use]
    pub const fn scale(&self) -> f32 {
        self.scale
    }
}

// SAFETY: This Steel-owned key uniquely identifies the concrete particle payload.
unsafe impl DowncastType for DustParticleOptions {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:particle_options/dust");
}

impl ParticleOptions for DustParticleOptions {
    fn read_network(data: &mut Cursor<&[u8]>) -> std::io::Result<Self> {
        Ok(Self::new(RgbColor::read(data)?, f32::read(data)?))
    }

    fn write_network(&self, writer: &mut Vec<u8>) -> std::io::Result<()> {
        self.color.write(writer)?;
        self.scale.write(writer)
    }

    fn from_nbt(nbt: &NbtCompound) -> Result<Self, String> {
        todo!()
    }
}
