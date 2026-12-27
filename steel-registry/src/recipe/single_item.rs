//! Passive single-item recipe data and input snapshots.

use steel_utils::{DowncastType, DowncastTypeKey};

use super::{
    Ingredient, RecipeData, RecipeDisplay, RecipeInput, RecipeMatches, RecipeProperties,
    RecipeTypeEntryRef, SlotDisplay, vanilla_recipe_types,
};
use crate::item_stack::ItemStack;
use crate::item_stack_template::ItemStackTemplate;
use crate::items::{ItemRef, ItemRegistry};
use crate::vanilla_items;

/// Input shared by cooking and stonecutting recipe types.
#[derive(Debug, Clone)]
pub struct SingleItemRecipeInput {
    pub item: ItemStack,
}

impl SingleItemRecipeInput {
    #[must_use]
    pub const fn new(item: ItemStack) -> Self {
        Self { item }
    }
}

// SAFETY: This Steel-owned key uniquely identifies a single-item matching snapshot.
unsafe impl DowncastType for SingleItemRecipeInput {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:recipe_input/single_item");
}

impl RecipeInput for SingleItemRecipeInput {
    fn is_empty(&self) -> bool {
        self.item.is_empty()
    }
}

/// Data shared by smelting, blasting, smoking, and campfire cooking.
#[derive(Debug)]
pub struct CookingRecipe {
    pub properties: RecipeProperties,
    pub ingredient: Ingredient,
    pub result: ItemStackTemplate,
    pub experience: f32,
    pub cooking_time: i32,
}

impl CookingRecipe {
    fn station(recipe_type: RecipeTypeEntryRef) -> Option<ItemRef> {
        let stations: [(RecipeTypeEntryRef, ItemRef); 4] = [
            (
                vanilla_recipe_types::SMELTING.entry(),
                &vanilla_items::FURNACE,
            ),
            (
                vanilla_recipe_types::BLASTING.entry(),
                &vanilla_items::BLAST_FURNACE,
            ),
            (
                vanilla_recipe_types::SMOKING.entry(),
                &vanilla_items::SMOKER,
            ),
            (
                vanilla_recipe_types::CAMPFIRE_COOKING.entry(),
                &vanilla_items::CAMPFIRE,
            ),
        ];
        stations
            .into_iter()
            .find_map(|(cooking_type, station)| (cooking_type == recipe_type).then_some(station))
    }
}

// SAFETY: This Steel-owned key uniquely identifies vanilla cooking recipe data.
unsafe impl DowncastType for CookingRecipe {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:recipe_data/cooking");
}

impl RecipeData for CookingRecipe {
    fn properties(&self) -> Option<&RecipeProperties> {
        Some(&self.properties)
    }

    fn display(
        &self,
        recipe_type: RecipeTypeEntryRef,
        _items: &ItemRegistry,
    ) -> Vec<RecipeDisplay> {
        let Some(station) = Self::station(recipe_type) else {
            return Vec::new();
        };
        vec![RecipeDisplay::Furnace {
            ingredient: SlotDisplay::from(&self.ingredient),
            fuel: SlotDisplay::AnyFuel,
            result: SlotDisplay::from(&self.result),
            station: SlotDisplay::Item(station),
            duration: self.cooking_time,
            experience: self.experience,
        }]
    }
}

/// Stonecutter recipe data.
#[derive(Debug)]
pub struct StonecuttingRecipe {
    pub properties: RecipeProperties,
    pub ingredient: Ingredient,
    pub result: ItemStackTemplate,
}

// SAFETY: This Steel-owned key uniquely identifies vanilla stonecutting recipe data.
unsafe impl DowncastType for StonecuttingRecipe {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:recipe_data/stonecutting");
}

impl RecipeData for StonecuttingRecipe {
    fn properties(&self) -> Option<&RecipeProperties> {
        Some(&self.properties)
    }

    fn display(
        &self,
        _recipe_type: RecipeTypeEntryRef,
        _items: &ItemRegistry,
    ) -> Vec<RecipeDisplay> {
        vec![RecipeDisplay::Stonecutter {
            input: SlotDisplay::from(&self.ingredient),
            result: SlotDisplay::from(&self.result),
            station: SlotDisplay::Item(&vanilla_items::STONECUTTER),
        }]
    }
}

impl RecipeMatches<SingleItemRecipeInput> for CookingRecipe {
    fn matches(&self, input: &SingleItemRecipeInput) -> bool {
        self.ingredient.test(&input.item)
    }
}

impl RecipeMatches<SingleItemRecipeInput> for StonecuttingRecipe {
    fn matches(&self, input: &SingleItemRecipeInput) -> bool {
        self.ingredient.test(&input.item)
    }
}
