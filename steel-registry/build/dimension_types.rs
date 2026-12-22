#![expect(
    clippy::unwrap_used,
    reason = "build script must fail immediately on invalid extracted dimension type data"
)]

use std::fs;

use heck::ToShoutySnakeCase;
use proc_macro2::{Ident, Span, TokenStream};
use quote::quote;
use serde::Deserialize;

use crate::environment_attributes::SupportedAttributes;
use crate::generator_functions::generate_option;

#[derive(Deserialize, Debug)]
pub struct DimensionTypeJson {
    /// Every attribute entry, for the typed environment attribute map.
    #[serde(default)]
    attributes: serde_json::Map<String, serde_json::Value>,

    #[serde(default)]
    has_fixed_time: bool,
    has_skylight: bool,
    has_ceiling: bool,
    coordinate_scale: f64,
    min_y: i32,
    height: i32,
    logical_height: i32,
    infiniburn: String,
    ambient_light: f32,
    monster_spawn_light_level: MonsterSpawnLightLevelJson,
    monster_spawn_block_light_limit: i32,
    has_ender_dragon_fight: bool,

    #[serde(default)]
    skybox: Option<String>,
    #[serde(default)]
    timelines: Option<String>,
    #[serde(default)]
    default_clock: Option<String>,
    #[serde(default)]
    cardinal_light: Option<String>,
}

