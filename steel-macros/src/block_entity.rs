use proc_macro2::TokenStream;
use quote::quote;
use syn::{
    Ident, Path, Token,
    parse::{Parse, ParseStream},
    parse2,
    punctuated::Punctuated,
};

struct Registration {
    block_entity_type: Ident,
    constructor: Path,
}

impl Parse for Registration {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let block_entity_type = input.parse()?;
        input.parse::<Token![=>]>()?;
        let constructor = input.parse()?;
        Ok(Self {
            block_entity_type,
            constructor,
        })
    }
}

struct Registrations {
    registry: Ident,
    entries: Punctuated<Registration, Token![,]>,
}

impl Parse for Registrations {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let registry = input.parse()?;
        input.parse::<Token![,]>()?;
        let entries = Punctuated::parse_terminated(input)?;
        Ok(Self { registry, entries })
    }
}

pub fn register_block_entities(input: TokenStream) -> TokenStream {
    let Registrations { registry, entries } = match parse2(input) {
        Ok(registrations) => registrations,
        Err(error) => return error.into_compile_error(),
    };
    let registrations = entries.iter().map(|registration| {
        let block_entity_type = &registration.block_entity_type;
        let constructor = &registration.constructor;
        quote! {
            #registry.register(
                &::steel_registry::vanilla_block_entity_types::#block_entity_type,
                |level, pos, state| {
                    ::std::sync::Arc::new(#constructor(level, pos, state))
                },
            );
        }
    });

    quote! { #(#registrations)* }
}
