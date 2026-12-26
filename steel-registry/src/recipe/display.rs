use std::io::{Error, Result, Write};

use steel_utils::Identifier;
use steel_utils::codec::VarInt;
use steel_utils::serial::WriteTo;

use super::{Ingredient, vanilla_slot_display_types};
use crate::item_stack_template::ItemStackTemplate;
use crate::items::{Item, ItemRef};
use crate::trim_pattern::TrimPatternRef;
use crate::{REGISTRY, RegistryEntry as _, RegistryExt as _, RegistryHolder, RegistryHolderSet};

pub mod vanilla_recipe_display_types {
    pub const CRAFTING_SHAPELESS: i32 = 0;
    pub const CRAFTING_SHAPED: i32 = 1;
    pub const FURNACE: i32 = 2;
    pub const STONECUTTER: i32 = 3;
    pub const SMITHING: i32 = 4;
}

#[derive(Debug, Clone)]
pub enum SlotDisplay {
    Empty,
    AnyFuel,
    WithAnyPotion(Box<Self>),
    OnlyWithComponent {
        source: Box<Self>,
        component: Identifier,
    },
    Item(ItemRef),
    ItemStack(ItemStackTemplate),
    Tag(RegistryHolderSet<Item>),
    Dyed {
        dye: Box<Self>,
        target: Box<Self>,
    },
    SmithingTrim {
        base: Box<Self>,
        material: Box<Self>,
        pattern: TrimPatternRef,
    },
    Composite(Vec<Self>),
}

impl SlotDisplay {
    const fn type_id(&self) -> i32 {
        match self {
            Self::Empty => vanilla_slot_display_types::EMPTY,
            Self::AnyFuel => vanilla_slot_display_types::ANY_FUEL,
            Self::WithAnyPotion(_) => vanilla_slot_display_types::WITH_ANY_POTION,
            Self::OnlyWithComponent { .. } => vanilla_slot_display_types::ONLY_WITH_COMPONENT,
            Self::Item(_) => vanilla_slot_display_types::ITEM,
            Self::ItemStack(_) => vanilla_slot_display_types::ITEM_STACK,
            Self::Tag(_) => vanilla_slot_display_types::TAG,
            Self::Dyed { .. } => vanilla_slot_display_types::DYED,
            Self::SmithingTrim { .. } => vanilla_slot_display_types::SMITHING_TRIM,
            Self::Composite(_) => vanilla_slot_display_types::COMPOSITE,
        }
    }
}

impl From<&Ingredient> for SlotDisplay {
    fn from(ingredient: &Ingredient) -> Self {
        if ingredient.is_empty() {
            Self::Empty
        } else {
            Self::Tag(ingredient.to_holder_set())
        }
    }
}

impl From<Option<&Ingredient>> for SlotDisplay {
    fn from(ingredient: Option<&Ingredient>) -> Self {
        ingredient.map_or(Self::Empty, Self::from)
    }
}

impl From<&ItemStackTemplate> for SlotDisplay {
    fn from(template: &ItemStackTemplate) -> Self {
        Self::ItemStack(template.clone())
    }
}

impl WriteTo for SlotDisplay {
    fn write(&self, writer: &mut impl Write) -> Result<()> {
        VarInt(self.type_id()).write(writer)?;
        match self {
            Self::Empty | Self::AnyFuel => Ok(()),
            Self::WithAnyPotion(display) => display.write(writer),
            Self::OnlyWithComponent { source, component } => {
                source.write(writer)?;
                let id = REGISTRY
                    .data_components
                    .id_from_key(component)
                    .ok_or_else(|| Error::other(format!("Unknown data component: {component}")))?;
                VarInt::from(id).write(writer)
            }
            Self::Item(item) => VarInt::from(item.id()).write(writer),
            Self::ItemStack(template) => template.write(writer),
            Self::Tag(items) => items.write(writer),
            Self::Dyed { dye, target } => {
                dye.write(writer)?;
                target.write(writer)
            }
            Self::SmithingTrim {
                base,
                material,
                pattern,
            } => {
                base.write(writer)?;
                material.write(writer)?;
                RegistryHolder::reference(*pattern).write(writer)
            }
            Self::Composite(contents) => contents.write(writer),
        }
    }
}

#[derive(Debug, Clone)]
pub enum RecipeDisplay {
    Shapeless {
        ingredients: Vec<SlotDisplay>,
        result: SlotDisplay,
        station: SlotDisplay,
    },
    Shaped {
        width: usize,
        height: usize,
        ingredients: Vec<SlotDisplay>,
        result: SlotDisplay,
        station: SlotDisplay,
    },
    Furnace {
        ingredient: SlotDisplay,
        fuel: SlotDisplay,
        result: SlotDisplay,
        station: SlotDisplay,
        duration: i32,
        experience: f32,
    },
    Stonecutter {
        input: SlotDisplay,
        result: SlotDisplay,
        station: SlotDisplay,
    },
    Smithing {
        template: SlotDisplay,
        base: SlotDisplay,
        addition: SlotDisplay,
        result: SlotDisplay,
        station: SlotDisplay,
    },
}

impl RecipeDisplay {
    const fn type_id(&self) -> i32 {
        match self {
            Self::Shapeless { .. } => vanilla_recipe_display_types::CRAFTING_SHAPELESS,
            Self::Shaped { .. } => vanilla_recipe_display_types::CRAFTING_SHAPED,
            Self::Furnace { .. } => vanilla_recipe_display_types::FURNACE,
            Self::Stonecutter { .. } => vanilla_recipe_display_types::STONECUTTER,
            Self::Smithing { .. } => vanilla_recipe_display_types::SMITHING,
        }
    }
}

impl WriteTo for RecipeDisplay {
    fn write(&self, writer: &mut impl Write) -> Result<()> {
        VarInt(self.type_id()).write(writer)?;
        match self {
            Self::Shapeless {
                ingredients,
                result,
                station,
            } => {
                ingredients.write(writer)?;
                result.write(writer)?;
                station.write(writer)
            }
            Self::Shaped {
                width,
                height,
                ingredients,
                result,
                station,
            } => {
                VarInt::from(*width).write(writer)?;
                VarInt::from(*height).write(writer)?;
                ingredients.write(writer)?;
                result.write(writer)?;
                station.write(writer)
            }
            Self::Furnace {
                ingredient,
                fuel,
                result,
                station,
                duration,
                experience,
            } => {
                ingredient.write(writer)?;
                fuel.write(writer)?;
                result.write(writer)?;
                station.write(writer)?;
                VarInt(*duration).write(writer)?;
                experience.write(writer)
            }
            Self::Stonecutter {
                input,
                result,
                station,
            } => {
                input.write(writer)?;
                result.write(writer)?;
                station.write(writer)
            }
            Self::Smithing {
                template,
                base,
                addition,
                result,
                station,
            } => {
                template.write(writer)?;
                base.write(writer)?;
                addition.write(writer)?;
                result.write(writer)?;
                station.write(writer)
            }
        }
    }
}
