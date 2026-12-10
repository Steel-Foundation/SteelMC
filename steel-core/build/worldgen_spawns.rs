//! Generates typed chunk-generation spawn tables from vanilla biome attributes.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use proc_macro2::{Ident, TokenStream};
use quote::quote;
use serde::Deserialize;
use serde_json::Value;

use steel_utils::Identifier;

use crate::{DATAPACK_ROOT, to_block_ident};

#[derive(Deserialize)]
struct BiomeAttributes {
    #[serde(default)]
    attributes: BTreeMap<String, Value>,
}

#[derive(Deserialize)]
#[serde(tag = "modifier", content = "argument", rename_all = "snake_case")]
enum NaturalMobSpawns {
    Overlay(NaturalMobSpawnSettings),
}

#[derive(Deserialize)]
struct NaturalMobSpawnSettings {
    spawns_by_category: CreatureCategory,
}

#[derive(Deserialize)]
struct CreatureCategory {
    #[serde(default)]
    creature: Vec<CreatureSpawn>,
}

#[derive(Deserialize)]
struct CreatureSpawn {
    #[serde(rename = "type")]
    entity_type: Identifier,
    #[serde(default = "default_spawn_weight")]
    weight: i32,
    count: CreatureSpawnCount,
}

const fn default_spawn_weight() -> i32 {
    1
}

#[derive(Deserialize)]
#[serde(untagged)]
enum CreatureSpawnCount {
    Constant(i32),
    Provider(SpawnCountProvider),
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum SpawnCountProvider {
    #[serde(rename = "minecraft:uniform")]
    Uniform {
        min_inclusive: i32,
        max_inclusive: i32,
    },
}

fn read_biome_spawns() -> BTreeMap<String, Vec<CreatureSpawn>> {
    let biome_dir = Path::new(DATAPACK_ROOT).join("worldgen/biome");
    println!("cargo:rerun-if-changed={}", biome_dir.display());
    let mut biomes = BTreeMap::new();
    let paths = fs::read_dir(&biome_dir)
        .unwrap_or_else(|error| panic!("Failed to read {}: {error}", biome_dir.display()));
    for path in paths {
        let path = path
            .unwrap_or_else(|error| {
                panic!("Failed to read a biome in {}: {error}", biome_dir.display())
            })
            .path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let name = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or_else(|| panic!("Invalid biome file name: {}", path.display()));
        let source = fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("Failed to read {}: {error}", path.display()));
        let biome: BiomeAttributes = serde_json::from_str(&source).unwrap_or_else(|error| {
            panic!("Invalid biome spawn data in {}: {error}", path.display())
        });
        let Some(spawns) = biome
            .attributes
            .get("minecraft:gameplay/natural_mob_spawns")
        else {
            continue;
        };
        let NaturalMobSpawns::Overlay(settings) = NaturalMobSpawns::deserialize(spawns)
            .unwrap_or_else(|error| panic!("Invalid natural mob spawns in {name}: {error}"));
        if !settings.spawns_by_category.creature.is_empty() {
            biomes.insert(name.to_owned(), settings.spawns_by_category.creature);
        }
    }
    biomes
}

pub(super) fn build(factories: &BTreeMap<&str, (Ident, Ident)>) -> TokenStream {
    let biomes = read_biome_spawns();
    let mut creatures = BTreeMap::new();
    let mut tables = TokenStream::new();
    for (name, spawns) in &biomes {
        let biome = to_block_ident(name);
        let mut cumulative_weight = 0_i32;
        let entries: Vec<_> = spawns
            .iter()
            .filter_map(|entry| {
                assert_eq!(entry.entity_type.namespace, Identifier::VANILLA_NAMESPACE);
                assert!(entry.weight >= 0, "Negative spawn weight in {name}");
                let entity_name = entry.entity_type.path.as_ref();
                // Until all vanilla creatures can spawn, draw only from implemented types.
                // This changes seeded spawn results for biomes whose lists are filtered.
                let implementation = factories.get(entity_name)?;
                creatures.insert(entity_name, implementation);
                let creature = to_block_ident(entity_name);

                cumulative_weight = cumulative_weight
                    .checked_add(entry.weight)
                    .unwrap_or_else(|| panic!("Spawn weight overflow in {name}"));
                let count = match entry.count {
                    CreatureSpawnCount::Constant(count) => quote! { SpawnCount::Constant(#count) },
                    CreatureSpawnCount::Provider(SpawnCountProvider::Uniform {
                        min_inclusive: min,
                        max_inclusive: max,
                    }) => quote! { SpawnCount::Uniform { min: #min, max: #max } },
                };
                Some(quote! { WorldgenCreatureSpawn {
                    creature: &#creature,
                    cumulative_weight: #cumulative_weight,
                    count: #count,
                } })
            })
            .collect();
        if entries.is_empty() {
            continue;
        }
        tables.extend(quote! {{
            static SPAWNS: &[WorldgenCreatureSpawn] = &[#(#entries),*];
            registry.register_worldgen_creature_spawns(&vanilla_biomes::#biome, SPAWNS);
        }});
    }

    let creatures = creatures
        .into_iter()
        .map(|(entity_name, (factory, entity))| {
            let creature = to_block_ident(entity_name);
            quote! {
                static #creature: WorldgenCreature = WorldgenCreature {
                    placement: Placement::new(
                        &vanilla_entities::#creature,
                        vanilla_entities::spawn_placements::#creature,
                        #entity::WORLDGEN_SPAWN_RULE,
                    ),
                    factory: #factory,
                    spawn_group: #entity::WORLDGEN_SPAWN_GROUP,
                };
            }
        });

    quote! {
        pub(crate) fn register_worldgen_creature_spawns(registry: &mut EntityRegistry) {
            use steel_registry::vanilla_biomes;
            use crate::worldgen::spawn::{
                Placement, SpawnCount, WorldgenCreature, WorldgenCreatureSpawn,
            };

            #(#creatures)*
            #tables
        }
    }
}
