use std::io::{Cursor, Result as IoResult};

use glam::DVec3;
use simdnbt::owned::NbtCompound;

use steel_utils::codec::VarInt;
use steel_utils::serial::{ReadFrom, WriteTo};
use steel_utils::{DowncastType, DowncastTypeKey, RgbColor};

use crate::particle_type::ParticleOptions;
use crate::particle_type::options::{
    combine_fields, get_tag, parse_dvec3, parse_positive_int, parse_rgb_color,
};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrailParticleOption {
    target: DVec3,
    color: RgbColor,
    duration: i32,
}

impl TrailParticleOption {
    #[must_use]
    pub const fn new(target: DVec3, color: RgbColor, duration: i32) -> Self {
        Self {
            target,
            color,
            duration,
        }
    }

    #[must_use]
    pub const fn target(&self) -> DVec3 {
        self.target
    }

    #[must_use]
    pub const fn color(&self) -> RgbColor {
        self.color
    }

    #[must_use]
    pub const fn duration(&self) -> i32 {
        self.duration
    }
}

// SAFETY: This Steel-owned key uniquely identifies the concrete particle payload.
unsafe impl DowncastType for TrailParticleOption {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:particle_options/trail");
}

impl ParticleOptions for TrailParticleOption {
    fn read_network(data: &mut Cursor<&[u8]>) -> IoResult<Self> {
        Ok(Self::new(
            DVec3::read(data)?,
            RgbColor::read(data)?,
            VarInt::read(data)?.0,
        ))
    }

    fn write_network(&self, writer: &mut Vec<u8>) -> IoResult<()> {
        self.target.write(writer)?;
        self.color.write(writer)?;
        VarInt(self.duration).write(writer)
    }

    fn from_nbt(nbt: &NbtCompound) -> Result<Self, String> {
        let target = get_tag(nbt, "target").and_then(parse_dvec3);
        let color = get_tag(nbt, "color").and_then(parse_rgb_color);
        let duration = get_tag(nbt, "duration").and_then(parse_positive_int);
        let ((target, color), duration) = combine_fields(combine_fields(target, color), duration)?;

        Ok(Self::new(target, RgbColor::new(color), duration))
    }
}
