use std::io::{Cursor, Result as IoResult};

use simdnbt::owned::NbtCompound;

use steel_utils::serial::{ReadFrom, WriteTo};
use steel_utils::{DowncastType, DowncastTypeKey};

use crate::ItemStackTemplate;
use crate::particle_type::ParticleOptions;
use crate::particle_type::options::get_tag;

#[derive(Debug, Clone, PartialEq)]
pub struct ItemParticleOption {
    item: ItemStackTemplate,
}

impl ItemParticleOption {
    #[must_use]
    pub const fn new(item: ItemStackTemplate) -> Self {
        Self { item }
    }

    #[must_use]
    pub const fn item(&self) -> &ItemStackTemplate {
        &self.item
    }
}

// SAFETY: This Steel-owned key uniquely identifies the concrete particle payload.
unsafe impl DowncastType for ItemParticleOption {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:particle_options/item");
}

impl ParticleOptions for ItemParticleOption {
    fn read_network(data: &mut Cursor<&[u8]>) -> IoResult<Self> {
        Ok(Self::new(ItemStackTemplate::read(data)?))
    }

    fn write_network(&self, writer: &mut Vec<u8>) -> IoResult<()> {
        self.item.write(writer)
    }

    fn from_nbt(nbt: &NbtCompound) -> Result<Self, String> {
        let tag = get_tag(nbt, "item")?;

        ItemStackTemplate::from_owned_nbt(tag)
            .map(Self::new)
            .map_err(|error| format!("Invalid 'item': {error}"))
    }
}
