use std::sync::LazyLock;

use rustc_hash::FxHashMap;

use steel_utils::Identifier;

use super::{LootContext, LootOutput, LootTableRef, OperationResult, vanilla};

/// Rust implementation of one loot table.
pub type LootTableFunction = fn(&mut LootContext<'_>, &mut LootOutput<'_>) -> OperationResult<()>;
/// Compiled implementations, built before the registry is shared with evaluators.
pub struct LootTableBehaviorRegistry {
    pub(super) functions: FxHashMap<Identifier, LootTableFunction>,
}

impl Default for LootTableBehaviorRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl LootTableBehaviorRegistry {
    /// Creates a registry with the vanilla implementations.
    #[must_use]
    pub fn new() -> Self {
        let mut registry = Self {
            functions: FxHashMap::default(),
        };
        vanilla::register(&mut registry);
        registry
    }

    /// Registers a table's implementation, replacing any earlier one.
    pub fn register(&mut self, table: LootTableRef, function: LootTableFunction) {
        self.functions.insert(table.key.clone(), function);
    }
}

pub(super) static VANILLA_TABLES: LazyLock<LootTableBehaviorRegistry> =
    LazyLock::new(LootTableBehaviorRegistry::new);
