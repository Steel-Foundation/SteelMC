use std::slice;

use heck::ToUpperCamelCase;
use serde::Deserialize;

use crate::loot_tables::{
    Compiler, TokenStream, ident, identifier,
    model::{CompileModifier, Condition, ContextFloatProvider, Holder, yes},
    quote,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetAttributes {
    modifiers: Vec<AttributeModifier>,
    #[serde(default = "yes")]
    replace: bool,
    pub condition: Option<Holder<Condition>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AttributeModifier {
    id: String,
    attribute: String,
    operation: String,
    amount: ContextFloatProvider,
    slot: Slots,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Slots {
    Single(String),
    List(Vec<String>),
}

impl CompileModifier for SetAttributes {
    fn compile(&self, compiler: &mut Compiler) -> TokenStream {
        let initial = if self.replace {
            quote! { ItemAttributeModifiers::empty() }
        } else {
            quote! { item.get_or_default(ATTRIBUTE_MODIFIERS, ItemAttributeModifiers::empty()) }
        };
        let modifiers = self
            .modifiers
            .iter()
            .map(|modifier| modifier.compile(compiler))
            .collect::<Vec<_>>();
        let declaration = if modifiers.is_empty() {
            quote! { let modifiers = #initial; }
        } else {
            quote! { let mut modifiers = #initial; }
        };
        quote! {
            use steel_registry::data_components::vanilla_components::{ATTRIBUTE_MODIFIERS, ItemAttributeModifiers};
            #declaration
            #(#modifiers)*
            item.set(ATTRIBUTE_MODIFIERS, modifiers);
        }
    }
}

impl AttributeModifier {
    fn compile(&self, compiler: &mut Compiler) -> TokenStream {
        let id = identifier(&self.id);
        let attribute = ident(&self.attribute);
        let operation = quote::format_ident!("{}", self.operation.to_upper_camel_case());
        let slots = match &self.slot {
            Slots::Single(slot) => slice::from_ref(slot),
            Slots::List(slots) => slots.as_slice(),
        };
        assert!(!slots.is_empty(), "Empty loot attribute modifier slot list");
        let count = slots.len() as i32;
        let slots = slots.iter().map(|slot| {
            quote::format_ident!(
                "{}",
                slot.replace("hand", "_hand")
                    .trim_start_matches('_')
                    .to_upper_camel_case()
            )
        });
        let amount = compiler.float_provider(&self.amount);
        quote! {
            let slots = [#(steel_registry::equipment::EquipmentSlotGroup::#slots),*];
            let slot = slots[ctx.rng.next_i32_bounded(#count) as usize];
            let amount = f64::from(#amount);
            let attribute = steel_registry::vanilla_attributes::#attribute;
            let id = #id;
            modifiers.modifiers.retain(|entry| entry.attribute.key != attribute.key || entry.id != id);
            modifiers.modifiers.push(steel_registry::data_components::components::ItemAttributeModifierEntry {
                attribute, id, amount, slot,
                operation: steel_registry::attribute::AttributeModifierOperation::#operation,
                display: steel_registry::data_components::components::ItemAttributeModifierDisplay::Default,
            });
        }
    }
}
