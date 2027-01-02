use std::io::{Cursor, Result as IoResult};

use simdnbt::owned::NbtCompound;

use steel_utils::serial::{ReadFrom, WriteTo};
use steel_utils::{DowncastType, DowncastTypeKey, RgbColor};

use crate::particle_type::ParticleOptions;
use crate::particle_type::options::{
    MAX_SCALE, MIN_SCALE, combine_fields, get_tag, parse_rgb_color, parse_scale,
};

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
            scale: scale.clamp(MIN_SCALE, MAX_SCALE),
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
    fn read_network(data: &mut Cursor<&[u8]>) -> IoResult<Self> {
        Ok(Self::new(RgbColor::read(data)?, f32::read(data)?))
    }

    fn write_network(&self, writer: &mut Vec<u8>) -> IoResult<()> {
        self.color.write(writer)?;
        self.scale.write(writer)
    }

    fn from_nbt(nbt: &NbtCompound) -> Result<Self, String> {
        let color = get_tag(nbt, "color").and_then(parse_rgb_color);
        let (color, scale) = combine_fields(color, parse_scale(nbt))?;

        Ok(Self::new(RgbColor::new(color), scale))
    }
}
