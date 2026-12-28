//! Transitive analysis of tables that can suspend for world data.
use std::collections::{BTreeMap, BTreeSet};

use super::{
    Compiler,
    model::{Decorated, Holder, LootPoolEntry, LootTable, Modifier, ModifierFunction},
};

pub(super) fn requires_resumption(table: &LootTable, inputs: &[(String, LootTable)]) -> bool {
    let tables = inputs
        .iter()
        .map(|(key, table)| (key.as_str(), table))
        .collect();
    Requirements {
        tables,
        visiting: BTreeSet::new(),
        visiting_modifiers: BTreeSet::new(),
    }
    .table(table)
}

struct Requirements<'a> {
    tables: BTreeMap<&'a str, &'a LootTable>,
    visiting: BTreeSet<String>,
    visiting_modifiers: BTreeSet<String>,
}

impl Requirements<'_> {
    fn table(&mut self, table: &LootTable) -> bool {
        self.modifier(table.modifier.as_ref())
            || table.pools.iter().any(|pool| {
                self.modifier(pool.modifier.as_ref())
                    || pool.entries.iter().any(|entry| self.entry(entry))
            })
    }

    fn modifier(&mut self, modifier: Option<&Modifier>) -> bool {
        match modifier {
            None => false,
            Some(Modifier::Sequence(modifiers)) => modifiers
                .iter()
                .any(|modifier| self.modifier(Some(modifier))),
            Some(Modifier::Reference(key)) => {
                if !self.visiting_modifiers.insert(key.to_owned()) {
                    return false;
                }
                let path = Compiler::reference_path("item_modifier", key);
                let modifier = Compiler::read_input(&path);
                let result = self.modifier(Some(&modifier));
                self.visiting_modifiers.remove(key);
                result
            }
            Some(Modifier::Inline(function)) => match function.as_ref() {
                ModifierFunction::ExplorationMap(_) => true,
                ModifierFunction::Filtered(function) => {
                    self.modifier(function.on_pass.as_ref())
                        || self.modifier(function.on_fail.as_ref())
                }
                ModifierFunction::Sequence(function) => self.modifier(Some(&function.functions)),
                ModifierFunction::SetContents(function) => {
                    function.entries.iter().any(|entry| self.entry(entry))
                }
                ModifierFunction::ModifyContents(function) => {
                    self.modifier(Some(&function.modifier))
                }
                _ => false,
            },
        }
    }

    fn entry(&mut self, entry: &LootPoolEntry) -> bool {
        if self.modifier(entry.decorations().1) {
            return true;
        }
        match entry {
            LootPoolEntry::LootTable(entry) => match &entry.value {
                Holder::Inline(table) => self.table(table),
                Holder::Reference(key) => {
                    if !self.visiting.insert(key.to_owned()) {
                        return false;
                    }
                    let path = key
                        .strip_prefix("minecraft:")
                        .unwrap_or_else(|| panic!("Non-vanilla loot table {key}"));
                    let table = self
                        .tables
                        .get(path)
                        .copied()
                        .unwrap_or_else(|| panic!("Missing loot table {key}"));
                    let result = self.table(table);
                    self.visiting.remove(key);
                    result
                }
            },
            LootPoolEntry::Alternatives(entry) => {
                entry.children.iter().any(|entry| self.entry(entry))
            }
            LootPoolEntry::Group(entry) => entry.children.iter().any(|entry| self.entry(entry)),
            LootPoolEntry::Sequence(entry) => entry.children.iter().any(|entry| self.entry(entry)),
            _ => false,
        }
    }
}
