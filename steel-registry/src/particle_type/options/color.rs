use std::io::{Cursor, Result as IoResult};

use simdnbt::owned::NbtCompound;

use steel_utils::serial::{ReadFrom, WriteTo};
use steel_utils::{ArgbColor, DowncastType, DowncastTypeKey};

use crate::particle_type::ParticleOptions;
use crate::particle_type::options::{get_tag, parse_argb_color};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColorParticleOption {
    color: ArgbColor,
}

impl ColorParticleOption {
    #[must_use]
    pub const fn new(color: ArgbColor) -> Self {
        Self { color }
    }

    #[must_use]
    pub const fn color(&self) -> ArgbColor {
        self.color
    }
}

// SAFETY: This Steel-owned key uniquely identifies the concrete particle payload.
unsafe impl DowncastType for ColorParticleOption {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:particle_options/color");
}

impl ParticleOptions for ColorParticleOption {
    fn read_network(data: &mut Cursor<&[u8]>) -> IoResult<Self> {
        Ok(Self::new(ArgbColor::read(data)?))
    }

    fn write_network(&self, writer: &mut Vec<u8>) -> IoResult<()> {
        self.color.write(writer)
    }

    fn from_nbt(nbt: &NbtCompound) -> Result<Self, String> {
        Ok(Self::new(ArgbColor::new(parse_argb_color(get_tag(
            nbt, "color",
        )?)?)))
    }
}
