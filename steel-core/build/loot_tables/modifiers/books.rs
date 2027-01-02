use serde::{Deserialize, Deserializer, de::Error as _};
use serde_json::value::RawValue;

use super::{list_operation::ListOperation, set_name::Name};
use crate::loot_tables::{
    Compiler, TokenStream,
    model::{CompileModifier, Condition, Holder},
    nbt::json_to_nbt,
    quote,
};

#[derive(Deserialize)]
#[serde(untagged)]
enum Filtered<T> {
    Full { raw: T, filtered: Option<T> },
    Plain(T),
}

impl<T> Filtered<T> {
    fn compile(&self, mut value: impl FnMut(&T) -> TokenStream) -> TokenStream {
        let (raw, filtered) = match self {
            Self::Full { raw, filtered } => (value(raw), filtered.as_ref().map(value)),
            Self::Plain(raw) => (value(raw), None),
        };
        let filtered = filtered.map_or(quote! { None }, |value| quote! { Some(#value) });
        quote! { steel_registry::data_components::vanilla_components::Filterable::new(#raw, #filtered) }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetBookCover {
    title: Option<Filtered<String>>,
    author: Option<String>,
    generation: Option<i32>,
    pub condition: Option<Holder<Condition>>,
}

impl CompileModifier for SetBookCover {
    fn compile(&self, _compiler: &mut Compiler) -> TokenStream {
        let title = self
            .title
            .as_ref()
            .map_or(quote! { original.title().clone() }, |title| {
                title.compile(|value| quote! { #value.to_owned() })
            });
        let author = self.author.as_ref().map_or(
            quote! { original.author().to_owned() },
            |author| quote! { #author.to_owned() },
        );
        let generation = self.generation.map_or(
            quote! { original.generation() },
            |generation| quote! { #generation },
        );
        quote! {
            use steel_registry::data_components::vanilla_components::{WRITTEN_BOOK_CONTENT, WrittenBookContent};
            let original = item.get_or_default(WRITTEN_BOOK_CONTENT, WrittenBookContent::empty());
            match WrittenBookContent::new(#title, #author, #generation, original.pages().to_vec(), original.resolved()) {
                Ok(book) => item.set(WRITTEN_BOOK_CONTENT, book),
                Err(error) => log::error!("Invalid loot book cover: {error}"),
            }
        }
    }
}

#[derive(Deserialize)]
pub struct SetWritableBookPages {
    pages: Vec<Filtered<String>>,
    #[serde(flatten)]
    operation: ListOperation,
    pub condition: Option<Holder<Condition>>,
}

impl CompileModifier for SetWritableBookPages {
    fn compile(&self, _compiler: &mut Compiler) -> TokenStream {
        let pages = self
            .pages
            .iter()
            .map(|page| page.compile(|value| quote! { #value.to_owned() }));
        let pages = self.operation.compile(quote! { item.get(WRITABLE_BOOK_CONTENT).map_or_else(Vec::new, |book| book.pages().to_vec()) }, quote! { vec![#(#pages),*] }, quote! { WritableBookContent::MAX_PAGES });
        quote! {
            use steel_registry::data_components::vanilla_components::{WRITABLE_BOOK_CONTENT, WritableBookContent};
            match WritableBookContent::new(#pages) {
                Ok(book) => item.set(WRITABLE_BOOK_CONTENT, book),
                Err(error) => log::error!("Invalid loot writable book pages: {error}"),
            }
        }
    }
}

#[derive(Deserialize)]
pub struct SetWrittenBookPages {
    #[serde(deserialize_with = "written_pages")]
    pages: Vec<Filtered<Name>>,
    #[serde(flatten)]
    operation: ListOperation,
    pub condition: Option<Holder<Condition>>,
}

fn written_pages<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<Filtered<Name>>, D::Error> {
    #[derive(Deserialize)]
    struct FullPage<'a> {
        #[serde(borrow)]
        raw: &'a RawValue,
        #[serde(borrow)]
        filtered: Option<&'a RawValue>,
    }

    let parse_page = |page| {
        let tag = json_to_nbt(page).map_err(D::Error::custom)?;
        Name::from_page(tag).map_err(D::Error::custom)
    };
    Vec::<&RawValue>::deserialize(deserializer)?
        .into_iter()
        .map(|page| {
            if page.get().starts_with('{')
                && let Ok(FullPage { raw, filtered }) = serde_json::from_str(page.get())
            {
                return Ok(Filtered::Full {
                    raw: parse_page(raw)?,
                    filtered: filtered.map(parse_page).transpose()?,
                });
            }
            parse_page(page).map(Filtered::Plain)
        })
        .collect()
}

impl CompileModifier for SetWrittenBookPages {
    fn compile(&self, compiler: &mut Compiler) -> TokenStream {
        let pages = self
            .pages
            .iter()
            .map(|page| page.compile(|value| value.compile(compiler)));
        let pages = self.operation.compile(
            quote! { original.pages().to_vec() },
            quote! { vec![#(#pages),*] },
            quote! { i32::MAX as usize },
        );
        quote! {
            use steel_registry::data_components::vanilla_components::{WRITTEN_BOOK_CONTENT, WrittenBookContent};
            let original = item.get_or_default(WRITTEN_BOOK_CONTENT, WrittenBookContent::empty());
            match WrittenBookContent::new(original.title().clone(), original.author().to_owned(), original.generation(), #pages, false) {
                Ok(book) => item.set(WRITTEN_BOOK_CONTENT, book),
                Err(error) => log::error!("Invalid loot written book pages: {error}"),
            }
        }
    }
}
