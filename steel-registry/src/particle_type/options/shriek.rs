use std::io::{Cursor, Result as IoResult};

use simdnbt::owned::NbtCompound;

use steel_utils::codec::VarInt;
use steel_utils::nbt::NbtNumeric;
use steel_utils::serial::{ReadFrom, WriteTo};
use steel_utils::{DowncastType, DowncastTypeKey};

use crate::particle_type::ParticleOptions;
use crate::particle_type::options::get_tag;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShriekParticleOption {
    delay: i32,
}

impl ShriekParticleOption {
    #[must_use]
    pub const fn new(delay: i32) -> Self {
        Self { delay }
    }

    #[must_use]
    pub const fn delay(&self) -> i32 {
        self.delay
    }
}

// SAFETY: This Steel-owned key uniquely identifies the concrete particle payload.
unsafe impl DowncastType for ShriekParticleOption {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:particle_options/shriek");
}

impl ParticleOptions for ShriekParticleOption {
    fn read_network(data: &mut Cursor<&[u8]>) -> IoResult<Self> {
        Ok(Self::new(VarInt::read(data)?.0))
    }

    fn write_network(&self, writer: &mut Vec<u8>) -> IoResult<()> {
        VarInt(self.delay).write(writer)
    }

    fn from_nbt(nbt: &NbtCompound) -> Result<Self, String> {
        let tag = get_tag(nbt, "delay")?;
        let delay = tag
            .codec_i32()
            .ok_or_else(|| "'delay' value is not a number".to_owned())?;
        Ok(Self::new(delay))
    }
}
