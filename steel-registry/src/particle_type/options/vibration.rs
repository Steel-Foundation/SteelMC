use std::io::{Cursor, Result as IoResult};

use simdnbt::owned::{NbtCompound, NbtTag};

use steel_utils::codec::VarInt;
use steel_utils::nbt::{NbtNumeric, nbt_collection_values};
use steel_utils::serial::{ReadFrom, WriteTo};
use steel_utils::{BlockPos, DowncastType, DowncastTypeKey};

use crate::particle_type::ParticleOptions;
use crate::particle_type::options::{
    ListError, combine_fields, get_tag, parse_float, parse_identifier, parse_int, tag_snbt,
};
use crate::position_source::{BlockPositionSource, PositionSource};
use crate::{REGISTRY, RegistryExt, vanilla_position_source_types};

const UUID_INT_COUNT: usize = (u128::BITS / i32::BITS) as usize;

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
        let destination = get_tag(nbt, "destination").and_then(parse_destination);
        let arrival_in_ticks = get_tag(nbt, "arrival_in_ticks").and_then(parse_int);
        let (destination, arrival_in_ticks) = combine_fields(destination, arrival_in_ticks)?;
        Ok(Self::new(destination, arrival_in_ticks))
    }
}

fn parse_destination(tag: &NbtTag) -> Result<PositionSource, String> {
    let dest = tag
        .compound()
        .ok_or_else(|| format!("Not a map: {}", tag_snbt(tag)))?;
    let type_str = get_tag(dest, "type")?
        .string()
        .ok_or_else(|| "Not a string".to_owned())?;
    let id = parse_identifier(&type_str.to_str())?;
    let source_type = REGISTRY.position_source_types.by_key(&id).ok_or_else(|| {
        format!(
            "Unknown registry key in ResourceKey[minecraft:root / minecraft:position_source_type]: {id}"
        )
    })?;

    if source_type.key == vanilla_position_source_types::ENTITY.key {
        return Err(entity_destination_error(dest));
    }

    let [x, y, z] = parse_int_stream(get_tag(dest, "pos")?).map_err(|error| error.message)?;
    Ok(PositionSource::new(
        &vanilla_position_source_types::BLOCK,
        BlockPositionSource::new(BlockPos::new(x, y, z)),
    ))
}

fn entity_destination_error(dest: &NbtCompound) -> String {
    const FORBIDDEN: &str = "Entity position sources are not allowed";
    let entity = get_tag(dest, "source_entity")
        .map_err(|message| ListError {
            message,
            has_partial: false,
        })
        .and_then(parse_int_stream::<UUID_INT_COUNT>);
    let has_source = entity
        .as_ref()
        .map_or_else(|error| error.has_partial, |_| true);
    let offset = dest.get("y_offset").map_or(Ok(0.0), parse_float);

    // The safe codec also rejects a partial entity destination with a usable UUID.
    match combine_fields(entity.map_err(|error| error.message), offset) {
        Ok(_) => FORBIDDEN.to_owned(),
        Err(message) if has_source => format!("{message}; {FORBIDDEN}"),
        Err(message) => message,
    }
}

fn parse_int_stream<const N: usize>(tag: &NbtTag) -> Result<[i32; N], ListError> {
    let values = nbt_collection_values(tag).ok_or_else(|| ListError {
        message: "Not a list".to_owned(),
        has_partial: false,
    })?;
    let ints = values
        .iter()
        .map(NbtNumeric::codec_i32)
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| ListError {
            message: format!("Some elements are not ints: {}", tag_snbt(tag)),
            has_partial: false,
        })?;
    ints.try_into().map_err(|ints: Vec<i32>| ListError {
        message: format!("Input is not a list of {N} ints"),
        has_partial: ints.len() > N,
    })
}
