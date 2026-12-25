use std::io::{Cursor, Result as IoResult};

use simdnbt::owned::NbtCompound;

use steel_utils::nbt::NbtNumeric;
use steel_utils::serial::{ReadFrom, WriteTo};
use steel_utils::{DowncastType, DowncastTypeKey};

use crate::particle_type::ParticleOptions;
use crate::particle_type::options::get_tag;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GeyserParticleOptions {
    water_blocks: i32,
}

impl GeyserParticleOptions {
    #[must_use]
    pub const fn new(water_blocks: i32) -> Self {
        Self { water_blocks }
    }

    #[must_use]
    pub const fn water_blocks(&self) -> i32 {
        self.water_blocks
    }
}

// SAFETY: This Steel-owned key uniquely identifies the concrete particle payload.
unsafe impl DowncastType for GeyserParticleOptions {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:particle_options/geyser");
}

impl ParticleOptions for GeyserParticleOptions {
    fn read_network(data: &mut Cursor<&[u8]>) -> IoResult<Self> {
        Ok(Self::new(i32::read(data)?))
    }

    fn write_network(&self, writer: &mut Vec<u8>) -> IoResult<()> {
        self.water_blocks.write(writer)
    }

    fn from_nbt(nbt: &NbtCompound) -> Result<Self, String> {
        let tag = get_tag(nbt, "water_blocks")?;
        let water_blocks = tag
            .codec_i32()
            .ok_or_else(|| "'water_blocks' value is not a number".to_owned())?;

        if water_blocks <= 0 {
            return Err(format!(
                "'water_blocks' value must be positive: {water_blocks}"
            ));
        }

        Ok(Self::new(water_blocks))
    }
}
