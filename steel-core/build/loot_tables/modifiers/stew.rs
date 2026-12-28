use std::collections::BTreeSet;

use serde::Deserialize;

use crate::loot_tables::{
    Compiler, TokenStream, ident,
    model::{CompileModifier, Condition, ContextIntProvider, Holder},
    quote,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetStewEffect {
    #[serde(default)]
    effects: Vec<StewEffect>,
    pub condition: Option<Holder<Condition>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StewEffect {
    #[serde(rename = "type")]
    effect: String,
    duration: ContextIntProvider,
}

impl CompileModifier for SetStewEffect {
    fn compile(&self, compiler: &mut Compiler) -> TokenStream {
        if self.effects.is_empty() {
            return TokenStream::new();
        }

        let mut seen = BTreeSet::new();
        let choices = self
            .effects
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                let effect = ident(&entry.effect);
                assert!(
                    seen.insert(effect.to_string()),
                    "Duplicate stew effect {}",
                    entry.effect
                );
                let index = index as i32;
                let duration = compiler.int_provider(&entry.duration);
                quote! { #index => (steel_registry::vanilla_mob_effects::#effect, #duration), }
            })
            .collect::<Vec<_>>();
        let count = self.effects.len() as i32;
        quote! {
            if item.is(&vanilla_items::SUSPICIOUS_STEW) {
                let (effect, duration) = match ctx.rng.next_i32_bounded(#count) {
                    #(#choices)*
                    _ => unreachable!("stew effect index outside the RNG bound"),
                };
                crate::loot::modifiers::add_stew_effect(item, effect, duration);
            }
        }
    }
}
