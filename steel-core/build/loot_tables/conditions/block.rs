use std::slice;

use serde::Deserialize;

use crate::loot_tables::{
    Compiler, TokenStream, ident,
    model::{CompileCondition, HolderSet, ItemPredicate, StateProperties},
    quote,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SurvivesExplosion {}

impl CompileCondition for SurvivesExplosion {
    fn compile(&self, _compiler: &mut Compiler) -> TokenStream {
        quote! { ctx.explosion_radius.is_none_or(|radius| ctx.rng.next_f32() <= 1.0 / radius) }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MatchBlock {
    // TODO: Support tags, ranged state properties, and block-entity NBT/component predicates.
    pub blocks: HolderSet,
    #[serde(default)]
    pub state: StateProperties,
}

impl CompileCondition for MatchBlock {
    fn compile(&self, _compiler: &mut Compiler) -> TokenStream {
        let Self { blocks, state, .. } = self;
        let blocks = match blocks {
            HolderSet::Single(block) => slice::from_ref(block),
            HolderSet::List(blocks) => blocks.as_slice(),
        };
        let blocks = blocks.iter().map(|block| ident(block));
        let properties = state
            .iter()
            .map(|(name, expected)| {
                quote! { state.get_property_str(#name).is_some_and(|value| value == #expected) }
            })
            .collect::<Vec<_>>();
        quote! {
            ctx.block_state.is_some_and(|state| {
                [#(&steel_registry::vanilla_blocks::#blocks),*].contains(&state.get_block())
                    #(&& #properties)*
            })
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MatchTool {
    // TODO: Accept an absent predicate while retaining the required tool check.
    pub predicate: ItemPredicate,
}

impl CompileCondition for MatchTool {
    fn compile(&self, _compiler: &mut Compiler) -> TokenStream {
        let Self { predicate, .. } = self;
        let predicate = Compiler::item_predicate(predicate);
        quote! { ctx.tool.is_some_and(|item| #predicate) }
    }
}
