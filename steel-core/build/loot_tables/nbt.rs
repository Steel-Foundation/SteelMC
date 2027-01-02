use std::{collections::BTreeMap, fs, io::Cursor, path::Path, sync::LazyLock};

use serde::{Deserialize, Deserializer, de::Error as _};
use serde_json::value::RawValue;
use sha2::{Digest, Sha256};
use simdnbt::owned::{NbtCompound, NbtTag, read_tag};

use steel_utils::nbt::{nbt_list_values, parse_snbt};

use super::{TokenStream, quote};
use crate::DATAPACK_ROOT;

const REGENERATION_INSTRUCTIONS: &str =
    "Regenerate steel-core/build_assets/loot_nbt.json with SteelExtractor's extractLootNbt task.";

#[derive(Deserialize)]
struct ExtractedLootNbt {
    minecraft_version: String,
    files: BTreeMap<String, ExtractedLootFile>,
    custom_data_test_table: Box<RawValue>,
}

#[derive(Deserialize)]
struct ExtractedLootFile {
    source_sha256: String,
    value: Box<RawValue>,
}

static EXTRACTED: LazyLock<ExtractedLootNbt> = LazyLock::new(|| {
    let source = include_str!("../../build_assets/loot_nbt.json");
    let extracted: ExtractedLootNbt = serde_json::from_str(source).unwrap_or_else(|error| {
        panic!("Invalid extracted loot NBT: {error}. {REGENERATION_INSTRUCTIONS}")
    });
    let target_version = env!("CARGO_PKG_VERSION")
        .split_once("+mc")
        .map(|(_, version)| version);
    assert_eq!(
        Some(extracted.minecraft_version.as_str()),
        target_version,
        "{REGENERATION_INSTRUCTIONS}",
    );
    extracted
});

pub(super) fn extracted_source(path: &Path) -> Option<&'static str> {
    let relative_path = path.strip_prefix(DATAPACK_ROOT).ok()?;
    let key = relative_path.to_string_lossy().replace('\\', "/");
    let extracted = EXTRACTED.files.get(&key)?;
    let source = fs::read(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    let source_sha256 = hex::encode(Sha256::digest(source));
    assert_eq!(
        source_sha256, extracted.source_sha256,
        "Loot NBT source changed for {key}. {REGENERATION_INSTRUCTIONS}"
    );
    Some(extracted.value.get())
}

pub(super) fn custom_data_test_table() -> &'static str {
    EXTRACTED.custom_data_test_table.get()
}

pub(super) fn read_literal<'de, D: Deserializer<'de>>(deserializer: D) -> Result<NbtTag, D::Error> {
    let bytes = Vec::<u8>::deserialize(deserializer)?;
    read_tag(&mut Cursor::new(bytes.as_slice()))
        .map_err(|error| D::Error::custom(simdnbt::Error::from(error)))
}

pub(super) fn read_list<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<NbtTag>, D::Error> {
    let NbtTag::List(list) = read_literal(deserializer)? else {
        return Err(D::Error::custom("expected an NBT list"));
    };
    Ok(nbt_list_values(&list))
}

/// Serializes an explicitly typed test fixture in the extractor's input format.
pub(super) fn test_literal(snbt: &str) -> Vec<u8> {
    let tag = parse_snbt(snbt).unwrap_or_else(|error| panic!("Invalid SNBT loot fixture: {error}"));
    let mut bytes = Vec::new();
    tag.write(&mut bytes);
    bytes
}

pub(super) fn compile_compound(tag: &NbtCompound) -> TokenStream {
    if tag.is_empty() {
        return quote! { simdnbt::owned::NbtCompound::new() };
    }
    let entries = tag.iter().map(|(key, value)| {
        let key = key.to_str();
        let value = compile_tag(value);
        quote! { tag.insert(#key, #value); }
    });
    quote! {{
        let mut tag = simdnbt::owned::NbtCompound::new();
        #(#entries)*
        tag
    }}
}

pub(super) fn compile_tag(tag: &NbtTag) -> TokenStream {
    let value = match tag {
        NbtTag::Byte(value) => quote! { Byte(#value) },
        NbtTag::Short(value) => quote! { Short(#value) },
        NbtTag::Int(value) => quote! { Int(#value) },
        NbtTag::Long(value) => quote! { Long(#value) },
        NbtTag::Float(value) => {
            let bits = value.to_bits();
            quote! { Float(f32::from_bits(#bits)) }
        }
        NbtTag::Double(value) => {
            let bits = value.to_bits();
            quote! { Double(f64::from_bits(#bits)) }
        }
        NbtTag::ByteArray(values) => quote! { ByteArray(vec![#(#values),*]) },
        NbtTag::String(value) => {
            let value = value.to_str();
            quote! { String(#value.into()) }
        }
        NbtTag::List(list) => {
            let values = list.as_nbt_tags();
            if values.is_empty() {
                return quote! { simdnbt::owned::NbtTag::List(simdnbt::owned::NbtList::Empty) };
            }
            let values = values.iter().map(compile_tag);
            quote! { List(simdnbt::owned::NbtList::from(vec![#(#values),*])) }
        }
        NbtTag::Compound(value) => {
            let value = compile_compound(value);
            quote! { Compound(#value) }
        }
        NbtTag::IntArray(values) => quote! { IntArray(vec![#(#values),*]) },
        NbtTag::LongArray(values) => quote! { LongArray(vec![#(#values),*]) },
    };
    quote! { simdnbt::owned::NbtTag::#value }
}
