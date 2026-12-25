use std::io::{Cursor, Result as IoResult};

use simdnbt::owned::NbtCompound;

use steel_utils::nbt::NbtNumeric;
use steel_utils::serial::{ReadFrom, WriteTo};
use steel_utils::{DowncastType, DowncastTypeKey};

use crate::particle_type::ParticleOptions;
use crate::particle_type::options::get_tag;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GeyserBaseParticleOptions {
    water_blocks: i32,
    burst_impulse_base: f32,
}

impl GeyserBaseParticleOptions {
    #[must_use]
    pub const fn new(water_blocks: i32, burst_impulse_base: f32) -> Self {
        Self {
            water_blocks,
            burst_impulse_base,
        }
    }

    #[must_use]
    pub const fn water_blocks(&self) -> i32 {
        self.water_blocks
    }

    #[must_use]
    pub const fn burst_impulse_base(&self) -> f32 {
        self.burst_impulse_base
    }
}

// SAFETY: This Steel-owned key uniquely identifies the concrete particle payload.
unsafe impl DowncastType for GeyserBaseParticleOptions {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:particle_options/geyser_base");
}

impl ParticleOptions for GeyserBaseParticleOptions {
    fn read_network(data: &mut Cursor<&[u8]>) -> IoResult<Self> {
        Ok(Self::new(i32::read(data)?, f32::read(data)?))
    }

    fn write_network(&self, writer: &mut Vec<u8>) -> IoResult<()> {
        self.water_blocks.write(writer)?;
        self.burst_impulse_base.write(writer)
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

        let tag = get_tag(nbt, "burst_impulse_base")?;
        let burst_impulse_base = tag
            .codec_f32()
            .ok_or_else(|| "'burst_impulse_base' value is not a number".to_owned())?;

        Ok(Self::new(water_blocks, burst_impulse_base))
    }
}
