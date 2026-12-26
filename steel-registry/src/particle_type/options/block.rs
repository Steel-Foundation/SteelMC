use std::io::{Cursor, Error, Result as IoResult};

use simdnbt::owned::NbtCompound;

use steel_utils::codec::VarInt;
use steel_utils::serial::{ReadFrom, WriteTo};
use steel_utils::{BlockStateId, DowncastType, DowncastTypeKey};

use crate::particle_type::ParticleOptions;
use crate::particle_type::options::{get_tag, parse_identifier};
use crate::{REGISTRY, RegistryExt};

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
    fn read_network(data: &mut Cursor<&[u8]>) -> IoResult<Self> {
        let id = VarInt::read(data)?.0;
        let id = u16::try_from(id)
            .map_err(|_| Error::other(format!("Block state id out of range: {id}")))?;
        let state = BlockStateId(id);
        if REGISTRY.blocks.by_state_id(state).is_none() {
            return Err(Error::other(format!("Unknown block state id: {id}")));
        }
        Ok(Self::new(state))
    }

    fn write_network(&self, writer: &mut Vec<u8>) -> IoResult<()> {
        if REGISTRY.blocks.by_state_id(self.state).is_none() {
            return Err(Error::other(format!(
                "Unknown block state id: {}",
                self.state.0
            )));
        }
        self.state.write(writer)
    }

    fn from_nbt(nbt: &NbtCompound) -> Result<Self, String> {
        let tag = get_tag(nbt, "block_state")?;

        // Just id
        if let Some(name) = tag.string() {
            let id = parse_identifier(&name.to_str())?;
            let block = REGISTRY.blocks.by_key(&id).ok_or_else(|| {
                format!(
                    "'id': Unknown registry key in ResourceKey[minecraft:root / minecraft:block]: {id}"
                )
            })?;
            return Ok(Self::new(block.default_state()));
        }

        // Map{id: string, properties:{...}}
        let compound = tag.compound().ok_or_else(|| {
            "Failed to parse 'block_state'. It need to be a a String or a Map".to_owned()
        })?;

        let id_str = get_tag(compound, "id")?
            .string()
            .ok_or_else(|| "'id' value is not a string".to_owned())?
            .to_str();
        let id = parse_identifier(&id_str)?;
        let block = REGISTRY.blocks.by_key(&id).ok_or_else(|| {
            format!(
                "'id': Unknown registry key in ResourceKey[minecraft:root / minecraft:block]: {id}"
            )
        })?;

        let mut state = block.default_state();
        if let Some(properties) = compound.compound("properties") {
            for property in block.properties {
                let name = property.get_name();
                let Some(value) = properties.string(name) else {
                    continue;
                };

                state = REGISTRY
                    .blocks
                    .try_set_property_by_name(state, name, &value.to_str())
                    .unwrap_or(state);
            }
        }

        Ok(Self::new(state))
    }
}
