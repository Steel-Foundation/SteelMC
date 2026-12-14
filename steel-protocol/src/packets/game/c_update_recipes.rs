//! Recipe item sets and stonecutter options synchronized on join.

use std::io::{Error, ErrorKind, Result, Write};

use steel_macros::ClientPacket;
use steel_registry::packets::play::C_UPDATE_RECIPES;
use steel_registry::recipe::{
    Ingredient, RecipeProperty, RecipePropertySets, RecipeRegistry, vanilla_recipe_types,
    vanilla_slot_display_types,
};
use steel_registry::{RegistryEntry as _, RegistryHolderSet};
use steel_utils::codec::VarInt;
use steel_utils::serial::WriteTo;

#[derive(ClientPacket)]
#[packet_id(Play = C_UPDATE_RECIPES)]
pub struct CUpdateRecipes {
    pub property_sets: &'static RecipePropertySets,
    pub recipes: &'static RecipeRegistry,
}

impl WriteTo for CUpdateRecipes {
    fn write(&self, writer: &mut impl Write) -> Result<()> {
        VarInt::from(RecipeProperty::ALL.len()).write(writer)?;
        for property in RecipeProperty::ALL {
            property.key().write(writer)?;
            let items = self.property_sets.items(property);
            VarInt::from(items.len()).write(writer)?;
            for item in items {
                VarInt::from(item.id()).write(writer)?;
            }
        }

        let stonecutting = self.recipes.by_type(&vanilla_recipe_types::STONECUTTING);
        VarInt::from(stonecutting.len()).write(writer)?;
        for recipe in stonecutting.iter() {
            let recipe = recipe.data();
            let input = match &recipe.ingredient {
                Ingredient::Item(item) => RegistryHolderSet::Direct(vec![*item]),
                Ingredient::Choice(items) => RegistryHolderSet::Direct(items.to_vec()),
                Ingredient::Tag(tag) => RegistryHolderSet::from_tag(*tag),
                Ingredient::Empty => {
                    return Err(Error::new(
                        ErrorKind::InvalidData,
                        "Empty stonecutter ingredient",
                    ));
                }
            };
            input.write(writer)?;
            VarInt(vanilla_slot_display_types::ITEM_STACK).write(writer)?;
            recipe.result.write(writer)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use steel_registry::item_stack_template::ItemStackTemplate;
    use steel_registry::items::Item;
    use steel_registry::{REGISTRY, init_vanilla_registry, vanilla_items};
    use steel_utils::Identifier;
    use steel_utils::serial::ReadFrom;

    use super::*;

    #[test]
    fn update_recipes_serializes_cooking_sets_and_stonecutter_options() {
        init_vanilla_registry();
        let packet = CUpdateRecipes {
            property_sets: &REGISTRY.recipe_property_sets,
            recipes: &REGISTRY.recipes,
        };
        let mut bytes = Vec::new();
        packet
            .write(&mut bytes)
            .expect("encode recipe synchronization");
        let mut cursor = Cursor::new(bytes.as_slice());

        let count = VarInt::read(&mut cursor).expect("property set count").0;
        let mut sets = Vec::new();
        for _ in 0..count {
            let key = Identifier::read(&mut cursor).expect("property set key");
            let size = VarInt::read(&mut cursor).expect("property set size").0;
            let items = (0..size)
                .map(|_| VarInt::read(&mut cursor).expect("property set item"))
                .collect::<Vec<_>>();
            sets.push((key, items));
        }
        let contains = |property: RecipeProperty, item: &Item| {
            sets.iter().any(|(key, items)| {
                *key == property.key() && items.contains(&VarInt::from(item.id()))
            })
        };
        assert!(contains(
            RecipeProperty::FurnaceInput,
            &vanilla_items::RAW_IRON
        ));
        assert!(contains(
            RecipeProperty::BlastFurnaceInput,
            &vanilla_items::RAW_IRON
        ));
        assert!(!contains(
            RecipeProperty::SmokerInput,
            &vanilla_items::RAW_IRON
        ));
        assert!(contains(RecipeProperty::SmokerInput, &vanilla_items::BEEF));
        assert!(contains(
            RecipeProperty::CampfireInput,
            &vanilla_items::BEEF
        ));

        let options = VarInt::read(&mut cursor)
            .expect("stonecutter option count")
            .0;
        let mut found_stone_slab = false;
        for _ in 0..options {
            let input =
                RegistryHolderSet::<Item>::read(&mut cursor).expect("stonecutter ingredient");
            let display = VarInt::read(&mut cursor).expect("stonecutter result display");
            assert_eq!(display.0, vanilla_slot_display_types::ITEM_STACK);
            let result = ItemStackTemplate::read(&mut cursor).expect("stonecutter result template");
            found_stone_slab |= input.contains(&vanilla_items::STONE)
                && result.create().is(&vanilla_items::STONE_SLAB);
        }
        assert!(found_stone_slab);
        assert_eq!(cursor.position(), bytes.len() as u64);
    }
}
