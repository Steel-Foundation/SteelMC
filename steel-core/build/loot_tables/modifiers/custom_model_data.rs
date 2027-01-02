use serde::Deserialize;

use super::list_operation::StandaloneList;
use crate::loot_tables::{
    Compiler, TokenStream,
    model::{CompileModifier, Condition, ContextFloatProvider, ContextIntProvider, Holder},
    quote,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetCustomModelData {
    floats: Option<StandaloneList<ContextFloatProvider>>,
    flags: Option<StandaloneList<bool>>,
    strings: Option<StandaloneList<String>>,
    colors: Option<StandaloneList<ColorProvider>>,
    pub condition: Option<Holder<Condition>>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ColorProvider {
    Provider(ContextIntProvider),
    Rgb([f32; 3]),
}

impl ColorProvider {
    fn compile(&self, compiler: &mut Compiler) -> TokenStream {
        match self {
            Self::Provider(provider) => compiler.int_provider(provider),
            Self::Rgb(channels) => {
                let [red, green, blue] =
                    channels.map(|channel| ((channel * 255.0).floor() as i32) & 0xff);
                let value =
                    (0xff00_0000_u32 | (red as u32) << 16 | (green as u32) << 8 | blue as u32)
                        as i32;
                quote! { #value }
            }
        }
    }
}

impl CompileModifier for SetCustomModelData {
    fn compile(&self, compiler: &mut Compiler) -> TokenStream {
        let floats = compile_list(
            self.floats.as_ref(),
            quote! { original.floats().to_vec() },
            |value| compiler.float_provider(value),
        );
        let flags = compile_list(
            self.flags.as_ref(),
            quote! { original.flags().to_vec() },
            |value| quote! { #value },
        );
        let strings = compile_list(
            self.strings.as_ref(),
            quote! { original.strings().to_vec() },
            |value| quote! { #value.to_owned() },
        );
        let colors = compile_list(
            self.colors.as_ref(),
            quote! { original.colors().to_vec() },
            |value| value.compile(compiler),
        );
        quote! {
            use steel_registry::data_components::vanilla_components::{CUSTOM_MODEL_DATA, CustomModelData};
            let original = item.get_or_default(CUSTOM_MODEL_DATA, CustomModelData::EMPTY);
            let _ = &original;
            item.set(CUSTOM_MODEL_DATA, CustomModelData::new(#floats, #flags, #strings, #colors));
        }
    }
}

fn compile_list<T>(
    list: Option<&StandaloneList<T>>,
    original: TokenStream,
    compile: impl FnMut(&T) -> TokenStream,
) -> TokenStream {
    let Some(list) = list else {
        return original;
    };
    let values = list.values.iter().map(compile).collect::<Vec<_>>();
    list.operation.compile(
        original,
        quote! { vec![#(#values),*] },
        quote! { i32::MAX as usize },
    )
}
