use std::io::{Cursor, Result as IoResult};

use simdnbt::owned::NbtCompound;

use steel_utils::serial::{ReadFrom, WriteTo};
use steel_utils::{DowncastType, DowncastTypeKey, RgbColor};

use crate::particle_type::ParticleOptions;
use crate::particle_type::options::{
    MAX_SCALE, MIN_SCALE, combine_fields, get_tag, parse_rgb_color, parse_scale,
};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DustColorTransitionOptions {
    from_color: RgbColor,
    to_color: RgbColor,
    scale: f32,
}

impl DustColorTransitionOptions {
    #[must_use]
    pub const fn new(from_color: RgbColor, to_color: RgbColor, scale: f32) -> Self {
        Self {
            from_color,
            to_color,
            scale: scale.clamp(MIN_SCALE, MAX_SCALE),
        }
    }

    #[must_use]
    pub const fn source_color(&self) -> RgbColor {
        self.from_color
    }

    #[must_use]
    pub const fn target_color(&self) -> RgbColor {
        self.to_color
    }

    #[must_use]
    pub const fn scale(&self) -> f32 {
        self.scale
    }
}

// SAFETY: This Steel-owned key uniquely identifies the concrete particle payload.
unsafe impl DowncastType for DustColorTransitionOptions {
    const TYPE_KEY: DowncastTypeKey =
        DowncastTypeKey::new("steel:particle_options/dust_color_transition");
}

impl ParticleOptions for DustColorTransitionOptions {
    fn read_network(data: &mut Cursor<&[u8]>) -> IoResult<Self> {
        Ok(Self::new(
            RgbColor::read(data)?,
            RgbColor::read(data)?,
            f32::read(data)?,
        ))
    }

    fn write_network(&self, writer: &mut Vec<u8>) -> IoResult<()> {
        self.from_color.write(writer)?;
        self.to_color.write(writer)?;
        self.scale.write(writer)
    }

    fn from_nbt(nbt: &NbtCompound) -> Result<Self, String> {
        let from_color = get_tag(nbt, "from_color").and_then(parse_rgb_color);
        let to_color = get_tag(nbt, "to_color").and_then(parse_rgb_color);
        let ((from_color, to_color), scale) =
            combine_fields(combine_fields(from_color, to_color), parse_scale(nbt))?;

        Ok(Self::new(
            RgbColor::new(from_color),
            RgbColor::new(to_color),
            scale,
        ))
    }
}
