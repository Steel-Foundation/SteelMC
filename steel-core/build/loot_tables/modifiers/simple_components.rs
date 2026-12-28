use std::collections::BTreeMap;

use heck::ToUpperCamelCase;
use serde::Deserialize;

use crate::loot_tables::{
    Compiler, TokenStream, ident, identifier,
    model::{CompileModifier, Condition, ContextIntProvider, Holder, HolderSet},
    quote,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetItem {
    item: String,
    pub condition: Option<Holder<Condition>>,
}

impl CompileModifier for SetItem {
    fn compile(&self, _compiler: &mut Compiler) -> TokenStream {
        let item = ident(&self.item);
        quote! { if !item.is_empty() { item.set_item(&vanilla_items::#item.key); } }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetLootTable {
    loot_table_id: String,
    #[serde(default)]
    seed: i64,
    pub condition: Option<Holder<Condition>>,
}

impl CompileModifier for SetLootTable {
    fn compile(&self, _compiler: &mut Compiler) -> TokenStream {
        let table = ident(&self.loot_table_id);
        let seed = self.seed;
        quote! {
            if !item.is_empty() {
                item.set(steel_registry::data_components::vanilla_components::CONTAINER_LOOT,
                    steel_registry::data_components::components::SeededContainerLoot::new(vanilla_loot_tables::#table.key.clone(), #seed));
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToggleTooltips {
    toggles: BTreeMap<String, bool>,
    pub condition: Option<Holder<Condition>>,
}

impl CompileModifier for ToggleTooltips {
    fn compile(&self, _compiler: &mut Compiler) -> TokenStream {
        let toggles = self.toggles.iter().map(|(key, shown)| {
            let component = ident(key);
            quote! { (steel_registry::data_components::vanilla_components::#component.key().clone(), #shown) }
        });
        quote! { item.toggle_tooltips(&[#(#toggles),*]); }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetRandomPotion {
    options: Option<HolderSet>,
    pub condition: Option<Holder<Condition>>,
}

impl CompileModifier for SetRandomPotion {
    fn compile(&self, _compiler: &mut Compiler) -> TokenStream {
        let options = match &self.options {
            None => {
                return quote! {
                    let count = REGISTRY.potions.len();
                    if count > 0 {
                        let index = ctx.rng.next_i32_bounded(count as i32) as usize;
                        if let Some(potion) = REGISTRY.potions.by_id(index) {
                            crate::loot::modifiers::set_potion(item, potion);
                        }
                    }
                };
            }
            Some(HolderSet::Single(tag)) if tag.starts_with('#') => {
                let tag = identifier(&tag[1..]);
                quote! {{ let Some(potions) = REGISTRY.potions.get_tag(&#tag) else { return ctx.unsupported("missing potion tag"); }; potions }}
            }
            Some(HolderSet::Single(key)) => {
                let key = ident(key);
                quote! { vec![&steel_registry::vanilla_potions::#key] }
            }
            Some(HolderSet::List(keys)) => {
                let keys = keys.iter().map(|key| ident(key));
                quote! { vec![#(&steel_registry::vanilla_potions::#keys),*] }
            }
        };
        quote! {
            let options: Vec<steel_registry::potion::PotionRef> = #options;
            if !options.is_empty() {
                let index = ctx.rng.next_i32_bounded(options.len() as i32) as usize;
                crate::loot::modifiers::set_potion(item, options[index]);
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetRandomDyes {
    number_of_dyes: ContextIntProvider,
    pub condition: Option<Holder<Condition>>,
}

impl CompileModifier for SetRandomDyes {
    fn compile(&self, compiler: &mut Compiler) -> TokenStream {
        let count = compiler.int_provider(&self.number_of_dyes);
        quote! {
            let count = #count;
            if count > 0 {
                use steel_registry::{DyeColor, data_components::vanilla_components::{DYED_COLOR, DyedItemColor}};
                let dyes = (0..count).map(|_| DyeColor::VALUES[ctx.rng.next_i32_bounded(DyeColor::VALUES.len() as i32) as usize]).collect::<Vec<_>>();
                let color = DyedItemColor::apply_dyes(item.get(DYED_COLOR).copied(), &dyes);
                *item = item.copy_with_count(1);
                item.set(DYED_COLOR, color);
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetBannerPattern {
    patterns: Vec<BannerLayer>,
    append: bool,
    pub condition: Option<Holder<Condition>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BannerLayer {
    pattern: String,
    color: String,
}

impl CompileModifier for SetBannerPattern {
    fn compile(&self, _compiler: &mut Compiler) -> TokenStream {
        let layers = self.patterns.iter().map(|layer| {
            let pattern = ident(&layer.pattern);
            let color = quote::format_ident!("{}", layer.color.to_upper_camel_case());
            quote! { BannerPatternLayer::new(steel_registry::RegistryHolder::reference(&steel_registry::vanilla_banner_patterns::#pattern), steel_registry::DyeColor::#color) }
        });
        let original = if self.append {
            quote! { item.get(BANNER_PATTERNS).map_or_else(Vec::new, |patterns| patterns.layers().to_vec()) }
        } else {
            quote! { Vec::new() }
        };
        quote! {
            use steel_registry::data_components::vanilla_components::{BANNER_PATTERNS, BannerPatternLayers, BannerPatternLayer};
            let mut layers = #original;
            let added: Vec<BannerPatternLayer> = vec![#(#layers),*];
            layers.extend(added);
            item.set(BANNER_PATTERNS, BannerPatternLayers::new(layers));
        }
    }
}
