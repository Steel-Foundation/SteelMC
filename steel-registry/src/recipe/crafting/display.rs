use super::{CraftingRecipe, ImbueRecipe, TransmuteRecipe};
use crate::data_components::vanilla_components::DYE;
use crate::item_stack_template::ItemStackTemplate;
use crate::items::ItemRegistry;
use crate::recipe::{RecipeDisplay, SlotDisplay};
use crate::vanilla_items;

impl CraftingRecipe {
    pub(super) fn displays(&self, items: &ItemRegistry) -> Vec<RecipeDisplay> {
        let station = SlotDisplay::Item(&vanilla_items::CRAFTING_TABLE);
        match self {
            Self::Shaped(recipe) => vec![RecipeDisplay::Shaped {
                width: recipe.width,
                height: recipe.height,
                ingredients: recipe.pattern.iter().map(SlotDisplay::from).collect(),
                result: SlotDisplay::from(&recipe.result),
                station,
            }],
            Self::Shapeless(recipe) => vec![RecipeDisplay::Shapeless {
                ingredients: recipe.ingredients.iter().map(SlotDisplay::from).collect(),
                result: SlotDisplay::from(&recipe.result),
                station,
            }],
            Self::Transmute(recipe) => recipe.displays(&station, items),
            Self::Dye(recipe) => {
                let target = SlotDisplay::from(&recipe.target);
                let dye = SlotDisplay::OnlyWithComponent {
                    source: Box::new(SlotDisplay::from(&recipe.dye)),
                    component: DYE.key().clone(),
                };
                vec![RecipeDisplay::Shapeless {
                    ingredients: vec![target.clone(), dye.clone()],
                    result: SlotDisplay::Dyed {
                        dye: Box::new(dye),
                        target: Box::new(target),
                    },
                    station,
                }]
            }
            Self::Imbue(recipe) => vec![recipe.display(station)],
            Self::DecoratedPot(_)
            | Self::BannerDuplicate(_)
            | Self::BookCloning(_)
            | Self::FireworkRocket(_)
            | Self::FireworkStar(_)
            | Self::FireworkStarFade(_)
            | Self::MapExtending(_)
            | Self::RepairItem(_)
            | Self::ShieldDecoration(_) => Vec::new(),
        }
    }
}

impl TransmuteRecipe {
    fn displays(&self, station: &SlotDisplay, items: &ItemRegistry) -> Vec<RecipeDisplay> {
        let material = SlotDisplay::from(&self.material);
        (self.min_material_count..=self.max_material_count)
            .map(|material_count| {
                let mut ingredients = vec![SlotDisplay::from(&self.input)];
                ingredients.resize(1 + material_count, material.clone());
                RecipeDisplay::Shapeless {
                    ingredients,
                    result: self.result_display(self.result_count(material_count), items),
                    station: station.clone(),
                }
            })
            .collect()
    }

    fn result_display(&self, count: i32, items: &ItemRegistry) -> SlotDisplay {
        if let Some(result) = &self.result {
            return SlotDisplay::ItemStack(result.copy_with_count(count));
        }
        SlotDisplay::Composite(
            self.input
                .items_in(items)
                .into_iter()
                .map(|item| SlotDisplay::ItemStack(ItemStackTemplate::with_count(item, count)))
                .collect(),
        )
    }
}

impl ImbueRecipe {
    const GRID_SIZE: usize = 3;
    const CENTER_SLOT: usize = 4;

    fn display(&self, station: SlotDisplay) -> RecipeDisplay {
        let material = SlotDisplay::from(&self.material);
        let mut ingredients = vec![material; Self::GRID_SIZE * Self::GRID_SIZE];
        ingredients[Self::CENTER_SLOT] =
            SlotDisplay::WithAnyPotion(Box::new(SlotDisplay::from(&self.source)));
        RecipeDisplay::Shaped {
            width: Self::GRID_SIZE,
            height: Self::GRID_SIZE,
            ingredients,
            result: SlotDisplay::WithAnyPotion(Box::new(SlotDisplay::from(&self.result))),
            station,
        }
    }
}
