use serde::{Deserialize, Deserializer, de::Error as _};
use serde_json::value::RawValue;
use simdnbt::owned::NbtCompound;

use steel_utils::nbt::{parse_nbt_path, parse_snbt_compound};

use super::ContextSource;
use crate::loot_tables::{
    Compiler, TokenStream, identifier,
    model::{CompileModifier, Condition, Holder},
    nbt::{compile_compound, json_to_nbt},
    quote,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetCustomData {
    #[serde(deserialize_with = "custom_data")]
    tag: NbtCompound,
    pub condition: Option<Holder<Condition>>,
}

impl CompileModifier for SetCustomData {
    fn compile(&self, _compiler: &mut Compiler) -> TokenStream {
        let tag = compile_compound(&self.tag);
        quote! {{
            let tag = #tag;
            crate::loot::custom_data::set_custom_data(item, &tag)?;
        }}
    }
}

fn custom_data<'de, D: Deserializer<'de>>(deserializer: D) -> Result<NbtCompound, D::Error> {
    let value = <&RawValue>::deserialize(deserializer)?;
    if value.get().starts_with('"') {
        let snbt: String = serde_json::from_str(value.get()).map_err(D::Error::custom)?;
        return parse_snbt_compound(&snbt).map_err(D::Error::custom);
    }
    json_to_nbt(value)
        .map_err(D::Error::custom)?
        .into_compound()
        .ok_or_else(|| D::Error::custom("expected an NBT compound"))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CopyCustomData {
    source: NbtProvider,
    ops: Vec<CopyOperation>,
    pub condition: Option<Holder<Condition>>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum NbtProvider {
    Inline(ContextSource),
    Typed(TypedProvider),
}

#[derive(Deserialize)]
#[serde(tag = "type", deny_unknown_fields)]
enum TypedProvider {
    #[serde(rename = "minecraft:context", alias = "context")]
    Context { target: ContextSource },
    #[serde(rename = "minecraft:storage", alias = "storage")]
    Storage { source: String },
}

impl NbtProvider {
    fn compile(&self) -> TokenStream {
        match self {
            Self::Inline(source) | Self::Typed(TypedProvider::Context { target: source }) => {
                match source {
                    ContextSource::Entity(target) => {
                        let target = target.compile();
                        quote! { NbtProvider::Entity(#target) }
                    }
                    ContextSource::BlockEntity(_) => quote! { NbtProvider::BlockEntity },
                }
            }
            Self::Typed(TypedProvider::Storage { source }) => {
                let id = identifier(source);
                quote! { NbtProvider::Storage(#id) }
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CopyOperation {
    #[serde(deserialize_with = "validated_path")]
    source: String,
    #[serde(deserialize_with = "validated_path")]
    target: String,
    op: CopyStrategy,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum CopyStrategy {
    Replace,
    Append,
    Merge,
}

fn validated_path<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let path = String::deserialize(deserializer)?;
    parse_nbt_path(&path).map_err(D::Error::custom)?;
    Ok(path)
}

impl CompileModifier for CopyCustomData {
    fn compile(&self, compiler: &mut Compiler) -> TokenStream {
        let provider = self.source.compile();
        let ops = self.ops.iter().map(|operation| {
            let CopyOperation { source, target, op } = operation;
            let op = match op {
                CopyStrategy::Replace => quote! { Replace },
                CopyStrategy::Append => quote! { Append },
                CopyStrategy::Merge => quote! { Merge },
            };
            let paths = compiler.cache_modifier_value(
                quote! {
                    Result<(steel_utils::nbt::NbtPath, steel_utils::nbt::NbtPath), steel_utils::nbt::NbtPathError>
                },
                quote! { Ok((steel_utils::nbt::parse_nbt_path(#source)?, steel_utils::nbt::parse_nbt_path(#target)?)) },
            );
            quote! {{
                let (source, target) = #paths.as_ref().map_err(|_| crate::loot::OperationError::InvalidCustomData)?;
                CopyOperation { source, target, strategy: CopyStrategy::#op }
            }}
        });
        quote! {{
            use crate::loot::custom_data::{CopyOperation, CopyStrategy, NbtProvider, copy_custom_data};
            copy_custom_data(ctx, item, #provider, &[#(#ops),*])?;
        }}
    }
}
