use std::io::{Cursor, Result as IoResult};

use simdnbt::owned::NbtCompound;

use steel_utils::nbt::NbtNumeric;
use steel_utils::serial::{ReadFrom, WriteTo};
use steel_utils::{DowncastType, DowncastTypeKey};

use crate::particle_type::ParticleOptions;
use crate::particle_type::options::get_tag;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WaterCurrentDownParticleOptions {
    radius: f32,
}

impl WaterCurrentDownParticleOptions {
    #[must_use]
    pub const fn new(radius: f32) -> Self {
        Self { radius }
    }

    #[must_use]
    pub const fn radius(&self) -> f32 {
        self.radius
    }
}

// SAFETY: This Steel-owned key uniquely identifies the concrete particle payload.
unsafe impl DowncastType for WaterCurrentDownParticleOptions {
    const TYPE_KEY: DowncastTypeKey =
        DowncastTypeKey::new("steel:particle_options/water_current_down");
}

impl ParticleOptions for WaterCurrentDownParticleOptions {
    fn read_network(data: &mut Cursor<&[u8]>) -> IoResult<Self> {
        f32::read(data).map(Self::new)
    }

    fn write_network(&self, writer: &mut Vec<u8>) -> IoResult<()> {
        self.radius.write(writer)
    }

    fn from_nbt(nbt: &NbtCompound) -> Result<Self, String> {
        let radius = get_tag(nbt, "radius")?
            .codec_f32()
            .ok_or_else(|| "'radius' value is not a number".to_owned())?;
        if !radius.is_finite() || radius.is_sign_negative() {
            return Err(format!("Value must be non-negative: {radius:?}"));
        }
        Ok(Self::new(radius))
    }
}
