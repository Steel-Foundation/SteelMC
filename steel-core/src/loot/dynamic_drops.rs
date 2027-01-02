use std::collections::hash_map::Entry;

use rustc_hash::FxHashMap;

use steel_registry::item_stack::ItemStack;
use steel_utils::Identifier;

type DropSource<'a> = dyn Fn() -> Vec<ItemStack> + Send + Sync + 'a;

/// Named, on-demand item sources consumed by `minecraft:dynamic` loot entries.
#[derive(Default)]
pub struct DynamicDrops<'a> {
    sources: FxHashMap<Identifier, Box<DropSource<'a>>>,
}

impl<'a> DynamicDrops<'a> {
    /// Registers a source. Each selected entry invokes it again.
    ///
    /// # Panics
    /// Panics if the name is already registered for this evaluation.
    pub fn register(
        &mut self,
        name: Identifier,
        source: impl Fn() -> Vec<ItemStack> + Send + Sync + 'a,
    ) {
        match self.sources.entry(name) {
            Entry::Vacant(entry) => {
                entry.insert(Box::new(source));
            }
            Entry::Occupied(entry) => panic!("Duplicate dynamic drop {}", entry.key()),
        }
    }

    pub(super) fn items(&self, name: &Identifier) -> Vec<ItemStack> {
        self.sources
            .get(name)
            .map_or_else(Vec::new, |source| source())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use steel_registry::{
        blocks::{block_state_ext::BlockStateExt, properties::BlockStateProperties},
        init_vanilla_registry,
        item_stack::ItemStack,
        vanilla_blocks, vanilla_items,
    };
    use steel_utils::{BlockPos, Identifier};

    use super::DynamicDrops;
    use crate::{
        behavior::{BlockLootContext, init_behaviors},
        test_support::fresh_test_world,
        world::World,
    };

    #[test]
    fn pot_loot_uses_the_named_source_only_for_the_cracked_state() {
        init_vanilla_registry();
        init_behaviors();
        let fixture = fresh_test_world("dynamic_block_loot");
        let context = BlockLootContext::new(&fixture.world, BlockPos::new(0, 64, 0));
        let intact = vanilla_blocks::DECORATED_POT.default_state();
        let cracked = intact.set_value(&BlockStateProperties::CRACKED, true);
        let calls = AtomicUsize::new(0);
        let mut sources = DynamicDrops::default();
        sources.register(Identifier::vanilla_static("sherds"), || {
            calls.fetch_add(1, Ordering::Relaxed);
            vec![
                ItemStack::new(&vanilla_items::ANGLER_POTTERY_SHERD),
                ItemStack::new(&vanilla_items::BRICK),
            ]
        });

        let intact_drops = World::block_drops(intact, &context, &mut sources);
        assert_eq!(
            intact_drops,
            [ItemStack::new(&vanilla_items::DECORATED_POT)]
        );
        assert_eq!(calls.load(Ordering::Relaxed), 0);

        let cracked_drops = World::block_drops(cracked, &context, &mut sources);
        assert_eq!(
            cracked_drops,
            [
                ItemStack::new(&vanilla_items::ANGLER_POTTERY_SHERD),
                ItemStack::new(&vanilla_items::BRICK),
            ]
        );
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert!(context.get_drops(cracked).is_empty());
    }
}
