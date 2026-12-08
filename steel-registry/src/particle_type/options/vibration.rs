use crate::particle_type::ParticleOptions;
use crate::position_source::PositionSource;
use simdnbt::owned::NbtCompound;
use std::io::Cursor;
use steel_utils::codec::VarInt;
use steel_utils::serial::{ReadFrom, WriteTo};
use steel_utils::{DowncastType, DowncastTypeKey};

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
    fn read_network(data: &mut Cursor<&[u8]>) -> std::io::Result<Self> {
        Ok(Self::new(
            PositionSource::read(data)?,
            VarInt::read(data)?.0,
        ))
    }

    fn write_network(&self, writer: &mut Vec<u8>) -> std::io::Result<()> {
        self.destination.write(writer)?;
        VarInt(self.arrival_in_ticks).write(writer)
    }

    fn from_nbt(nbt: &NbtCompound) -> Result<Self, String> {
        todo!()
    }
}
