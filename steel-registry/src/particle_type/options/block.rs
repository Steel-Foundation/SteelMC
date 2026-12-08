use crate::REGISTRY;
use crate::particle_type::ParticleOptions;
use simdnbt::owned::NbtCompound;
use std::io::{Cursor, Error};
use steel_utils::codec::VarInt;
use steel_utils::serial::{ReadFrom, WriteTo};
use steel_utils::{BlockStateId, DowncastType, DowncastTypeKey};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockParticleOption {
    state: BlockStateId,
}

impl BlockParticleOption {
    #[must_use]
    pub const fn new(state: BlockStateId) -> Self {
        Self { state }
    }

    #[must_use]
    pub const fn state(&self) -> BlockStateId {
        self.state
    }
}

// SAFETY: This Steel-owned key uniquely identifies the concrete particle payload.
unsafe impl DowncastType for BlockParticleOption {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:particle_options/block");
}

impl ParticleOptions for BlockParticleOption {
    fn read_network(data: &mut Cursor<&[u8]>) -> std::io::Result<Self> {
        let id = VarInt::read(data)?.0;
        let id = u16::try_from(id)
            .map_err(|_| Error::other(format!("Block state id out of range: {id}")))?;
        let state = BlockStateId(id);
        if REGISTRY.blocks.by_state_id(state).is_none() {
            return Err(Error::other(format!("Unknown block state id: {id}")));
        }
        Ok(Self::new(state))
    }

    fn write_network(&self, writer: &mut Vec<u8>) -> std::io::Result<()> {
        if REGISTRY.blocks.by_state_id(self.state).is_none() {
            return Err(Error::other(format!(
                "Unknown block state id: {}",
                self.state.0
            )));
        }
        self.state.write(writer)
    }

    fn from_nbt(nbt: &NbtCompound) -> Result<Self, String> {
        todo!()
    }
}
