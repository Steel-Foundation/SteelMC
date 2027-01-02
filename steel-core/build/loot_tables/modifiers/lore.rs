use serde::{Deserialize, Deserializer, de::Error as _};

use steel_registry::data_components::vanilla_components::ItemLore;

use super::{list_operation::ListOperation, set_name::Name};
use crate::loot_tables::{
    Compiler, TokenStream,
    model::{CompileModifier, Condition, EntityTarget, Holder},
    nbt::read_list,
    quote,
};

#[derive(Deserialize)]
pub struct SetLore {
    #[serde(deserialize_with = "lore_lines")]
    lore: Vec<Name>,
    entity: Option<EntityTarget>,
    #[serde(flatten)]
    operation: ListOperation,
    pub condition: Option<Holder<Condition>>,
}

fn lore_lines<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<Name>, D::Error> {
    let lines = read_list(deserializer)?;
    if lines.len() > ItemLore::MAX_LINES {
        return Err(D::Error::custom(format!(
            "loot lore exceeds {} lines",
            ItemLore::MAX_LINES
        )));
    }
    lines
        .into_iter()
        .map(|line| Name::from_nbt(line).map_err(D::Error::custom))
        .collect()
}

impl CompileModifier for SetLore {
    fn compile(&self, compiler: &mut Compiler) -> TokenStream {
        let resolver = self.entity.as_ref().map(|entity| {
            let entity = entity.compile();
            quote! { let resolver = crate::loot::text::LootTextResolver::new(ctx, #entity); }
        });
        let lore = self.lore.iter().map(|line| {
            let text = line.compile(compiler);
            if resolver.is_some() {
                quote! { resolver.resolve(#text) }
            } else {
                text
            }
        });
        let lines = self.operation.compile(
            quote! { item.get(LORE).map_or_else(Vec::new, |lore| lore.lines().to_vec()) },
            quote! { vec![#(#lore),*] },
            quote! { ItemLore::MAX_LINES },
        );
        quote! {
            use steel_registry::data_components::vanilla_components::{LORE, ItemLore};
            #resolver
            match ItemLore::new(#lines) {
                Ok(lore) => item.set(LORE, lore),
                Err(error) => log::error!("Invalid loot lore: {error}"),
            }
        }
    }
}
