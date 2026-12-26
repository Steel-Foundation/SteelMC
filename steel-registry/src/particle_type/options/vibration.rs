use std::io::{Cursor, Result as IoResult};

use simdnbt::owned::NbtCompound;

use steel_utils::codec::VarInt;
use steel_utils::nbt::{NbtNumeric, nbt_collection_values};
use steel_utils::serial::{ReadFrom, WriteTo};
use steel_utils::{BlockPos, DowncastType, DowncastTypeKey};

use crate::particle_type::ParticleOptions;
use crate::particle_type::options::{get_tag, parse_identifier};
use crate::position_source::{BlockPositionSource, PositionSource};
use crate::{REGISTRY, RegistryExt, vanilla_position_source_types};

#[derive(Debug, Clone, PartialEq)]
pub struct VibrationParticleOption {
    destination: PositionSource,
    arrival_in_ticks: i32,
}

impl VibrationParticleOption {
    #[must_use]
    pub const fn new(destination: PositionSource, arrival_in_ticks: i32) -> Self {
        Self {
            destination,
            arrival_in_ticks,
        }
    }

    #[must_use]
    pub const fn destination(&self) -> &PositionSource {
        &self.destination
    }

    #[must_use]
    pub const fn arrival_in_ticks(&self) -> i32 {
        self.arrival_in_ticks
    }
}

// SAFETY: This Steel-owned key uniquely identifies the concrete particle payload.
unsafe impl DowncastType for VibrationParticleOption {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:particle_options/vibration");
}

impl ParticleOptions for VibrationParticleOption {
    fn read_network(data: &mut Cursor<&[u8]>) -> IoResult<Self> {
        Ok(Self::new(
            PositionSource::read(data)?,
            VarInt::read(data)?.0,
        ))
    }

    fn write_network(&self, writer: &mut Vec<u8>) -> IoResult<()> {
        self.destination.write(writer)?;
        VarInt(self.arrival_in_ticks).write(writer)
    }

    fn from_nbt(nbt: &NbtCompound) -> Result<Self, String> {
        let dest = get_tag(nbt, "destination")?
            .compound()
            .ok_or_else(|| "'destination' is not a map".to_owned())?;

        let type_str = get_tag(dest, "type")?
            .string()
            .ok_or("'type' is not a string".to_owned())?
            .to_string();

        let id = parse_identifier(&type_str)?;

        let source_type = REGISTRY
            .position_source_types
            .by_key(&id)
            .ok_or_else(|| {
                format!(
                    "Unknown registry key in ResourceKey[minecraft:root / minecraft:position_source_type]: {id}"
                )
            })?;

        // SAFE_POSITION_SOURCE_CODEC rejects entity position sources
        if source_type.key == vanilla_position_source_types::ENTITY.key {
            return Err("Entity position sources are not allowed".to_owned());
        }

        let pos_tag = get_tag(dest, "pos")?;
        let values =
            nbt_collection_values(pos_tag).ok_or_else(|| "'pos' is not a list".to_owned())?;
        if values.len() != 3 {
            return Err(format!("'pos' must have 3 elements, got {}", values.len()));
        }

        let x = values[0]
            .codec_i32()
            .ok_or_else(|| "Index 0 of 'pos' is not a number".to_owned())?;
        let y = values[1]
            .codec_i32()
            .ok_or_else(|| "Index 0 of 'pos' is not a number".to_owned())?;
        let z = values[2]
            .codec_i32()
            .ok_or_else(|| "Index 0 of 'pos' is not a number".to_owned())?;

        let destination = PositionSource::new(
            &vanilla_position_source_types::BLOCK,
            BlockPositionSource::new(BlockPos::new(x, y, z)),
        );

        let arrival_in_ticks = get_tag(nbt, "arrival_in_ticks")?
            .codec_i32()
            .ok_or_else(|| "'arrival_in_ticks' value is not a number".to_owned())?;

        Ok(Self::new(destination, arrival_in_ticks))
    }
}
