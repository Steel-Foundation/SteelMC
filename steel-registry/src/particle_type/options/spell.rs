use std::io::{Cursor, Result as IoResult};

use simdnbt::owned::NbtCompound;

use steel_utils::nbt::NbtNumeric;
use steel_utils::serial::{ReadFrom, WriteTo};
use steel_utils::{DowncastType, DowncastTypeKey, RgbColor};

use crate::particle_type::ParticleOptions;
use crate::particle_type::options::parse_rgb_color;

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
    fn read_network(data: &mut Cursor<&[u8]>) -> IoResult<Self> {
        Ok(Self::new(RgbColor::read(data)?, f32::read(data)?))
    }

    fn write_network(&self, writer: &mut Vec<u8>) -> IoResult<()> {
        self.color.write(writer)?;
        self.power.write(writer)
    }

    fn from_nbt(nbt: &NbtCompound) -> Result<Self, String> {
        let color = nbt.get("color").map_or(Ok(-1), parse_rgb_color)?;
        let power = nbt.get("power").map_or(Ok(1.0), |tag| {
            tag.codec_f32()
                .ok_or_else(|| "'power' value is not a number".to_owned())
        })?;

        Ok(Self::new(RgbColor::new(color), power))
    }
}
