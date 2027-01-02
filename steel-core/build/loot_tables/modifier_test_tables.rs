//! Compiled fixtures for container and custom data modifiers.

use serde_json::{Value, json};

// Keep the decimal literals intact for the build-time NBT decoder.
pub(super) const CUSTOM_DATA_TABLE: &str = r#"
{
  "pools": [
    {
      "rolls": 1,
      "entries": [
        {
          "type": "minecraft:item",
          "name": "minecraft:stone",
          "modifier": [
            {
              "type": "minecraft:set_custom_data",
              "tag": "{nested:{kept:1b,replaced:0b},array:[L;1L,2L]}"
            },
            {
              "type": "minecraft:sequence",
              "functions": [
                {
                  "type": "minecraft:set_custom_data",
                  "tag": {
                    "nested": {"replaced": 300},
                    "integers": [1, 40000],
                    "wide": 9007199254740993.0,
                    "scaled_min": -92233720368547758080e-1,
                    "overflow": 9223372036854775808,
                    "fraction": 1.00000000000000000001,
                    "double": 0.1,
                    "underflow": -1e-400,
                    "empty": [],
                    "compound_list": [{"": 1}],
                    "boolean": true
                  }
                }
              ]
            }
          ]
        }
      ]
    }
  ]
}
"#;

