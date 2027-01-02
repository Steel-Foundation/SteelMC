use std::fs;
use std::path::Path;

use heck::ToShoutySnakeCase;
use proc_macro2::TokenStream;
use proc_macro2::{Ident, Span};
use quote::quote;
use rustc_hash::FxHashMap;
use serde::Deserialize;
use serde::de::DeserializeOwned;

use steel_utils::Identifier;

use crate::shared_structs::{
    BiomeCondition, BiomeConditionTarget, ItemStackTemplateJson, SpawnConditionEntry,
    TextComponentJson,
};

pub fn read_json_asset<T: serde::de::DeserializeOwned>(path: &str) -> T {
    println!("cargo:rerun-if-changed={path}");
    let content = fs::read_to_string(path).unwrap_or_else(|e| panic!("Failed to read {path}: {e}"));
    serde_json::from_str(&content).unwrap_or_else(|e| panic!("Failed to parse {path}: {e}"))
}

pub fn sort_contiguous_registry_entries<T>(
    entries: &mut [T],
    path: &str,
    id: impl Fn(&T) -> usize,
) {
    entries.sort_by_key(&id);
    for (expected, entry) in entries.iter().enumerate() {
        let actual = id(entry);
        assert_eq!(
            actual, expected,
            "Expected contiguous ids in {path}: entry at position {expected} has id {actual}"
        );
    }
}

