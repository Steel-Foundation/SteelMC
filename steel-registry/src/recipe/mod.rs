//! Typed, plugin-extensible recipe registries and vanilla recipe data.

mod brewing;
mod crafting;
mod display;
mod display_set;
mod ingredient;
mod properties;
mod property_sets;
mod registry;
mod single_item;
mod smithing;
mod stonecutter_recipes;
mod types;

#[rustfmt::skip]
#[path = "../generated/vanilla_slot_display_types.rs"]
pub mod vanilla_slot_display_types;

pub use brewing::{BrewingInput, BrewingRecipe, PotionIngredient};
pub use crafting::{
    BannerDuplicateRecipe, BookCloningRecipe, CraftingInput, CraftingRecipe, DecoratedPotRecipe,
    DyeRecipe, FireworkRocketRecipe, FireworkStarFadeRecipe, FireworkStarRecipe, ImbueRecipe,
    MapExtendingRecipe, MapRecipeData, PositionedCraftingInput, RepairItemRecipe, ShapedRecipe,
    ShapelessRecipe, ShieldDecorationRecipe, TransmuteRecipe,
};
pub use display::{RecipeDisplay, SlotDisplay, vanilla_recipe_display_types};
pub use display_set::{RecipeDisplayEntry, RecipeDisplaySet};
pub use ingredient::Ingredient;
pub use properties::{
    CookingBookCategory, CraftingBookCategory, PlacementInfo, RecipeBookCategory,
    RecipeBookCategoryKind, RecipeBookCategoryRef, RecipeBookCategoryRegistry,
    RecipeBookProperties, RecipeProperties, vanilla_recipe_book_categories,
};
pub use property_sets::{RecipeProperty, RecipePropertySets};
pub use registry::{
    CachedRecipeCheck, RecipeRegistry, TypedRecipeRef, TypedRecipeSet, UntypedRecipeRef,
};
pub use single_item::{CookingRecipe, SingleItemRecipeInput, StonecuttingRecipe};
pub use smithing::{
    SmithingRecipe, SmithingRecipeInput, SmithingTransformRecipe, SmithingTrimRecipe,
};
pub use stonecutter_recipes::{StonecutterRecipeEntry, StonecutterRecipeSet};
pub(crate) use types::ErasedRecipe;
pub use types::{
    Recipe, RecipeData, RecipeInput, RecipeMatches, RecipeType, RecipeTypeEntry,
    RecipeTypeEntryRef, RecipeTypeRegistry, vanilla_recipe_types,
};
