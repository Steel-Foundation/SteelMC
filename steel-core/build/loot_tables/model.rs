//! Build-only loot-table input types. Executable loot remains generated Rust.

use serde::Deserialize;

pub(super) use super::{entries::*, modifiers::*};
pub(super) use crate::compiler::model::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LootTable {
    // TODO: Validate supplied loot context parameters against the table's param set.
    #[serde(rename = "type")]
    pub param_set: Option<String>,
    pub random_sequence: Option<String>,
    #[serde(default)]
    pub pools: Vec<LootPool>,
    pub modifier: Option<Modifier>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LootPool {
    pub rolls: ContextIntProvider,
    pub bonus_rolls: Option<ContextFloatProvider>,
    pub entries: Vec<LootPoolEntry>,
    pub condition: Option<Holder<Condition>>,
    pub modifier: Option<Modifier>,
}
