use std::collections::BTreeMap;

use proc_macro2::TokenStream;
use quote::{ToTokens, quote};
use serde::Deserialize;
use serde_json::Value;

use steel_utils::Identifier;

#[derive(Deserialize)]
#[expect(
    dead_code,
    reason = "criterion inputs are deserialized ahead of trigger-specific code generation"
)]
pub(crate) struct CriterionJson {
    trigger: Identifier,
    #[serde(default)]
    conditions: Value,
}

impl ToTokens for CriterionJson {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        tokens.extend(quote! {
            crate::advancement::criterion::Criterion::new(
                &crate::advancement::criterion::IMPOSSIBLE_TRIGGER,
                crate::advancement::criterion::ImpossibleTrigger,
            ) // TODO when predicate are implemented
        });
    }
}

pub(crate) fn parse_criteria(list: &BTreeMap<String, CriterionJson>) -> TokenStream {
    let criteria = list.iter().map(|(k, v)| {
        quote! { (#k.to_owned(), #v) }
    });
    quote! {
        BTreeMap::from([#(#criteria),*])
    }
}
