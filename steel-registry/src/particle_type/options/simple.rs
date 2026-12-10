use std::io::Cursor;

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
    fn read_network(_data: &mut Cursor<&[u8]>) -> std::io::Result<Self> {
        Ok(Self)
    }

    fn write_network(&self, _writer: &mut Vec<u8>) -> std::io::Result<()> {
        Ok(())
    }

    fn from_nbt(_nbt: &NbtCompound) -> Result<Self, String> {
        Ok(Self)
    }
}
