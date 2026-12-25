use std::io::{Cursor, Result as IoResult};

use simdnbt::owned::NbtCompound;

use steel_utils::nbt::NbtNumeric;
use steel_utils::serial::{ReadFrom, WriteTo};
use steel_utils::{DowncastType, DowncastTypeKey};

use crate::particle_type::ParticleOptions;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PowerParticleOption {
    power: f32,
}

impl PowerParticleOption {
    #[must_use]
    pub const fn new(power: f32) -> Self {
        Self { power }
    }

    #[must_use]
    pub const fn power(&self) -> f32 {
        self.power
    }
}

// SAFETY: This Steel-owned key uniquely identifies the concrete particle payload.
unsafe impl DowncastType for PowerParticleOption {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:particle_options/power");
}

impl ParticleOptions for PowerParticleOption {
    fn read_network(data: &mut Cursor<&[u8]>) -> IoResult<Self> {
        Ok(Self::new(f32::read(data)?))
    }

    fn write_network(&self, writer: &mut Vec<u8>) -> IoResult<()> {
        self.power.write(writer)
    }

    fn from_nbt(nbt: &NbtCompound) -> Result<Self, String> {
        let power = match nbt.get("power") {
            Some(tag) => tag
                .codec_f32()
                .ok_or_else(|| "'power' value is not a number".to_owned())?,
            None => 1.0,
        };
        Ok(Self::new(power))
    }
}
