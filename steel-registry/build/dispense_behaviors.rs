use heck::ToShoutySnakeCase;
use proc_macro2::{Ident, Span, TokenStream};
use quote::{format_ident, quote};
use serde_json::Value;

use crate::generator_functions::read_sorted_from_dir;
use crate::nbt::{NbtCompoundOrder, NbtValueHint, generate_nbt_tag};

pub(crate) fn build() -> TokenStream {
    let mut stream = quote! {
        use crate::dispense_behavior::{DispenseBehavior, DispenseBehaviorRegistry};
        use simdnbt::owned::{NbtCompound, NbtList, NbtTag};
        use steel_utils::Identifier;
    };

    let mut register_stream = TokenStream::new();
    for (name, behaviors) in read_sorted_from_dir::<Value>("dispense_behavior") {
        let ident = Ident::new(&name.to_shouty_snake_case(), Span::call_site());
        let nbt_fn = format_ident!("{name}_nbt");

        let nbt = generate_nbt_tag(
            &behaviors,
            NbtValueHint::Infer,
            NbtCompoundOrder::DispenseBehavior,
        );

        stream.extend(quote! {
            fn #nbt_fn() -> NbtTag {
                #nbt
            }

            pub static #ident: DispenseBehavior = DispenseBehavior {
                key: Identifier::vanilla_static(#name),
                nbt: #nbt_fn,
            };
        });
        register_stream.extend(quote! {
            registry.register(&#ident);
        });
    }

    stream.extend(quote! {
        pub fn register_dispense_behaviors(registry: &mut DispenseBehaviorRegistry) {
            #register_stream
        }
    });

    stream
}
