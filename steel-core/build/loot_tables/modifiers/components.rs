use std::collections::BTreeMap;

use serde::Deserialize;

use crate::loot_tables::{
    Compiler, TokenStream, ident, identifier,
    model::{
        CompileModifier, Condition, ContextFloatProvider, ContextIntProvider, EntityTarget, Holder,
        HolderSet,
    },
    quote,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetInstrument {
    pub options: HolderSet,
    pub condition: Option<Holder<Condition>>,
}

impl CompileModifier for SetInstrument {
    fn compile(&self, _compiler: &mut Compiler) -> TokenStream {
        let Self { options, .. } = self;
        let options = match options {
            HolderSet::Single(key) if key.starts_with('#') => {
                let tag = identifier(&key[1..]);
                quote! {{
                    let Some(instruments) = REGISTRY.instruments.get_tag(&#tag) else {
                        return ctx.unsupported("missing instrument tag");
                    };
                    instruments
                }}
            }
            HolderSet::Single(key) => {
                let key = ident(key);
                quote! { vec![&steel_registry::vanilla_instruments::#key] }
            }
            HolderSet::List(keys) => {
                let instruments = keys.iter().map(|key| {
                    let key = ident(key);
                    quote! { &steel_registry::vanilla_instruments::#key }
                });
                quote! { vec![#(#instruments),*] }
            }
        };
        quote! { let options = #options;
            if !options.is_empty() { let index = ctx.rng.next_i32_bounded(options.len() as i32) as usize;
                item.set(steel_registry::data_components::vanilla_components::INSTRUMENT,
                    steel_registry::data_components::InstrumentComponent::new(steel_registry::RegistryHolder::reference(options[index])));
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetPotion {
    pub id: String,
    pub condition: Option<Holder<Condition>>,
}

impl CompileModifier for SetPotion {
    fn compile(&self, _compiler: &mut Compiler) -> TokenStream {
        let potion = ident(&self.id);
        quote! { crate::loot::modifiers::set_potion(item, &steel_registry::vanilla_potions::#potion); }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetDamage {
    pub damage: ContextFloatProvider,
    #[serde(default)]
    pub add: bool,
    pub condition: Option<Holder<Condition>>,
}

impl CompileModifier for SetDamage {
    fn compile(&self, compiler: &mut Compiler) -> TokenStream {
        let Self { damage, add, .. } = self;
        let damage = compiler.float_provider(damage);
        // Vanilla only evaluates the provider for damageable items, so others
        // must not consume loot RNG.
        quote! {
            if item.is_damageable_item() {
                let damage = #damage;
                crate::loot::modifiers::set_damage(item, damage, #add);
            } else {
                log::warn!("Couldn't set damage of loot item {} {}", item.count(), item.item().key);
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetEnchantments {
    #[serde(default)]
    pub enchantments: BTreeMap<String, ContextIntProvider>,
    #[serde(default)]
    pub add: bool,
    pub condition: Option<Holder<Condition>>,
}

impl CompileModifier for SetEnchantments {
    fn compile(&self, compiler: &mut Compiler) -> TokenStream {
        let Self {
            enchantments, add, ..
        } = self;
        let enchantments = enchantments.iter().map(|(key, value)| {
                    let key = identifier(key);
                    let level = compiler.int_provider(value);
                    quote! { let level = #level; crate::loot::modifiers::set_enchantment(item, #key, level, #add); }
                }).collect::<Vec<_>>();
        quote! {
            if item.is(&vanilla_items::BOOK) { item.set_item(&vanilla_items::ENCHANTED_BOOK.key); }
            if item.get_enchantments_for_crafting().is_some() { #(#enchantments)* }
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CopyComponents {
    source: CopyComponentsSource,
    pub include: Option<Vec<String>>,
    pub exclude: Option<Vec<String>>,
    pub condition: Option<Holder<Condition>>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum CopyComponentsSource {
    Entity(EntityTarget),
    Other(String),
}

impl CompileModifier for CopyComponents {
    fn compile(&self, _compiler: &mut Compiler) -> TokenStream {
        let Self {
            source,
            include,
            exclude,
            ..
        } = self;
        let include = include.as_ref().map_or(quote! { None }, |keys| {
            let keys = keys.iter().map(|key| identifier(key));
            quote! { Some(&[#(#keys),*]) }
        });
        let exclude = exclude
            .iter()
            .flatten()
            .map(|key| identifier(key))
            .collect::<Vec<_>>();
        match source {
            CopyComponentsSource::Entity(target) => {
                let target = target.compile();
                quote! {
                    crate::loot::modifiers::copy_entity_components(ctx, item, #target, #include, &[#(#exclude),*]);
                }
            }
            CopyComponentsSource::Other(source) if source == "block_entity" => quote! {
                crate::loot::block_data::copy_components(ctx, item, #include, &[#(#exclude),*]);
            },
            CopyComponentsSource::Other(source) if source == "tool" => quote! {
                if let Some(tool) = ctx.tool {
                    let include: Option<&[steel_utils::Identifier]> = #include;
                    let exclude: &[steel_utils::Identifier] = &[#(#exclude),*];
                    let mut components = steel_registry::data_components::DataComponentMap::new();
                    for index in 0..REGISTRY.data_components.len() {
                        if let Some(entry) = REGISTRY.data_components.by_id(index)
                            && !exclude.contains(&entry.key)
                            && include.is_none_or(|include| include.contains(&entry.key))
                            && let Some(data) = tool.get_effective_value_raw(&entry.key)
                            && !components.set_raw(entry.key.clone(), data.clone())
                        {
                            return ctx.unsupported("invalid tool component in copy_components");
                        }
                    }
                    item.apply_components(components, |_| true);
                }
            },
            CopyComponentsSource::Other(_) => {
                Compiler::unsupported_modifier("minecraft:copy_components")
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CopyState {
    block: String,
    properties: Vec<String>,
    pub condition: Option<Holder<Condition>>,
}

impl CompileModifier for CopyState {
    fn compile(&self, _compiler: &mut Compiler) -> TokenStream {
        let block = ident(&self.block);
        let properties = &self.properties;
        quote! {
            crate::loot::block_data::copy_state(ctx, item, &steel_registry::vanilla_blocks::#block, &[#(#properties),*]);
        }
    }
}
