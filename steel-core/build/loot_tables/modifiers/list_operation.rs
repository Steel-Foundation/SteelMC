use serde::Deserialize;

use crate::loot_tables::{TokenStream, quote};

#[derive(Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum ListOperation {
    Append,
    Insert {
        #[serde(default)]
        offset: u32,
    },
    ReplaceAll,
    ReplaceSection {
        #[serde(default)]
        offset: u32,
        size: Option<u32>,
    },
}

impl ListOperation {
    /// Generates the list operation after evaluating all replacement values.
    /// Invalid offsets and overflow leave the original list intact.
    pub(super) fn compile(
        &self,
        original: TokenStream,
        replacement: TokenStream,
        limit: TokenStream,
    ) -> TokenStream {
        let body = match self {
            Self::ReplaceAll => return replacement,
            Self::Append => quote! { let offset = values.len(); let end = offset; },
            Self::Insert { offset } => quote! { let offset = #offset as usize; let end = offset; },
            Self::ReplaceSection { offset, size } => {
                let size = size.map_or(
                    quote! { replacement.len() },
                    |size| quote! { #size as usize },
                );
                quote! { let offset = #offset as usize; let end = offset.saturating_add(#size).min(values.len()); }
            }
        };
        quote! {{
            let mut values = #original;
            let replacement = #replacement;
            #body
            if offset > values.len() {
                log::error!("Loot list operation offset out of bounds");
            } else if values.len() - (end - offset) + replacement.len() > #limit {
                log::error!("Loot list operation exceeds maximum size");
            } else {
                values.splice(offset..end, replacement);
            }
            values
        }}
    }
}

#[derive(Deserialize)]
pub(super) struct StandaloneList<T> {
    pub values: Vec<T>,
    #[serde(flatten)]
    pub operation: ListOperation,
}
