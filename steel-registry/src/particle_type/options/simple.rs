use std::io::{Cursor, Result as IoResult};

use simdnbt::owned::NbtCompound;

use steel_utils::{DowncastType, DowncastTypeKey};

use crate::particle_type::ParticleOptions;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SimpleParticleOptions;

// SAFETY: This Steel-owned key uniquely identifies the concrete particle payload.
unsafe impl DowncastType for SimpleParticleOptions {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:particle_options/simple");
}

impl ParticleOptions for SimpleParticleOptions {
    fn read_network(_data: &mut Cursor<&[u8]>) -> IoResult<Self> {
        Ok(Self)
    }

    fn write_network(&self, _writer: &mut Vec<u8>) -> IoResult<()> {
        Ok(())
    }

    fn from_nbt(_nbt: &NbtCompound) -> Result<Self, String> {
        Ok(Self)
    }
}
