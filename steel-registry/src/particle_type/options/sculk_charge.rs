use std::io::{Cursor, Result as IoResult};

use simdnbt::owned::NbtCompound;

use steel_utils::nbt::NbtNumeric;
use steel_utils::serial::{ReadFrom, WriteTo};
use steel_utils::{DowncastType, DowncastTypeKey};

use crate::particle_type::ParticleOptions;
use crate::particle_type::options::get_tag;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SculkChargeParticleOptions {
    roll: f32,
}

impl SculkChargeParticleOptions {
    #[must_use]
    pub const fn new(roll: f32) -> Self {
        Self { roll }
    }

    #[must_use]
    pub const fn roll(&self) -> f32 {
        self.roll
    }
}

// SAFETY: This Steel-owned key uniquely identifies the concrete particle payload.
unsafe impl DowncastType for SculkChargeParticleOptions {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:particle_options/sculk_charge");
}

impl ParticleOptions for SculkChargeParticleOptions {
    fn read_network(data: &mut Cursor<&[u8]>) -> IoResult<Self> {
        Ok(Self::new(f32::read(data)?))
    }

    fn write_network(&self, writer: &mut Vec<u8>) -> IoResult<()> {
        self.roll.write(writer)
    }

    fn from_nbt(nbt: &NbtCompound) -> Result<Self, String> {
        let tag = get_tag(nbt, "roll")?;
        let roll = tag
            .codec_f32()
            .ok_or_else(|| "'roll' value is not a number".to_owned())?;
        Ok(Self::new(roll))
    }
}
