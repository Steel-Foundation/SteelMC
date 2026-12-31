//! Shared build-time compiler for loot conditions and advancement criteria.
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

use heck::ToShoutySnakeCase;
pub(crate) use proc_macro2::{Ident, Span, TokenStream};
pub(crate) use quote::{format_ident, quote};
use serde::de::DeserializeOwned;

use crate::DATAPACK_ROOT;

pub(crate) mod conditions;
pub(crate) mod model;
pub(crate) mod numbers;
mod predicates;

/// Build-time compiler state. No JSON or executable AST is shipped to the server.
#[derive(Default)]
pub(crate) struct Compiler {
    pub(crate) resumable: bool,
    pub(crate) definitions: TokenStream,
    pub(crate) next_id: usize,
    reference_stack: BTreeSet<PathBuf>,
}

impl Compiler {
    /// Creates a compiler that emits resumable (async) loot operations.
    pub(crate) fn resumable() -> Self {
        Self {
            resumable: true,
            ..Self::default()
        }
    }

    pub(crate) fn call(&self, expression: TokenStream) -> TokenStream {
        if self.resumable {
            quote! { #expression.await }
        } else {
            expression
        }
    }

    pub(crate) fn continuation(&self, body: TokenStream) -> TokenStream {
        if self.resumable {
            quote! { Box::pin(async move { #body }) }
        } else {
            quote! {{ #body }}
        }
    }

    pub(crate) fn emit(&self, item: TokenStream) -> TokenStream {
        if self.resumable {
            quote! { output.emit(ctx, #item).await }
        } else {
            quote! { output(ctx, #item) }
        }
    }

    pub(crate) fn output_function(&mut self, name: &Ident, body: TokenStream) {
        let definition = if self.resumable {
            quote! { pub(super) fn #name<'a>(ctx: &'a mut LootContext<'_>, output: &'a mut dyn LootOutput) -> LootFuture<'a> { Box::pin(async move { #body }) } }
        } else {
            quote! { fn #name(ctx: &mut LootContext<'_>, output: &mut LootOutput<'_>) -> OperationResult<()> { #body } }
        };
        self.definitions.extend(definition);
    }

    pub(crate) fn decorated_output(&self, modifier: &Ident, body: TokenStream) -> TokenStream {
        if self.resumable {
            quote! {
                let modifiers: [LootModifier; 1] = [#modifier];
                let mut modified = ModifiedLootOutput::new(output, &modifiers);
                let output: &mut dyn LootOutput = &mut modified;
                #body
            }
        } else {
            quote! { with_modifier(ctx, output, #modifier, |ctx, output| { #body }) }
        }
    }

    pub(crate) fn read_input<T: DeserializeOwned>(path: &Path) -> T {
        let source = fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        serde_json::from_str(&source).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    pub(crate) fn with_reference<T: DeserializeOwned, R>(
        &mut self,
        directory: &str,
        key: &str,
        compile: impl FnOnce(&mut Self, &T) -> R,
    ) -> R {
        let path = key
            .strip_prefix("minecraft:")
            .unwrap_or_else(|| panic!("Non-vanilla {directory} reference {key}"));
        let path = Path::new(DATAPACK_ROOT)
            .join(directory)
            .join(format!("{path}.json"));
        assert!(
            self.reference_stack.insert(path.clone()),
            "Recursive reference {}",
            path.display()
        );
        let input = Self::read_input(&path);
        let result = compile(self, &input);
        self.reference_stack.remove(&path);
        result
    }

    pub(crate) fn name(&mut self, prefix: &str) -> Ident {
        let id = self.next_id;
        self.next_id += 1;
        format_ident!("{prefix}_{id}")
    }
}

pub(crate) fn ident(key: &str) -> Ident {
    let key = key.strip_prefix("minecraft:").unwrap_or(key);
    Ident::new(
        &key.replace(['/', '.'], "_").to_shouty_snake_case(),
        Span::call_site(),
    )
}

pub(crate) fn identifier(key: &str) -> TokenStream {
    let (namespace, path) = key.split_once(':').unwrap_or(("minecraft", key));
    quote! { steel_utils::Identifier::new_static(#namespace, #path) }
}
