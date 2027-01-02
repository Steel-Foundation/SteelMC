use steel_registry::item_stack::ItemStack;

use super::{LootContext, OperationResult};

/// Collects legal stack sizes after every raw modifier has completed.
#[derive(Default)]
pub(super) struct StackSplitter {
    pub(super) items: Vec<ItemStack>,
}

impl StackSplitter {
    pub(super) fn push(&mut self, mut item: ItemStack) {
        // Vanilla forwards sub-maximal stacks, including empty ones.
        let max = item.max_stack_size();
        if item.count() < max {
            self.items.push(item);
        } else {
            while item.count() > 0 {
                self.items.push(item.split(max));
            }
        }
    }
}

/// Receives raw stacks in generation order, with access to the same context.
pub type LootOutput<'a> = dyn FnMut(&mut LootContext<'_>, ItemStack) -> OperationResult<()> + 'a;

/// A compiled item modifier. Plugins can supply ordinary Rust functions.
pub type LootModifier = fn(&mut LootContext<'_>, &mut ItemStack) -> OperationResult<()>;

/// Applies a modifier to each emitted stack before forwarding it.
pub fn with_modifier(
    context: &mut LootContext<'_>,
    output: &mut LootOutput<'_>,
    modifier: LootModifier,
    generate: impl FnOnce(&mut LootContext<'_>, &mut LootOutput<'_>) -> OperationResult<()>,
) -> OperationResult<()> {
    generate(context, &mut |context, mut item| {
        modifier(context, &mut item)?;
        output(context, item)
    })
}
