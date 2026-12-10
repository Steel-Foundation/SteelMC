use std::{collections::BTreeMap, ptr};

use steel_registry::{
    blocks::{BlockRef, block_state_ext::BlockStateExt},
    data_components::vanilla_components::{BLOCK_STATE, BlockItemStateProperties},
    item_stack::ItemStack,
};
use steel_utils::Identifier;

use super::LootContext;

#[cfg(test)]
mod tests;

pub(super) fn copy_components(
    context: &LootContext<'_>,
    item: &mut ItemStack,
    include: Option<&[Identifier]>,
    exclude: &[Identifier],
) {
    let Some(block_entity) = context.block_entity else {
        return;
    };
    item.apply_components(block_entity.collect_components(), |key| {
        !exclude.contains(key) && include.is_none_or(|include| include.contains(key))
    });
}

pub(super) fn copy_state(
    context: &LootContext<'_>,
    item: &mut ItemStack,
    block: BlockRef,
    names: &[&str],
) {
    let Some(state) = context.block_state else {
        return;
    };
    let source_properties = state.get_block().properties;
    let mut properties = item
        .get(BLOCK_STATE)
        .map_or_else(BTreeMap::new, |state| state.properties().clone());
    for property in block.properties.iter().copied() {
        let name = property.get_name();
        if names.contains(&name)
            && source_properties
                .iter()
                .any(|source| ptr::addr_eq(*source, property))
            && let Some(value) = state.get_property_str(name)
        {
            properties.insert(name.to_owned(), value.to_owned());
        }
    }
    item.set(BLOCK_STATE, BlockItemStateProperties::new(properties));
}
