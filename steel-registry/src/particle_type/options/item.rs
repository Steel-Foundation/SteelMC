use std::io::{Cursor, Result as IoResult};

use simdnbt::FromNbtTag;
use simdnbt::owned::NbtCompound;

use steel_utils::nbt::NbtNumeric;
use steel_utils::serial::{ReadFrom, WriteTo};
use steel_utils::{DowncastType, DowncastTypeKey};

use crate::data_components::DataComponentPatch;
use crate::particle_type::ParticleOptions;
use crate::particle_type::options::{get_tag, parse_identifier};
use crate::{ItemStackTemplate, REGISTRY, RegistryExt, vanilla_items};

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

        // Just id
        if let Some(name) = tag.string() {
            let id = parse_identifier(&name.to_str())?;
            let item = REGISTRY.items.by_key(&id).ok_or_else(|| {
                format!(
                    "Unknown registry key in ResourceKey[minecraft:root / minecraft:item]: {id}"
                )
            })?;
            if item.eq(&vanilla_items::AIR) {
                return Err("minecraft:air cannot be used here".to_owned());
            }
            return Ok(Self::new(ItemStackTemplate::new(item)));
        }

        // Map{id: string, properties:{...}}
        let compound = tag.compound().ok_or_else(|| {
            "Failed to parse 'properties'. It need to be a a String or a Map".to_owned()
        })?;

        let id_str = get_tag(compound, "id")?
            .string()
            .ok_or_else(|| "'id' value is not a string".to_owned())?
            .to_str();
        let id = parse_identifier(&id_str)?;
        let item = REGISTRY.items.by_key(&id).ok_or_else(|| {
            format!(
                "'id': Unknown registry key in ResourceKey[minecraft:root / minecraft:item]: {id}"
            )
        })?;
        if item.eq(&vanilla_items::AIR) {
            return Err("minecraft:air cannot be used here".to_owned());
        }

        let count = match compound.get("count") {
            Some(c) => c
                .codec_i32()
                .ok_or_else(|| "'count' value is not a number".to_owned())?,
            None => 1,
        };
        if count < 1 {
            return Err(format!("'count' value must be positive: {count}"));
        }

        let components = match compound.get("components") {
            Some(c) => {
                // Transform owned nbt into borrowed to use the trait FromNbtTag
                let mut buf = Vec::new();
                c.write(&mut buf);

                let borrowed_tag = simdnbt::borrow::read_tag(&mut Cursor::new(&buf))
                    .map_err(|e| format!("Failed to transform owned tag into borrowed: {e:?}"))?;

                DataComponentPatch::from_nbt_tag(borrowed_tag.as_tag())
                    .ok_or_else(|| "Invalid data component patch".to_owned())?
            }
            None => DataComponentPatch::new(),
        };

        let template = ItemStackTemplate::try_with_count_and_patch(item, count, components)
            .map_err(|e| format!("Invalid item stack: {e:?}"))?;

        Ok(Self::new(template))
    }
}
