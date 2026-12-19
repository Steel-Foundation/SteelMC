//! Selectable stonecutter recipes resolved against the frozen item registry.

use super::{
    Ingredient, RecipeRegistry, SingleItemRecipeInput, StonecuttingRecipe, TypedRecipeRef,
    vanilla_recipe_types,
};
use crate::items::{Item, ItemRegistry};
use crate::{RegistryExt as _, RegistryHolderSet, vanilla_items};

#[derive(Debug)]
pub struct StonecutterRecipeEntry {
    pub input: RegistryHolderSet<Item>,
    pub recipe: TypedRecipeRef<StonecuttingRecipe, SingleItemRecipeInput>,
}

#[derive(Debug, Default)]
pub struct StonecutterRecipeSet {
    entries: Vec<StonecutterRecipeEntry>,
}

impl StonecutterRecipeSet {
    pub(crate) fn from_recipes(recipes: &RecipeRegistry, items: &ItemRegistry) -> Self {
        let mut entries = Vec::new();
        for recipe in recipes.by_type(&vanilla_recipe_types::STONECUTTING).iter() {
            let data = recipe.data();
            let resolved = data.ingredient.items_in(items);
            if !data.properties.is_collectable()
                || resolved.is_empty()
                || resolved
                    .iter()
                    .any(|item| items.by_key(&item.key) != Some(*item))
                || (!matches!(data.ingredient, Ingredient::Tag(_))
                    && resolved.contains(&&*vanilla_items::AIR))
            {
                tracing::warn!(
                    "Ignoring stonecutter recipe {} with invalid or empty input",
                    recipe.key()
                );
                continue;
            }
            let result_item = data.result.item();
            if items.by_key(&result_item.key) != Some(result_item) {
                tracing::warn!(
                    "Ignoring stonecutter recipe {} with an unregistered result item",
                    recipe.key()
                );
                continue;
            }
            let input = match &data.ingredient {
                Ingredient::Tag(tag) => RegistryHolderSet::from_tag(*tag),
                _ => RegistryHolderSet::Direct(resolved),
            };
            entries.push(StonecutterRecipeEntry { input, recipe });
        }
        Self { entries }
    }

    #[must_use]
    pub fn entries(&self) -> &[StonecutterRecipeEntry] {
        &self.entries
    }
}

#[cfg(test)]
mod tests {
    use steel_utils::Identifier;

    use super::*;
    use crate::item_stack_template::ItemStackTemplate;
    use crate::recipe::{PlacementInfo, Recipe, RecipeProperties};
    use crate::{Registry, Tag, TaggedRegistryExt as _, vanilla_items};

    static VALID_TAG: Tag<Item> = Tag::new(Identifier::new_static("test", "stonecutter_valid"));
    static EMPTY_TAG: Tag<Item> = Tag::new(Identifier::new_static("test", "stonecutter_empty"));
    static MISSING_TAG: Tag<Item> = Tag::new(Identifier::new_static("test", "stonecutter_missing"));

    #[test]
    fn freeze_excludes_empty_and_unresolved_stonecutter_options() {
        let mut registry = Registry::new_vanilla();
        registry.items.register_tag(&VALID_TAG, &["stone"]);
        registry.items.register_tag(&EMPTY_TAG, &["stone"]);
        for (name, ingredient) in [
            ("tag", Ingredient::Tag(&VALID_TAG)),
            ("empty_tag", Ingredient::Tag(&EMPTY_TAG)),
            ("missing_tag", Ingredient::Tag(&MISSING_TAG)),
            ("empty_choice", Ingredient::Choice(&[])),
            ("empty", Ingredient::Empty),
            ("air", Ingredient::Item(&vanilla_items::AIR)),
            ("direct", Ingredient::Item(&vanilla_items::STONE)),
            (
                "choice",
                Ingredient::Choice(Box::leak(
                    vec![&*vanilla_items::STONE, &*vanilla_items::GRANITE].into_boxed_slice(),
                )),
            ),
        ] {
            let properties = RecipeProperties {
                special: false,
                placement: Some(PlacementInfo::from_ingredient(ingredient.clone())),
                recipe_book: None,
            };
            registry.recipes.register(Box::leak(Box::new(Recipe::new(
                Identifier::new_static("test", name),
                &vanilla_recipe_types::STONECUTTING,
                StonecuttingRecipe {
                    properties,
                    ingredient,
                    result: ItemStackTemplate::new(&vanilla_items::STONE_SLAB),
                },
            ))));
        }
        registry.items.modify_tag(EMPTY_TAG.key(), |_| Vec::new());
        registry.freeze();

        let entries = registry
            .stonecutter_recipes
            .entries()
            .iter()
            .filter(|entry| entry.recipe.key().namespace == "test")
            .collect::<Vec<_>>();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].recipe.key().path, "choice");
        assert_eq!(
            entries[0].input,
            RegistryHolderSet::Direct(vec![&*vanilla_items::STONE, &*vanilla_items::GRANITE])
        );
        assert_eq!(entries[1].recipe.key().path, "direct");
        assert_eq!(
            entries[1].input,
            RegistryHolderSet::Direct(vec![&*vanilla_items::STONE])
        );
        assert_eq!(entries[2].recipe.key().path, "tag");
        assert_eq!(entries[2].input, RegistryHolderSet::from_tag(&VALID_TAG));
        assert!(
            registry
                .recipes
                .by_key(&Identifier::new_static("test", "empty_tag"))
                .is_some()
        );
    }
}
