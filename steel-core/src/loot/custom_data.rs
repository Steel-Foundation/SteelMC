use simdnbt::owned::{NbtCompound, NbtList, NbtTag};

use steel_registry::{
    data_components::vanilla_components::{CUSTOM_DATA, CustomData},
    item_stack::ItemStack,
};
use steel_utils::{
    Identifier,
    nbt::{NbtPath, merge_nbt_compounds, nbt_list_values},
};

use super::{EntityRef, LootContext, LootContextEntity, OperationError, OperationResult};

pub(super) enum NbtProvider {
    Entity(LootContextEntity),
    BlockEntity,
    Storage(Identifier),
}

impl NbtProvider {
    fn get(&self, ctx: &LootContext<'_>) -> OperationResult<Option<NbtTag>> {
        let tag = match self {
            Self::Entity(target) => ctx
                .get_entity(*target)
                .and_then(EntityRef::nbt_for_data_compare),
            Self::BlockEntity => ctx
                .block_entity
                .map(|entity| entity.save_with_full_metadata()),
            Self::Storage(id) => {
                let Some(storage) = ctx
                    .world
                    .and_then(|world| world.command_storage.read().upgrade())
                else {
                    return ctx.unsupported("minecraft:copy_custom_data requires command storage");
                };
                Some(storage.get(id))
            }
        };
        Ok(tag.map(NbtTag::Compound))
    }
}

pub(super) struct CopyOperation<'a> {
    pub(super) source: &'a NbtPath,
    pub(super) target: &'a NbtPath,
    pub(super) strategy: CopyStrategy,
}

pub(super) enum CopyStrategy {
    Replace,
    Append,
    Merge,
}

pub(super) fn copy_custom_data(
    ctx: &LootContext<'_>,
    item: &mut ItemStack,
    provider: NbtProvider,
    operations: &[CopyOperation<'_>],
) -> OperationResult<()> {
    let Some(source) = provider.get(ctx)? else {
        return Ok(());
    };
    let mut result = None;
    for operation in operations {
        let mut values = operation.source.get(&source);
        if values.is_empty() {
            continue;
        }
        let target = result.get_or_insert_with(|| {
            NbtTag::Compound(
                item.get(CUSTOM_DATA)
                    .map_or_else(NbtCompound::new, CustomData::copy_tag),
            )
        });
        match operation.strategy {
            CopyStrategy::Replace => {
                if let Some(value) = values.pop() {
                    // Vanilla suppresses path errors and continues with the next copy operation.
                    let _ = operation.target.set(target, value);
                }
            }
            CopyStrategy::Append => {
                operation
                    .target
                    .modify_or_create(target, &NbtTag::List(NbtList::Empty), |tag| {
                        if let NbtTag::List(list) = tag {
                            let mut contents = nbt_list_values(list);
                            contents.extend(values.iter().cloned());
                            *list = NbtList::from(contents);
                        }
                    });
            }
            CopyStrategy::Merge => {
                operation.target.modify_or_create(
                    target,
                    &NbtTag::Compound(NbtCompound::new()),
                    |tag| {
                        if let NbtTag::Compound(compound) = tag {
                            for value in &values {
                                if let NbtTag::Compound(value) = value {
                                    merge_nbt_compounds(compound, value);
                                }
                            }
                        }
                    },
                );
            }
        }
    }
    if let Some(NbtTag::Compound(tag)) = result {
        store(item, tag)?;
    }
    Ok(())
}

pub(super) fn set_custom_data(item: &mut ItemStack, patch: &NbtCompound) -> OperationResult<()> {
    let mut tag = item
        .get(CUSTOM_DATA)
        .map_or_else(NbtCompound::new, CustomData::copy_tag);
    merge_nbt_compounds(&mut tag, patch);
    store(item, tag)
}

fn store(item: &mut ItemStack, tag: NbtCompound) -> OperationResult<()> {
    if tag.is_empty() {
        item.remove(CUSTOM_DATA);
    } else {
        let data = CustomData::try_from_compound(tag).ok_or(OperationError::InvalidCustomData)?;
        item.set(CUSTOM_DATA, data);
    }
    Ok(())
}
