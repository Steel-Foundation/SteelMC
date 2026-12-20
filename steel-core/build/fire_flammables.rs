use std::{collections::BTreeMap, fs};

use quote::quote;
use serde::Deserialize;

use crate::to_block_ident;

#[derive(Deserialize)]
struct FireOdds {
    ignite: i32,
    burn: i32,
}

pub fn build() -> String {
    println!("cargo:rerun-if-changed=build/fire_flammables.json");

    let flammables_json = fs::read_to_string("build/fire_flammables.json")
        .expect("Failed to read fire_flammables.json");
    let flammables_raw: BTreeMap<String, FireOdds> =
        serde_json::from_str(&flammables_json).expect("Failed to parse fire_flammables.json");

    let flammables: Vec<proc_macro2::TokenStream> = flammables_raw
        .iter()
        .map(|(name, odds)| {
            let block = to_block_ident(name);
            let ignite = odds.ignite;
            let burn = odds.burn;
            quote! { b if b == &vanilla_blocks::#block => (#ignite, #burn), }
        })
        .collect();

    let output = quote! {
        //! Generated fire flammability odds from vanilla `FireBlock`.

        use steel_registry::blocks::BlockRef;
        use steel_registry::vanilla_blocks;

        /// Ignite and burn odds of a block. Both are zero when it cannot burn.
        #[must_use]
        #[inline]
        pub fn odds(block: BlockRef) -> (i32, i32) {
            match block {
                #(#flammables)*
                _ => (0, 0),
            }
        }
    };

    output.to_string()
}
