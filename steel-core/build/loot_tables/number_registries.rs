//! Compiles the vanilla context number registries for lookups by item components.

use std::{collections::BTreeMap, path::Path};

use proc_macro2::TokenStream;
use quote::{ToTokens, quote};
use serde::de::DeserializeOwned;

use super::{Compiler, collect};
use crate::{DATAPACK_ROOT, compiler::numbers::NumberProvider};

pub(super) fn build(compiler: &mut Compiler) -> TokenStream {
    let ints = entries(compiler, "context_int_provider", Compiler::int_provider);
    let floats = entries(compiler, "context_float_provider", Compiler::float_provider);
    quote! {
        pub(super) fn context_int_provider(key: &steel_utils::Identifier) -> Option<super::ContextNumberProvider<i32>> {
            use super::ContextNumberProvider::{Constant, Contextual};
            if key.namespace != steel_utils::Identifier::VANILLA_NAMESPACE { return None; }
            match key.path.as_ref() {
                #(#ints)*
                _ => None,
            }
        }
        pub(super) fn context_float_provider(key: &steel_utils::Identifier) -> Option<super::ContextNumberProvider<f32>> {
            use super::ContextNumberProvider::{Constant, Contextual};
            if key.namespace != steel_utils::Identifier::VANILLA_NAMESPACE { return None; }
            match key.path.as_ref() {
                #(#floats)*
                _ => None,
            }
        }
    }
}

fn entries<N: DeserializeOwned + ToTokens, F: DeserializeOwned>(
    compiler: &mut Compiler,
    registry: &str,
    compile: fn(&mut Compiler, &NumberProvider<N, F>) -> TokenStream,
) -> Vec<TokenStream> {
    let root = Path::new(DATAPACK_ROOT).join(registry);
    let mut paths = Vec::new();
    collect(&root, &mut paths);
    paths.sort_unstable();
    let mut arms = Vec::new();
    let mut constants: BTreeMap<String, (TokenStream, Vec<String>)> = BTreeMap::new();
    for path in &paths {
        let relative = path
            .strip_prefix(&root)
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        let key = relative
            .with_extension("")
            .to_string_lossy()
            .replace('\\', "/");
        let provider: NumberProvider<N, F> = Compiler::read_input(path);
        if let NumberProvider::Constant(value) = provider {
            let value = value.into_token_stream();
            let (_, keys) = constants
                .entry(value.to_string())
                .or_insert_with(|| (value, Vec::new()));
            keys.push(key);
        } else {
            let value = compile(compiler, &provider);
            arms.push(quote! { #key => Some(Contextual(|ctx| #value)), });
        }
    }
    arms.extend(
        constants
            .into_values()
            .map(|(value, keys)| quote! { #(#keys)|* => Some(Constant(#value)), }),
    );
    arms
}