fn generate_world_clock_ref(clock: Option<&str>) -> TokenStream {
    let Some(clock) = clock else {
        return quote! { None };
    };
    let (namespace, path) = clock
        .split_once(':')
        .expect("world clock identifier missing ':'");
    assert_eq!(
        namespace, "minecraft",
        "expected vanilla world clock identifier, found {clock}"
    );
    let ident = Ident::new(&path.to_shouty_snake_case(), Span::call_site());
    quote! { Some(&crate::vanilla_world_clocks::#ident) }
}

/// Generates the dimension type's `HolderSet<Timeline>`, defaulting a missing
/// field to the empty set.
fn generate_timeline_set(timelines: Option<&str>) -> TokenStream {
    let Some(timelines) = timelines else {
        return quote! { crate::RegistryHolderSet::Direct(Vec::new()) };
    };
    let Some(tag) = timelines.strip_prefix('#') else {
        // A direct set needs a `Vec`, which a generated static cannot hold;
        // vanilla data only references tags.
        panic!("expected a timeline tag in dimension type timelines, found {timelines}");
    };
    let (namespace, path) = tag
        .split_once(':')
        .expect("timeline tag identifier missing ':'");
    assert_eq!(
        namespace, "minecraft",
        "expected vanilla timeline tag, found {tag}"
    );
    let ident = Ident::new(&path.to_shouty_snake_case(), Span::call_site());
    quote! {
        crate::RegistryHolderSet::from_tag(crate::vanilla_timeline_tags::TimelineTag::#ident)
    }
}

#[derive(Deserialize, Debug)]
#[serde(untagged)]
pub enum MonsterSpawnLightLevelJson {
    Simple(i32),
    Complex {
        #[serde(rename = "type")]
        distribution_type: String,
        min_inclusive: i32,
        max_inclusive: i32,
    },
}

fn generate_monster_spawn_light_level(level: &MonsterSpawnLightLevelJson) -> TokenStream {
    match level {
        MonsterSpawnLightLevelJson::Simple(value) => {
            quote! { MonsterSpawnLightLevel::Simple(#value) }
        }
        MonsterSpawnLightLevelJson::Complex {
            distribution_type,
            min_inclusive,
            max_inclusive,
        } => {
            let dist_type = distribution_type.as_str();
            quote! {
                MonsterSpawnLightLevel::Complex {
                    distribution_type: #dist_type,
                    min_inclusive: #min_inclusive,
                    max_inclusive: #max_inclusive,
                }
            }
        }
    }
}

pub(crate) fn build() -> TokenStream {
    let dimension_type_dir =
        "../steel-utils/build_assets/builtin_datapacks/minecraft/dimension_type";
    println!("cargo:rerun-if-changed={dimension_type_dir}");
    let mut dimension_types = Vec::new();

    for entry in fs::read_dir(dimension_type_dir).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();

        if path.extension().and_then(|s| s.to_str()) == Some("json") {
            let dimension_type_name = path.file_stem().unwrap().to_str().unwrap().to_string();
            let content = fs::read_to_string(&path).unwrap();
            let dimension_type: DimensionTypeJson = serde_json::from_str(&content)
                .unwrap_or_else(|e| panic!("Failed to parse {dimension_type_name}: {e}"));

            dimension_types.push((dimension_type_name, dimension_type));
        }
    }

    dimension_types.sort_by(|a, b| a.0.cmp(&b.0));

    let supported_attributes = SupportedAttributes::load();
    let mut stream = TokenStream::new();

    stream.extend(quote! {
        use crate::dimension_type::{
            DimensionType, DimensionTypeRegistry, MonsterSpawnLightLevel,
        };
        use steel_utils::Identifier;
    });

    let mut register_stream = TokenStream::new();
    for (dimension_type_name, dimension_type) in &dimension_types {
        let attributes = supported_attributes.quote_map(&dimension_type.attributes);
        let dimension_type_ident = Ident::new(
            &dimension_type_name.to_shouty_snake_case(),
            Span::call_site(),
        );
        let dimension_type_name_str = dimension_type_name.clone();

        let key = quote! { Identifier::vanilla_static(#dimension_type_name_str) };
        let has_fixed_time = dimension_type.has_fixed_time;
        let has_skylight = dimension_type.has_skylight;
        let has_ceiling = dimension_type.has_ceiling;
        let skybox = generate_option(&dimension_type.skybox.as_deref().map(str::to_owned), |s| {
            let s = s.as_str();
            quote! { #s }
        });
        let cardinal_light = generate_option(
            &dimension_type.cardinal_light.as_deref().map(str::to_owned),
            |s| {
                let s = s.as_str();
                quote! { #s }
            },
        );
        let default_clock = generate_world_clock_ref(dimension_type.default_clock.as_deref());
        let timelines = generate_timeline_set(dimension_type.timelines.as_deref());

        let coordinate_scale = dimension_type.coordinate_scale;
        let min_y = dimension_type.min_y;
        let height = dimension_type.height;
        let logical_height = dimension_type.logical_height;
        let infiniburn = dimension_type.infiniburn.as_str();
        let ambient_light = dimension_type.ambient_light;
        let monster_spawn_light_level =
            generate_monster_spawn_light_level(&dimension_type.monster_spawn_light_level);
        let monster_spawn_block_light_limit = dimension_type.monster_spawn_block_light_limit;
        let has_ender_dragon_fight = dimension_type.has_ender_dragon_fight;

        stream.extend(quote! {
            pub static #dimension_type_ident: DimensionType = DimensionType {
                key: #key,
                has_fixed_time: #has_fixed_time,
                has_skylight: #has_skylight,
                has_ceiling: #has_ceiling,
                coordinate_scale: #coordinate_scale,
                min_y: #min_y,
                height: #height,
                logical_height: #logical_height,
                infiniburn: #infiniburn,
                ambient_light: #ambient_light,
                default_clock: #default_clock,
                timelines: #timelines,
                has_ender_dragon_fight: #has_ender_dragon_fight,
                monster_spawn_light_level: #monster_spawn_light_level,
                monster_spawn_block_light_limit: #monster_spawn_block_light_limit,
                skybox: #skybox,
                cardinal_light: #cardinal_light,
                attributes: #attributes,
            };
        });

        register_stream.extend(quote! {
            registry.register(&#dimension_type_ident);
        });
    }

    stream.extend(quote! {
        pub fn register_dimension_types(registry: &mut DimensionTypeRegistry) {
            #register_stream
        }
    });

    stream
}
