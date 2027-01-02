use std::io::Cursor;

use proc_macro2::Literal;
use serde::{Deserialize, Deserializer, de::Error as _};
use simdnbt::{FromNbtTag, borrow::read_tag};

use steel_registry::data_components::DataComponentPatch;

use crate::loot_tables::{
    Compiler, TokenStream,
    model::{CompileModifier, Condition, Holder},
    nbt::read_literal,
    quote,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetComponents {
    #[serde(deserialize_with = "component_patch")]
    components: Vec<u8>,
    pub condition: Option<Holder<Condition>>,
}

fn component_patch<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
    let tag = read_literal(deserializer)?;
    let mut bytes = Vec::new();
    tag.write(&mut bytes);
    let value = read_tag(&mut Cursor::new(bytes.as_slice())).map_err(D::Error::custom)?;
    steel_registry::init_vanilla_registry();
    DataComponentPatch::from_nbt_tag(value.as_tag())
        .ok_or_else(|| D::Error::custom("invalid persistent loot component patch"))?;
    Ok(bytes)
}

impl CompileModifier for SetComponents {
    fn compile(&self, compiler: &mut Compiler) -> TokenStream {
        let bytes = Literal::byte_string(&self.components);
        let patch = compiler.cache_modifier_value(
            quote! { Option<steel_registry::data_components::DataComponentPatch> },
            quote! { crate::loot::modifiers::decode_component_patch(#bytes) },
        );
        quote! {{
            let patch = #patch.as_ref().ok_or(crate::loot::OperationError::InvalidComponentPatch)?;
            if let Err(error) = item.apply_components_and_validate(patch) {
                log::error!("Failed to apply loot component patch to {}: {error}", item.item().key);
            }
        }}
    }
}
