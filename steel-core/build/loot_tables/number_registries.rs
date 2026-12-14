//! Compiles the vanilla context number registries for lookups by item components.

use std::path::Path;

use proc_macro2::TokenStream;
use quote::{ToTokens, quote};
use serde::de::DeserializeOwned;

use super::{Compiler, collect, numbers::NumberProvider};
use crate::DATAPACK_ROOT;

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
    paths
        .iter()
        .map(|path| {
            let relative = path
                .strip_prefix(&root)
                .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
            let key = relative
                .with_extension("")
                .to_string_lossy()
                .replace('\\', "/");
            let provider = Compiler::read_input(path);
            match provider {
                NumberProvider::Constant(value) => quote! { #key => Some(Constant(#value)), },
                _ => {
                    let value = compile(compiler, &provider);
                    quote! { #key => Some(Contextual(|ctx| #value)), }
                }
            }
        })
        .collect()
}
