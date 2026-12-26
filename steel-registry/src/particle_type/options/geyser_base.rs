use std::io::{Cursor, Result as IoResult};

use simdnbt::owned::NbtCompound;

use steel_utils::serial::{ReadFrom, WriteTo};
use steel_utils::{DowncastType, DowncastTypeKey};

use crate::particle_type::ParticleOptions;
use crate::particle_type::options::{combine_fields, get_tag, parse_float, parse_positive_int};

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
        let water_blocks = get_tag(nbt, "water_blocks").and_then(parse_positive_int);
        let burst_impulse_base = get_tag(nbt, "burst_impulse_base").and_then(parse_float);
        let (water_blocks, burst_impulse_base) = combine_fields(water_blocks, burst_impulse_base)?;

        Ok(Self::new(water_blocks, burst_impulse_base))
    }
}