pub fn generate_identifier(resource: &Identifier) -> TokenStream {
    let namespace = resource.namespace.as_ref();
    let path = resource.path.as_ref();
    quote! { Identifier { namespace: Cow::Borrowed(#namespace), path: Cow::Borrowed(#path) } }
}

pub fn generate_sound_event_ref(resource: &Identifier) -> TokenStream {
    assert_eq!(
        resource.namespace.as_ref(),
        "minecraft",
        "vanilla sound event references must use the minecraft namespace: {resource}"
    );

    let ident = Ident::new(&resource.path.to_shouty_snake_case(), Span::call_site());
    quote! { &crate::sound_events::#ident }
}

/// A sound event, either referenced by key or defined inline.
#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum SoundEventHolderJson {
    Reference(Identifier),
    Direct {
        sound_id: Identifier,
        range: Option<f32>,
    },
}

/// Generates a `SoundEventHolder` expression.
pub fn generate_sound_event_holder(sound: &SoundEventHolderJson) -> TokenStream {
    match sound {
        SoundEventHolderJson::Reference(key) => {
            let sound = generate_sound_event_ref(key);
            quote! { crate::sound_event::SoundEventHolder::Registry(#sound) }
        }
        SoundEventHolderJson::Direct { sound_id, range } => {
            let (namespace, path) = (sound_id.namespace.as_ref(), sound_id.path.as_ref());
            let range = generate_option(range, |range| quote! { #range });
            quote! {
                crate::sound_event::SoundEventHolder::Direct {
                    sound_id: steel_utils::Identifier::new_static(#namespace, #path),
                    fixed_range: #range,
                }
            }
        }
    }
}

pub fn generate_option<T, F>(opt: &Option<T>, f: F) -> TokenStream
where
    F: FnOnce(&T) -> TokenStream,
{
    if let Some(val) = opt {
        let inner = f(val);
        quote! { Some(#inner) }
    } else {
        quote! { None }
    }
}

pub fn generate_vec<T, F>(vec: &[T], f: F) -> TokenStream
where
    F: Fn(&T) -> TokenStream,
{
    let items: Vec<_> = vec.iter().map(f).collect();
    quote! { vec![#(#items),*] }
}

pub fn generate_biome_condition(condition: &BiomeCondition) -> TokenStream {
    let condition_type = condition.condition_type.as_str();
    let biomes = generate_biome_condition_target(&condition.biomes);

    quote! {
        BiomeCondition {
            condition_type: #condition_type,
            biomes: #biomes,
        }
    }
}

fn generate_biome_condition_target(target: &BiomeConditionTarget) -> TokenStream {
    match target {
        BiomeConditionTarget::Tag(tag) => {
            let tag = crate::tags::const_path("biome", tag);
            quote! { crate::shared_structs::BiomeConditionTarget::Tag(#tag) }
        }
        BiomeConditionTarget::Direct(biome) => {
            let biome = generate_identifier(biome);
            quote! { crate::shared_structs::BiomeConditionTarget::Direct(#biome) }
        }
    }
}

pub fn generate_spawn_condition_entry(entry: &SpawnConditionEntry) -> TokenStream {
    let priority = entry.priority;
    let condition = generate_option(&entry.condition, generate_biome_condition);

    quote! {
        SpawnConditionEntry {
            priority: #priority,
            condition: #condition,
        }
    }
}
pub fn generate_text_component(component: &TextComponentJson) -> TokenStream {
    let translate = component.translate.as_str();
    let Some(color) = component.color.as_deref() else {
        return quote! {
            TextComponent::translated(TranslatedMessage::new(#translate, None))
        };
    };
    let color = generate_text_color(color);
    quote! {
        TextComponent {
            content: text_components::content::Content::Translate(
                TranslatedMessage::new(#translate, None),
            ),
            format: text_components::format::Format {
                color: Some(#color),
                ..Default::default()
            },
            children: vec![],
            interactions: text_components::interactivity::Interactivity::new(),
        }
    }
}

pub fn generate_item_stack_template(template: &ItemStackTemplateJson) -> TokenStream {
    let name = Ident::new(&template.id.path.to_shouty_snake_case(), Span::call_site());
    let count = template.count;
    quote! {
        ItemStackTemplate::with_count(&*vanilla_items::#name,#count)
    }
}

fn generate_text_color(color: &str) -> TokenStream {
    match color {
        "black" => quote! { text_components::format::Color::Black },
        "dark_blue" => quote! { text_components::format::Color::DarkBlue },
        "dark_green" => quote! { text_components::format::Color::DarkGreen },
        "dark_aqua" => quote! { text_components::format::Color::DarkAqua },
        "dark_red" => quote! { text_components::format::Color::DarkRed },
        "dark_purple" => quote! { text_components::format::Color::DarkPurple },
        "gold" => quote! { text_components::format::Color::Gold },
        "gray" => quote! { text_components::format::Color::Gray },
        "dark_gray" => quote! { text_components::format::Color::DarkGray },
        "blue" => quote! { text_components::format::Color::Blue },
        "green" => quote! { text_components::format::Color::Green },
        "aqua" => quote! { text_components::format::Color::Aqua },
        "red" => quote! { text_components::format::Color::Red },
        "light_purple" => quote! { text_components::format::Color::LightPurple },
        "yellow" => quote! { text_components::format::Color::Yellow },
        "white" => quote! { text_components::format::Color::White },
        _ => generate_rgb_text_color(color),
    }
}

fn generate_rgb_text_color(color: &str) -> TokenStream {
    let Some(hex) = color.strip_prefix('#').filter(|hex| {
        hex.len() == 6 && hex.is_ascii() && hex.bytes().all(|byte| byte.is_ascii_hexdigit())
    }) else {
        panic!("Unknown text color: {color}");
    };
    let red = u8::from_str_radix(&hex[0..2], 16)
        .unwrap_or_else(|_| panic!("Invalid red channel in text color: {color}"));
    let green = u8::from_str_radix(&hex[2..4], 16)
        .unwrap_or_else(|_| panic!("Invalid green channel in text color: {color}"));
    let blue = u8::from_str_radix(&hex[4..6], 16)
        .unwrap_or_else(|_| panic!("Invalid blue channel in text color: {color}"));
    quote! { text_components::format::Color::Rgb(#red, #green, #blue) }
}

pub fn read_variants_from_dir<T: DeserializeOwned>(subdir: &str) -> Vec<(String, T)> {
    let mut out = read_sorted_from_dir(subdir);
    let order = extracted_variant_order(subdir);
    out.sort_by_key(|(name, _)| {
        order
            .iter()
            .position(|ordered| ordered == name)
            .unwrap_or_else(|| panic!("Unknown vanilla {subdir} variant in extracted data: {name}"))
    });
    assert_eq!(
        out.len(),
        order.len(),
        "Expected {} vanilla {subdir} variants, got {}",
        order.len(),
        out.len()
    );
    out
}

/// Reads every JSON file directly inside a builtin datapack directory, sorted by name.
pub fn read_sorted_from_dir<T: DeserializeOwned>(subdir: &str) -> Vec<(String, T)> {
    let dir = format!("../steel-utils/build_assets/builtin_datapacks/minecraft/{subdir}");
    println!("cargo:rerun-if-changed={dir}/");
    let mut out = Vec::new();
    for entry in fs::read_dir(&dir).unwrap_or_else(|e| panic!("Failed to read {dir}: {e}")) {
        let path = entry
            .unwrap_or_else(|e| panic!("Failed to read entry in {dir}: {e}"))
            .path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let name = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or_else(|| panic!("Invalid file name in {dir}: {}", path.display()))
            .to_string();
        let content = fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("Failed to read {}: {e}", path.display()));
        let value: T = serde_json::from_str(&content)
            .unwrap_or_else(|e| panic!("Failed to parse {name}: {e}"));
        out.push((name, value));
    }
    out.sort_by(|(a, _), (b, _)| a.cmp(b));
    out
}

pub(crate) trait ResourceData<T> {
    fn new_data(key: String, value: T) -> Self;

    fn name() -> &'static str;
}
pub fn read_resources<G: DeserializeOwned, T: ResourceData<G>>(dir: &Path) -> Vec<T> {
    let mut resources = Vec::new();
    read_resources_from_dir(dir, dir, &mut resources);
    resources
}

pub fn read_resources_from_dir<G: DeserializeOwned, T: ResourceData<G>>(
    root: &Path,
    dir: &Path,
    advancements: &mut Vec<T>,
) {
    let entries = fs::read_dir(dir).unwrap_or_else(|error| {
        panic!(
            "Cannot read {} directory {}: {error}",
            T::name(),
            dir.display()
        )
    });
    for entry in entries {
        let entry = entry.unwrap_or_else(|error| {
            panic!(
                "Cannot read an entry in {} directory {}: {error}",
                T::name(),
                dir.display()
            )
        });
        let path = entry.path();
        if path.is_dir() {
            read_resources_from_dir(root, &path, advancements);
            continue;
        }
        if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
            continue;
        }
        let key = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .with_extension("")
            .to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/");
        let source = fs::read_to_string(&path).unwrap_or_else(|error| {
            panic!("Cannot read {} {}: {error}", T::name(), path.display())
        });
        let value: G = serde_json::from_str(&source)
            .unwrap_or_else(|e| panic!("Cannot parse {} {}: {e}", T::name(), path.display()));

        advancements.push(T::new_data(key, value));
    }
}

#[derive(Deserialize)]
struct ExtractedVariantRegistryEntry {
    id: usize,
    key: String,
}

fn extracted_variant_order(subdir: &str) -> Vec<String> {
    const ASSET: &str = "build_assets/entity_variant_registries.json";

    let mut registries: FxHashMap<String, Vec<ExtractedVariantRegistryEntry>> =
        read_json_asset(ASSET);
    let mut entries = registries
        .remove(subdir)
        .unwrap_or_else(|| panic!("Missing vanilla {subdir} registry in {ASSET}"));
    sort_contiguous_registry_entries(&mut entries, ASSET, |entry| entry.id);

    entries
        .into_iter()
        .map(|entry| {
            let Some(key) = entry.key.strip_prefix("minecraft:") else {
                panic!(
                    "Expected vanilla {subdir} registry key in {ASSET}, got {}",
                    entry.key
                );
            };
            key.to_owned()
        })
        .collect()
}
