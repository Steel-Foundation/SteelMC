use std::io::{Cursor, Result as IoResult};

use simdnbt::owned::NbtCompound;

use steel_utils::nbt::NbtNumeric;
use steel_utils::serial::{ReadFrom, WriteTo};
use steel_utils::{DowncastType, DowncastTypeKey};

use crate::particle_type::ParticleOptions;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BubbleColumnUpParticleOptions {
    pop_chance: f32,
}

impl BubbleColumnUpParticleOptions {
    #[must_use]
    pub const fn new(pop_chance: f32) -> Self {
        Self { pop_chance }
    }

    #[must_use]
    pub const fn pop_chance(&self) -> f32 {
        self.pop_chance
    }
}

// SAFETY: This Steel-owned key uniquely identifies the concrete particle payload.
unsafe impl DowncastType for BubbleColumnUpParticleOptions {
    const TYPE_KEY: DowncastTypeKey =
        DowncastTypeKey::new("steel:particle_options/bubble_column_up");
}

impl ParticleOptions for BubbleColumnUpParticleOptions {
    fn read_network(data: &mut Cursor<&[u8]>) -> IoResult<Self> {
        f32::read(data).map(Self::new)
    }

    fn write_network(&self, writer: &mut Vec<u8>) -> IoResult<()> {
        self.pop_chance.write(writer)
    }

    fn from_nbt(nbt: &NbtCompound) -> Result<Self, String> {
        let Some(tag) = nbt.get("pop_chance") else {
            return Ok(Self::new(0.0));
        };
        let pop_chance = tag
            .codec_f32()
            .ok_or_else(|| "'pop_chance' value is not a number".to_owned())?;
        if pop_chance.is_sign_negative() || !(0.0..=1.0).contains(&pop_chance) {
            return Err(format!(
                "Value must be within range [0.0;1.0]: {pop_chance:?}"
            ));
        }
        Ok(Self::new(pop_chance))
    }
}
