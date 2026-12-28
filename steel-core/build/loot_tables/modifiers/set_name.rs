use serde::{Deserialize, Deserializer, de::Error as _};
use simdnbt::owned::NbtTag;
use text_components::TextComponent;

use steel_registry::data_components::vanilla_components::WrittenBookContent;

use crate::loot_tables::{
    Compiler, TokenStream,
    model::{CompileModifier, Condition, EntityTarget, Holder},
    nbt::{compile_tag, read_literal},
    quote,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetName {
    name: Option<Name>,
    entity: Option<EntityTarget>,
    #[serde(default)]
    target: Target,
    pub condition: Option<Holder<Condition>>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Target {
    #[default]
    CustomName,
    ItemName,
}

impl CompileModifier for SetName {
    fn compile(&self, compiler: &mut Compiler) -> TokenStream {
        let Some(name) = &self.name else {
            return quote! {};
        };
        let name = name.compile(compiler);
        let name = if let Some(entity) = &self.entity {
            let entity = entity.compile();
            quote! { crate::loot::text::LootTextResolver::new(ctx, #entity).resolve(#name) }
        } else {
            name
        };
        let target = match self.target {
            Target::CustomName => {
                quote! { steel_registry::data_components::vanilla_components::CUSTOM_NAME }
            }
            Target::ItemName => {
                quote! { steel_registry::data_components::vanilla_components::ITEM_NAME }
            }
        };
        quote! { item.set(#target, #name); }
    }
}

pub(super) struct Name(NbtTag);

impl<'de> Deserialize<'de> for Name {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::from_nbt(read_literal(deserializer)?).map_err(D::Error::custom)
    }
}

impl Name {
    pub(super) fn from_nbt(tag: NbtTag) -> Result<Self, String> {
        TextComponent::try_from_nbt(&tag).map_err(|error| error.to_string())?;
        Ok(Self(tag))
    }

    pub(super) fn from_page(tag: NbtTag) -> Result<Self, String> {
        WrittenBookContent::decode_page(&tag)
            .map(|_| Self(tag))
            .ok_or_else(|| {
                format!(
                    "invalid written book page or page exceeds {} characters",
                    WrittenBookContent::PAGE_LENGTH
                )
            })
    }

    pub(super) fn compile(&self, compiler: &mut Compiler) -> TokenStream {
        if let NbtTag::String(value) = &self.0 {
            let text = value.to_str();
            return quote! { text_components::TextComponent::const_plain(#text) };
        }
        let value = compile_tag(&self.0);
        let text = compiler.cache_modifier_value(
            quote! { Result<text_components::TextComponent, text_components::nbt::ComponentDecodeError> },
            quote! { text_components::TextComponent::try_from_nbt(&#value) },
        );
        quote! {
            #text.as_ref()
                .map_err(|error| crate::loot::OperationError::InvalidText(error.to_string()))?
                .clone()
        }
    }
}
