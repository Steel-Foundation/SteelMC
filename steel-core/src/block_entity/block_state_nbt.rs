//! Vanilla block-state NBT codec shape used by block entities.

use std::str::FromStr;

use simdnbt::borrow::NbtTag as BorrowedNbtTag;
use simdnbt::owned::{NbtCompound, NbtTag};
use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::{REGISTRY, RegistryExt as _};
use steel_utils::{BlockStateId, Identifier};

/// Default states use the compact bare block-ID tag, like vanilla's `BlockState.CODEC`.
/// Other states carry an `id` and `properties` compound.
#[must_use]
pub(crate) fn save(state: BlockStateId) -> NbtTag {
    let block = state.get_block();
    let name = block.key.to_string();
    if state == block.default_state() {
        return NbtTag::String(name.into());
    }

    let mut encoded = NbtCompound::new();
    encoded.insert("id", name);

    let state_properties = REGISTRY.blocks.properties(state);
    if state_properties.len() != 0 {
        let mut properties = NbtCompound::new();
        for (name, value) in state_properties {
            properties.insert(name, value);
        }
        encoded.insert("properties", properties);
    }

    NbtTag::Compound(encoded)
}

/// Accepts both the compact block-ID string and the `id`/`properties` compound.
#[must_use]
pub(crate) fn load(encoded: BorrowedNbtTag<'_, '_>) -> Option<BlockStateId> {
    let (name, properties) = if let Some(name) = encoded.string() {
        (name.to_str(), None)
    } else {
        let compound = encoded.compound()?;
        (
            compound.string("id")?.to_str(),
            compound.compound("properties"),
        )
    };
    let identifier = Identifier::from_str(name.as_ref()).ok()?;
    let block = REGISTRY.blocks.by_key(&identifier)?;

    let Some(encoded_properties) = properties else {
        return Some(block.default_state());
    };

    let mut props = Vec::new();
    for (name, value) in encoded_properties.iter() {
        let value = value.string()?;
        props.push((name.to_str().into_owned(), value.to_str().into_owned()));
    }

    REGISTRY.blocks.state_id_from_block_defaulted_properties(
        block,
        props
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str())),
    )
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use simdnbt::borrow::{
        NbtCompound as BorrowedNbtCompound, read_compound as read_borrowed_compound,
    };
    use simdnbt::owned::NbtTag;
    use steel_registry::blocks::properties::{BlockStateProperties, Direction, PistonType};
    use steel_registry::init_vanilla_registry;
    use steel_registry::vanilla_blocks;

    use super::*;

    #[test]
    fn propertyful_block_state_round_trips_vanilla_nbt_shape() {
        init_vanilla_registry();
        let state = vanilla_blocks::PISTON_HEAD
            .default_state()
            .set_value(&BlockStateProperties::FACING, Direction::East)
            .set_value(&BlockStateProperties::PISTON_TYPE, PistonType::Sticky)
            .set_value(&BlockStateProperties::SHORT, true);

        let encoded = save(state);
        let NbtTag::Compound(compound) = &encoded else {
            panic!("non-default state should be a compound");
        };
        assert_eq!(
            compound.string("id").map(|name| name.to_str()),
            Some("minecraft:piston_head".into())
        );
        assert!(matches!(
            compound.get("properties"),
            Some(NbtTag::Compound(_))
        ));

        let mut wrapper = NbtCompound::new();
        wrapper.insert("block_state", encoded);
        let mut bytes = Vec::new();
        wrapper.write(&mut bytes);
        let borrowed = read_borrowed_compound(&mut Cursor::new(bytes.as_slice()))
            .expect("test NBT should reborrow");
        let view = BorrowedNbtCompound::from(&borrowed);
        assert_eq!(
            load(view.get("block_state").expect("test tag should exist")),
            Some(state)
        );
    }
}
