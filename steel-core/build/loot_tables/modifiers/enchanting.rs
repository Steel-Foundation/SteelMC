use serde::Deserialize;

use crate::loot_tables::{
    Compiler, TokenStream, ident,
    model::{CompileModifier, Condition, ContextIntProvider, Holder, HolderSet, yes},
    quote,
};

fn enchantment_options(options: Option<&HolderSet>) -> TokenStream {
    match options {
        None => quote! { REGISTRY.enchantments.iter().map(|(_, enchantment)| enchantment) },
        Some(HolderSet::Single(key)) => {
            if let Some(tag) = key.strip_prefix('#') {
                let tag = ident(tag);
                quote! {
                    REGISTRY.enchantments.iter_tag(steel_registry::vanilla_enchantment_tags::EnchantmentTag::#tag)
                }
            } else {
                let enchantment = ident(key);
                quote! { std::iter::once(&steel_registry::vanilla_enchantments::#enchantment) }
            }
        }
        Some(HolderSet::List(keys)) => {
            let enchantments = keys.iter().map(|key| ident(key));
            quote! { [#(&steel_registry::vanilla_enchantments::#enchantments),*].into_iter() }
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnchantRandomly {
    options: Option<HolderSet>,
    #[serde(default = "yes")]
    only_compatible: bool,
    #[serde(default)]
    include_additional_cost_component: bool,
    pub condition: Option<Holder<Condition>>,
}

impl CompileModifier for EnchantRandomly {
    fn compile(&self, _compiler: &mut Compiler) -> TokenStream {
        let options = enchantment_options(self.options.as_ref());
        let only_compatible = self.only_compatible;
        let include_additional_cost = additional_cost(self.include_additional_cost_component);
        quote! {
            crate::loot::enchanting::enchant_randomly(ctx.rng, item, #options, #only_compatible, #include_additional_cost);
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnchantWithLevels {
    levels: ContextIntProvider,
    options: Option<HolderSet>,
    #[serde(default)]
    include_additional_cost_component: bool,
    pub condition: Option<Holder<Condition>>,
}

impl CompileModifier for EnchantWithLevels {
    fn compile(&self, compiler: &mut Compiler) -> TokenStream {
        let levels = compiler.int_provider(&self.levels);
        let options = enchantment_options(self.options.as_ref());
        let include_additional_cost = additional_cost(self.include_additional_cost_component);
        quote! {
            let levels = #levels;
            crate::loot::enchanting::enchant_with_levels(ctx.rng, item, levels, #options, #include_additional_cost);
        }
    }
}

fn additional_cost(enabled: bool) -> TokenStream {
    if enabled {
        quote! { ctx.additional_cost_component_allowed }
    } else {
        quote! { false }
    }
}
