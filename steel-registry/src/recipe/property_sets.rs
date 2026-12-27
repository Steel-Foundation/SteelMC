//! Item sets derived from registered recipes for slot eligibility and client synchronization.

use steel_utils::Identifier;

use super::{Ingredient, RecipeRegistry, vanilla_recipe_types};
use crate::RegistryEntry as _;
use crate::items::{ItemRef, ItemRegistry};

/// Identifies an item set synchronized by the recipe manager.
#[derive(Clone, Copy, Debug)]
pub enum RecipeProperty {
    SmithingBase,
    SmithingTemplate,
    SmithingAddition,
    FurnaceInput,
    BlastFurnaceInput,
    SmokerInput,
    CampfireInput,
    BrewingInput,
    BrewingReagent,
}

impl RecipeProperty {
    pub const ALL: [Self; 9] = [
        Self::SmithingBase,
        Self::SmithingTemplate,
        Self::SmithingAddition,
        Self::FurnaceInput,
        Self::BlastFurnaceInput,
        Self::SmokerInput,
        Self::CampfireInput,
        Self::BrewingInput,
        Self::BrewingReagent,
    ];

    #[must_use]
    pub const fn key(self) -> Identifier {
        Identifier::vanilla_static(match self {
            Self::SmithingBase => "smithing_base",
            Self::SmithingTemplate => "smithing_template",
            Self::SmithingAddition => "smithing_addition",
            Self::FurnaceInput => "furnace_input",
            Self::BlastFurnaceInput => "blast_furnace_input",
            Self::SmokerInput => "smoker_input",
            Self::CampfireInput => "campfire_input",
            Self::BrewingInput => "brewing_input",
            Self::BrewingReagent => "brewing_reagent",
        })
    }
}

#[derive(Debug, Default)]
pub struct RecipePropertySets {
    sets: [Vec<ItemRef>; RecipeProperty::ALL.len()],
}

impl RecipePropertySets {
    pub(crate) fn from_recipes(recipes: &RecipeRegistry, items: &ItemRegistry) -> Self {
        let mut sets = Self::default();
        for (property, recipe_type) in [
            (
                RecipeProperty::FurnaceInput,
                &vanilla_recipe_types::SMELTING,
            ),
            (
                RecipeProperty::BlastFurnaceInput,
                &vanilla_recipe_types::BLASTING,
            ),
            (RecipeProperty::SmokerInput, &vanilla_recipe_types::SMOKING),
            (
                RecipeProperty::CampfireInput,
                &vanilla_recipe_types::CAMPFIRE_COOKING,
            ),
        ] {
            for recipe in recipes.by_type(recipe_type).iter() {
                let recipe = recipe.data();
                if recipe.properties.is_collectable() {
                    sets.extend(property, &recipe.ingredient, items);
                }
            }
        }

        for recipe in recipes.by_type(&vanilla_recipe_types::SMITHING).iter() {
            let recipe = recipe.data();
            if !recipe.properties().is_collectable() {
                continue;
            }
            let (template, base, addition) = recipe.ingredients();
            sets.extend(RecipeProperty::SmithingBase, base, items);
            if let Some(template) = template {
                sets.extend(RecipeProperty::SmithingTemplate, template, items);
            }
            if let Some(addition) = addition {
                sets.extend(RecipeProperty::SmithingAddition, addition, items);
            }
        }

        for recipe in recipes.by_type(&vanilla_recipe_types::BREWING).iter() {
            let recipe = recipe.data();
            if recipe.properties.is_collectable() {
                sets.extend(
                    RecipeProperty::BrewingInput,
                    &recipe.input.ingredient,
                    items,
                );
                sets.extend(
                    RecipeProperty::BrewingReagent,
                    &recipe.reagent.ingredient,
                    items,
                );
            }
        }

        for set in &mut sets.sets {
            set.sort_unstable_by_key(|item| item.id());
            set.dedup_by_key(|item| item.id());
        }
        sets
    }

    fn extend(&mut self, property: RecipeProperty, ingredient: &Ingredient, items: &ItemRegistry) {
        self.sets[property as usize].extend(ingredient.items_in(items));
    }

    #[must_use]
    pub fn items(&self, property: RecipeProperty) -> &[ItemRef] {
        &self.sets[property as usize]
    }

    #[must_use]
    pub fn contains(&self, property: RecipeProperty, item: ItemRef) -> bool {
        let Some(id) = item.try_id() else {
            return false;
        };
        self.items(property)
            .binary_search_by_key(&id, |entry| entry.id())
            .is_ok()
    }
}
