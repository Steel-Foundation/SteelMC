//! Loot tables compiled from vanilla data into Rust functions.
//!
//! See [`LootTable`] for generation and [`LootTableBehaviorRegistry`] for
//! handwritten Rust implementations. Callers can supply a vanilla random stream
//! directly or use [`crate::world::World::with_loot_random`] for world-aware selection.

mod behavior_registry;
mod block_data;
mod container;
mod context;
mod dynamic_drops;
mod enchanting;
mod entries;
#[cfg(test)]
mod location_tests;
mod modifiers;
#[cfg(test)]
pub(crate) mod name_tests;
mod number_provider;
mod output;
mod predicates;
pub(crate) mod random_sequences;
mod random_stream;
mod table;
mod table_registry;
mod visitation;
mod world_random;

use steel_utils::Identifier;

pub use behavior_registry::{LootTableBehaviorRegistry, LootTableFunction};
pub use container::GeneratedLoot;
pub use context::*;
pub use dynamic_drops::DynamicDrops;
pub use entries::LootCandidate;
pub use number_provider::ContextNumberProvider;
pub use output::{LootModifier, LootOutput, with_modifier};
pub(crate) use random_stream::RandomStream;
pub use table::{LootTable, LootTableRef};
pub use table_registry::{LOOT_TABLES, LootTableRegistry};
pub use vanilla::vanilla_loot_tables;

/// Why loot, or access to a container that still had to generate it, failed.
#[derive(Clone, Debug, thiserror::Error)]
pub enum OperationError {
    /// World or registry data that the table refers to is missing.
    #[error("loot world-data operation failed: {0}")]
    WorldData(String),
    /// The required world stream is unavailable or is already being evaluated.
    #[error("loot random source unavailable: {0}")]
    RandomUnavailable(&'static str),
    #[error("loot table {table:?} requires unsupported operation {operation}")]
    /// An operation is known but its gameplay implementation is unavailable.
    Unsupported {
        /// Table active when evaluation failed.
        table: Option<Identifier>,
        /// Unsupported operation or capability.
        operation: &'static str,
    },
    #[error("loot table {0} has no registered implementation")]
    /// No callable was registered for the requested table.
    MissingTable(Identifier),
}

/// Result of an operation that may generate loot, including container and signal queries.
pub type OperationResult<T> = Result<T, OperationError>;

#[expect(clippy::unnecessary_wraps, reason = "all compiled callables share a fallible signature")]
#[expect(clippy::absolute_paths, reason = "generated references use qualified paths to avoid collisions")]
#[expect(clippy::unreadable_literal, reason = "generated numeric tokens preserve extracted vanilla values")]
#[expect(clippy::collapsible_if, reason = "generated modifier conditions stay separate from operation control flow")]
#[expect(clippy::vec_init_then_push, reason = "entries are pushed one by one because any of them can be conditional")]
#[expect(clippy::possible_missing_else, reason = "token serialization places independent conditionals on one line; both branches must run")]
#[rustfmt::skip]
#[path = "generated/tables.rs"]
mod vanilla;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod exploration_tests;
