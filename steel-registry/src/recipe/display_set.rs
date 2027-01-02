use std::io::{Result, Write};

use rustc_hash::FxHashMap;

use steel_utils::codec::VarInt;
use steel_utils::serial::WriteTo;

use super::{Ingredient, RecipeBookCategoryRef, RecipeDisplay, RecipeRegistry, UntypedRecipeRef};
use crate::items::{Item, ItemRegistry};
use crate::{RegistryEntry as _, RegistryHolderSet};

#[derive(Debug)]
pub struct RecipeDisplayEntry {
    pub id: usize,
    pub display: RecipeDisplay,
    pub group: Option<usize>,
    pub category: RecipeBookCategoryRef,
    pub crafting_requirements: Option<Vec<RegistryHolderSet<Item>>>,
    /// The recipe this display belongs to. Not sent to clients.
    pub parent: UntypedRecipeRef,
}

impl WriteTo for RecipeDisplayEntry {
    fn write(&self, writer: &mut impl Write) -> Result<()> {
        VarInt::from(self.id).write(writer)?;
        self.display.write(writer)?;
        VarInt::from(self.group.map_or(0, |group| group + 1)).write(writer)?;
        VarInt::from(self.category.id()).write(writer)?;
        self.crafting_requirements.write(writer)
    }
}

#[derive(Debug, Default)]
pub struct RecipeDisplaySet {
    entries: Vec<RecipeDisplayEntry>,
}

impl RecipeDisplaySet {
    pub(crate) fn from_recipes(recipes: &RecipeRegistry, items: &ItemRegistry) -> Self {
        let mut entries = Vec::new();
        let mut groups = FxHashMap::default();
        for recipe in recipes.iter() {
            let displays = recipe.data().display(recipe.recipe_type(), items);
            if displays.is_empty() {
                continue;
            }
            let Some(properties) = recipe.data().properties() else {
                continue;
            };
            let Some(book) = &properties.recipe_book else {
                continue;
            };
            let Some(category) = book.category.resolve(recipe.recipe_type()) else {
                tracing::warn!("Hiding recipe {} without a book category", recipe.key());
                continue;
            };
            let ingredients = properties
                .placement
                .as_ref()
                .map_or(&[][..], |placement| &placement.ingredients);
            if !properties.is_collectable()
                || ingredients
                    .iter()
                    .any(|ingredient| ingredient.items_in(items).is_empty())
            {
                tracing::warn!("Hiding recipe {} with an empty ingredient", recipe.key());
                continue;
            }

            let group = book.group.as_deref().map(|group| {
                let next_id = groups.len();
                *groups.entry(group).or_insert(next_id)
            });
            for display in displays {
                entries.push(RecipeDisplayEntry {
                    id: entries.len(),
                    display,
                    group,
                    category,
                    crafting_requirements: (!properties.special)
                        .then(|| ingredients.iter().map(Ingredient::to_holder_set).collect()),
                    parent: recipe,
                });
            }
        }
        Self { entries }
    }

    #[must_use]
    pub fn entries(&self) -> &[RecipeDisplayEntry] {
        &self.entries
    }

    /// Returns the entry clients know by this display id.
    #[must_use]
    pub fn by_id(&self, id: usize) -> Option<&RecipeDisplayEntry> {
        self.entries.get(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recipe::SlotDisplay;
    use crate::{REGISTRY, init_vanilla_registry};

    #[test]
    fn map_cloning_lists_one_layout_per_copy_count() {
        init_vanilla_registry();
        let result_counts: Vec<_> = REGISTRY
            .recipe_displays
            .entries()
            .iter()
            .filter_map(|entry| match &entry.display {
                RecipeDisplay::Shapeless {
                    result: SlotDisplay::Composite(results),
                    ingredients,
                    ..
                } => match results.as_slice() {
                    [SlotDisplay::ItemStack(result), ..] => {
                        Some((ingredients.len(), result.count()))
                    }
                    _ => None,
                },
                _ => None,
            })
            .collect();

        let expected: Vec<_> = (1..=8).map(|maps| (1 + maps, 1 + maps as i32)).collect();
        assert_eq!(result_counts, expected);
    }

    #[test]
    fn every_vanilla_entry_encodes() {
        init_vanilla_registry();
        let entries = REGISTRY.recipe_displays.entries();
        assert!(!entries.is_empty());
        for entry in entries {
            entry.write(&mut Vec::new()).expect("encode recipe entry");
        }
    }
}