#[expect(
    clippy::too_many_lines,
    reason = "The fixture list keeps each complete loot table together"
)]
pub(super) fn inputs() -> impl IntoIterator<Item = (&'static str, Value)> {
    [
        (
            "ENTITY_RESOLVED_TEXT",
            json!({"pools":[{"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:stone","modifier":[
                {"type":"minecraft:set_name","entity":"this","name":[
                    {"selector":"@s[distance=..1]"}," / ",{"score":{"name":"*","objective":"loot_points"}}
                ]},
                {"type":"minecraft:set_lore","entity":"this","mode":"append","lore":[
                    {"nbt":"data.label","entity":"@s","plain":true},
                    {"nbt":"token","storage":"steel:test_loot_text","plain":true},
                    {"nbt":"id","block":"~ ~ ~","plain":true},
                    {"selector":"@e[type=minecraft:chicken]"}
                ]}
            ]}]}]}),
        ),
        (
            "LOOT_TEXT_RESOLUTION_ERROR",
            json!({"pools":[{"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:stone","modifier":
                {"type":"minecraft:set_name","entity":"this","name":{
                    "score":{"name":"@e[type=minecraft:chicken]","objective":"loot_points"}
                }}
            }]}]}),
        ),
        (
            "GENERAL_COMPONENT_PATCH",
            json!({"pools":[{"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:diamond_sword","modifier":
                {"type":"minecraft:set_components","components":{
                    "minecraft:repair_cost":5,
                    "minecraft:unbreakable":{},
                    "!minecraft:damage":{},
                    "minecraft:custom_data":{"counter":70000}
                }}
            }]}]}),
        ),
        (
            "TEXT_COMPONENT_MODIFIERS",
            json!({"pools":[{"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:written_book","modifier":[
                {"type":"minecraft:set_name","name":[{"text":"Guide","color":"gold"},{"keybind":"key.jump"}]},
                {"type":"minecraft:set_lore","mode":"append","lore":[{"text":"Lore","bold":true,"hover_event":{"action":"show_text","value":{"text":"Details"}}}]},
                {"type":"minecraft:set_written_book_pages","mode":"append","pages":[
                    {"raw":{"translate":"filled_map.map","italic":true},"filtered":[{"text":"Filtered"},{"keybind":"key.sneak"}]},
                    {"raw":"Unfiltered","filtered":null}
                ]}
            ]}]}]}),
        ),
        (
            "COPY_ENTITY_COMPONENTS",
            json!({"pools":[{"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:sheep_spawn_egg","modifier":
                {"type":"minecraft:copy_components","source":"this",
                    "include":["minecraft:sheep/color","minecraft:custom_name","minecraft:custom_data"],"exclude":["minecraft:custom_data"]}
            }]}]}),
        ),
        (
            "CONTAINER_CONTENT_MODIFIERS",
            json!({"pools":[
                {"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:chest","modifier":[
                    {"type":"minecraft:set_contents","component":"minecraft:container","entries":[
                        {"type":"minecraft:item","name":"minecraft:diamond","weight":0,
                         "modifier":{"type":"minecraft:set_count","count":65}},
                        {"type":"minecraft:item","name":"minecraft:iron_ingot"},
                        {"type":"minecraft:item","name":"minecraft:copper_ingot"}
                    ]},
                    {"type":"minecraft:modify_contents","component":"minecraft:container","modifier":
                        {"type":"minecraft:filtered","item_filter":{"items":"minecraft:iron_ingot"},"on_pass":{"type":"minecraft:discard"}}}
                ]}]},
                {"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:bundle","modifier":
                    {"type":"minecraft:set_contents","component":"minecraft:bundle_contents","entries":[
                        {"type":"minecraft:item","name":"minecraft:shulker_box"},
                        {"type":"minecraft:item","name":"minecraft:diamond","modifier":{"type":"minecraft:set_count","count":32}},
                        {"type":"minecraft:item","name":"minecraft:iron_ingot","modifier":{"type":"minecraft:set_count","count":16}},
                        {"type":"minecraft:item","name":"minecraft:diamond","modifier":{"type":"minecraft:set_count","count":32}}
                    ]}
                }]},
                {"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:crossbow","modifier":[
                    {"type":"minecraft:set_contents","component":"minecraft:charged_projectiles","entries":[
                        {"type":"minecraft:item","name":"minecraft:spectral_arrow"},
                        {"type":"minecraft:item","name":"minecraft:arrow"}
                    ]},
                    {"type":"minecraft:modify_contents","component":"minecraft:charged_projectiles","modifier":
                        {"type":"minecraft:set_count","count":65}}
                ]}]}
            ]}),
        ),
        (
            "SET_CONTENTS_EXPLORATION_MAP",
            json!({"pools":[{"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:chest","modifier":
                {"type":"minecraft:set_contents","component":"minecraft:container","entries":[
                    {"type":"minecraft:item","name":"minecraft:map","modifier":{"type":"minecraft:exploration_map","destination":"minecraft:buried_treasure"}}
                ]}
            }]}]}),
        ),
        (
            "MODIFY_CONTENTS_EXPLORATION_MAP",
            json!({"pools":[{"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:chest","modifier":[
                {"type":"minecraft:set_contents","component":"minecraft:container","entries":[
                    {"type":"minecraft:item","name":"minecraft:map"}
                ]},
                {"type":"minecraft:modify_contents","component":"minecraft:container","modifier":{"type":"minecraft:exploration_map","destination":"minecraft:buried_treasure"}}
            ]}]}]}),
        ),
        (
            "SET_CONTENTS_ENTRY_ORDER",
            json!({"pools":[{"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:chest","modifier":
                {"type":"minecraft:set_contents","component":"minecraft:container","entries":[
                    {"type":"minecraft:group","children":[
                        {"type":"minecraft:item","name":"minecraft:diamond","modifier":
                            {"type":"minecraft:set_count","count":{"type":"minecraft:uniform","min":1,"max":64}}},
                        {"type":"minecraft:item","name":"minecraft:iron_ingot","condition":
                            {"type":"minecraft:random_chance","chance":0.5}}
                    ]}
                ]}
            }]}]}),
        ),
        (
            "COPY_ENTITY_CUSTOM_DATA",
            json!({"pools":[{"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:stone","modifier":[
                {"type":"minecraft:set_custom_data","tag":"{kept:1b,replaced:0b,appended:[0],merged:{preserved:1b},array:[I;1,2],wrong_type:1b}"},
                {"type":"minecraft:copy_custom_data","source":"this","ops":[
                    {"source":"data.values[]","target":"replaced","op":"replace"},
                    {"source":"data.values[]","target":"appended","op":"append"},
                    {"source":"data.objects[]","target":"merged","op":"merge"},
                    {"source":"data.values[]","target":"wrong_type","op":"append"},
                    {"source":"data.missing","target":"missing","op":"replace"}
                ]}
            ]}]}]}),
        ),
        (
            "COPY_EXTERNAL_CUSTOM_DATA",
            json!({"pools":[
                {"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:stone","modifier":
                    {"type":"minecraft:copy_custom_data","source":{"type":"minecraft:context","target":"block_entity"},
                    "ops":[{"source":"id","target":"block_entity","op":"replace"}]}}]},
                {"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:stone","modifier":
                    {"type":"minecraft:copy_custom_data","source":{"type":"minecraft:storage","source":"steel:loot_fixture"},
                    "ops":[{"source":"stored","target":"storage_value","op":"replace"}]}}]}
            ]}),
        ),
    ]
}
