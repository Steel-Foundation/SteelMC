use heck::ToShoutySnakeCase;
use proc_macro2::{Ident, Span, TokenStream};
use quote::quote;
use serde::Deserialize;

use steel_utils::Identifier;

use crate::generator_functions::read_json_asset;

#[derive(Deserialize)]
struct CommandTypeEntry {
    id: i32,
    key: Identifier,
}

pub(crate) fn argument_types() -> TokenStream {
    build_ids("build_assets/command_argument_types.json")
}

pub(crate) fn suggestion_types() -> TokenStream {
    build_ids("build_assets/command_suggestion_types.json")
}

fn build_ids(asset: &str) -> TokenStream {
    let entries: Vec<CommandTypeEntry> = read_json_asset(asset);
    entries
        .iter()
        .map(|entry| {
            let ident = Ident::new(&entry.key.path.to_shouty_snake_case(), Span::call_site());
            let id = entry.id;
            quote! { pub const #ident: i32 = #id; }
        })
        .collect()
}
