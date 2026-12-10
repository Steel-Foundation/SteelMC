use crate::particle_type::ParticleOptions;
use crate::particle_type::options::{get_tag, parse_identifier};
use crate::{REGISTRY, RegistryExt};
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
        if let Some(props_tag) = compound
            .get("Properties")
            .or_else(|| compound.get("properties"))
        {
            let props = props_tag
                .compound()
                .ok_or_else(|| "'properties' is not a map".to_owned())?;
            for (prop_name, prop_val) in props.iter() {
                let prop_name = prop_name.to_str();
                let val_str = prop_val
                    .string()
                    .ok_or_else(|| {
                        format!(
                            "value '{:?}' for property '{}' is not a string",
                            prop_val, prop_name
                        )
                    })?
                    .to_str();
                state = REGISTRY
                    .blocks
                    .try_set_property_by_name(state, &prop_name, &val_str)
                    .ok_or_else(|| {
                        if block.properties.iter().any(|p| p.get_name() == prop_name.as_ref()) {
                            format!("Invalid value '{val_str}' for property '{prop_name}' on block '{id}'")
                        } else {
                            format!("Unknown property '{prop_name}' for block '{id}'")
                        }
                    })?;
            }
        }

        Ok(Self::new(state))
    }
}
