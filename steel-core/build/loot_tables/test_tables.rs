//! Synthetic plugin tables used only to exercise the compiled-function contract.

use serde_json::json;

use super::{Compiler, TokenStream, identifier, model::LootTable, nbt::test_literal as nbt, quote};

fn inputs() -> impl IntoIterator<Item = (&'static str, serde_json::Value)> {
    [
        (
            "EMPTY_ALTERNATIVE",
            json!({"pools":[{"rolls":1,"entries":[{"type":"minecraft:alternatives","children":[{"type":"minecraft:empty"},{"type":"minecraft:item","name":"minecraft:diamond"}]}]}]}),
        ),
        (
            "GROUP_WEIGHT",
            json!({"pools":[{"rolls":1,"entries":[{"type":"minecraft:group","children":[{"type":"minecraft:item","name":"minecraft:diamond"},{"type":"minecraft:item","name":"minecraft:iron_ingot"}]},{"type":"minecraft:item","name":"minecraft:dirt","weight":8}]}]}),
        ),
        (
            "SEQUENCE",
            json!({"pools":[{"rolls":1,"entries":[{"type":"minecraft:sequence","children":[{"type":"minecraft:item","name":"minecraft:diamond"},{"type":"minecraft:item","name":"minecraft:iron_ingot","condition":{"type":"minecraft:random_chance","chance":0.0}},{"type":"minecraft:item","name":"minecraft:dirt"}]}]}]}),
        ),
        (
            "GROUP_SINGLE_FAILURE",
            json!({"pools":[{"rolls":1,"entries":[{"type":"minecraft:alternatives","children":[{"type":"minecraft:group","children":[{"type":"minecraft:item","name":"minecraft:diamond","condition":{"type":"minecraft:random_chance","chance":0.0}}]},{"type":"minecraft:item","name":"minecraft:dirt"}]}]}]}),
        ),
        (
            "MODIFIER_ORDER",
            json!({"modifier":{"type":"minecraft:set_count","count":{"type":"minecraft:uniform","min":1,"max":9},"add":true},"pools":[{"rolls":2,"modifier":{"type":"minecraft:set_count","count":{"type":"minecraft:uniform","min":1,"max":9},"add":true},"entries":[{"type":"minecraft:item","name":"minecraft:diamond","modifier":{"type":"minecraft:set_count","count":{"type":"minecraft:uniform","min":2,"max":5}}}]}]}),
        ),
        (
            "TAG_WEIGHT",
            json!({"pools":[{"rolls":1,"entries":[{"type":"minecraft:tag","items":"#minecraft:creeper_drop_music_discs","expand":true,"weight":2},{"type":"minecraft:item","name":"minecraft:diamond"}]}]}),
        ),
        (
            "UNSUPPORTED_AFTER_OUTPUT",
            json!({"pools":[{"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:diamond"}]},{"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:iron_ingot","modifier":{"type":"minecraft:copy_components","source":"invalid"}}]}]}),
        ),
        (
            "CONDITIONAL_UNSUPPORTED",
            json!({"pools":[{"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:diamond","modifier":{"type":"minecraft:copy_components","source":"invalid","condition":{"type":"minecraft:random_chance","chance":0.0}}}]}]}),
        ),
        (
            "OVERSIZED",
            json!({"pools":[{"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:diamond","modifier":{"type":"minecraft:set_count","count":130}}]}]}),
        ),
        (
            "COMPOSITE_MODIFIER",
            json!({"pools":[{"rolls":1,"entries":[{"type":"minecraft:group","modifier":{"type":"minecraft:set_count","count":3,"add":true},"children":[{"type":"minecraft:item","name":"minecraft:diamond","modifier":{"type":"minecraft:set_count","count":2}}]}]}]}),
        ),
        (
            "PARTIAL_COMPOSITE_MODIFIERS",
            json!({"pools":[{"rolls":1,"entries":[
                {"type":"minecraft:item","name":"minecraft:diamond","modifier":{"type":"minecraft:set_count","count":2}},
                {"type":"minecraft:alternatives","modifier":{"type":"minecraft:set_count","count":3,"add":true},"children":[
                    {"type":"minecraft:sequence","modifier":{"type":"minecraft:set_count","count":5,"add":true},"children":[
                        {"type":"minecraft:item","name":"minecraft:iron_ingot","modifier":{"type":"minecraft:set_count","count":7}},
                        {"type":"minecraft:empty","condition":{"type":"minecraft:random_chance","chance":0.0}},
                        {"type":"minecraft:item","name":"minecraft:gold_ingot"}
                    ]},
                    {"type":"minecraft:item","name":"minecraft:dirt","modifier":{"type":"minecraft:set_count","count":11}}
                ]},
                {"type":"minecraft:item","name":"minecraft:copper_ingot","modifier":{"type":"minecraft:set_count","count":13}}
            ]}]}),
        ),
        (
            "RAW_NESTED",
            json!({"pools":[{"rolls":1,"entries":[{"type":"minecraft:loot_table","value":{"pools":[{"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:diamond","modifier":{"type":"minecraft:set_count","count":130}}]}]},"modifier":{"type":"minecraft:limit_count","limit":{"max":10}}}]}]}),
        ),
        (
            "INSTRUMENT",
            json!({"pools":[{"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:goat_horn","modifier":{"type":"minecraft:set_instrument","options":"#minecraft:regular_goat_horns"}}]}]}),
        ),
        (
            "POTION",
            json!({"pools":[{"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:tipped_arrow","modifier":{"type":"minecraft:set_potion","id":"minecraft:strong_slowness"}}]}]}),
        ),
        (
            "STEW_EFFECTS",
            json!({"pools":[
                {"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:suspicious_stew","modifier":[
                    {"type":"minecraft:set_stew_effect","effects":[{"type":"minecraft:night_vision","duration":{"type":"minecraft:uniform","min":7,"max":10}},{"type":"minecraft:saturation","duration":{"type":"minecraft:uniform","min":2,"max":4}}]},
                    {"type":"minecraft:set_stew_effect","effects":[{"type":"minecraft:weakness","duration":3}]},
                    {"type":"minecraft:set_stew_effect"}
                ]}]},
                {"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:stone","modifier":{"type":"minecraft:set_stew_effect","effects":[{"type":"minecraft:saturation","duration":{"type":"minecraft:uniform","min":1,"max":5}}]}}]}
            ]}),
        ),
        (
            "TRIM_COMPONENT",
            json!({"pools":[{"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:iron_chestplate","modifier":{"type":"minecraft:set_components","components":nbt(r#"{"minecraft:trim":{"material":"minecraft:copper","pattern":"minecraft:bolt"}}"#)}}]}]}),
        ),
        (
            "DAMAGE",
            json!({"pools":[{"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:stone_pickaxe","modifier":{"type":"minecraft:set_damage","damage":0.25}}]},{"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:stone","modifier":{"type":"minecraft:set_damage","damage":{"type":"minecraft:uniform","min":0.0,"max":1.0}}}]}]}),
        ),
        (
            "BOOK_ENCHANTMENT",
            json!({"pools":[{"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:book","modifier":[{"type":"minecraft:set_enchantments","enchantments":{"minecraft:sharpness":10}},{"type":"minecraft:set_enchantments","enchantments":{"minecraft:sharpness":-4},"add":true}]}]}]}),
        ),
        (
            "ATTACKER_LOOTING",
            json!({"pools":[{"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:diamond","modifier":{"type":"minecraft:enchanted_count_increase","enchantment":"minecraft:looting","count":1.0,"limit":3}}]}]}),
        ),
        (
            "PROVIDER_CHANCE",
            json!({"pools":[{"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:diamond","condition":{"type":"minecraft:random_chance","chance":{"type":"minecraft:uniform","min":0.0,"max":1.0}}}]}]}),
        ),
        (
            "ENCHANT_MISSING_COMPONENT",
            json!({"pools":[{"rolls":1,"entries":[{"type":"minecraft:loot_table","value":"minecraft:blocks/diamond_ore","modifier":{"type":"minecraft:set_enchantments","enchantments":{"minecraft:looting":{"type":"minecraft:uniform","min":1,"max":9}}}}]}]}),
        ),
        (
            "FISHING_HOOK_PREDICATES",
            json!({"pools":[
                {"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:stone","condition":{"type":"minecraft:entity_properties","entity":"this","predicate":{"minecraft:type_specific/fishing_hook":{}}}}]},
                {"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:gold_ingot","condition":{"type":"minecraft:entity_properties","entity":"this","predicate":{"minecraft:type_specific/fishing_hook":{"in_open_water":false}}}}]},
                {"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:diamond","condition":{"type":"minecraft:entity_properties","entity":"this","predicate":{"minecraft:type_specific/fishing_hook":{"in_open_water":true}}}}]}
            ]}),
        ),
        (
            "SIMPLE_COMPONENT_MODIFIERS",
            json!({"pools":[
                {"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:chest","modifier":[{"type":"minecraft:set_loot_table","loot_table_id":"minecraft:chests/spawn_bonus_chest","seed":42},{"type":"minecraft:toggle_tooltips","toggles":{"minecraft:container_loot":false}},{"type":"minecraft:set_item","item":"minecraft:barrel"}]}]},
                {"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:potion","modifier":{"type":"minecraft:set_random_potion","options":["minecraft:swiftness","minecraft:strength"]}}]},
                {"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:leather_chestplate","modifier":[{"type":"minecraft:set_count","count":3},{"type":"minecraft:set_random_dyes","number_of_dyes":2}]}]}
            ]}),
        ),
        (
            "LIST_COMPONENT_MODIFIERS",
            json!({"pools":[
                {"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:book","modifier":[
                    {"type":"minecraft:set_lore","lore":nbt(r#"["initial","middle","last"]"#),"mode":"replace_all"},
                    {"type":"minecraft:set_lore","lore":nbt(r#"["new"]"#),"mode":"replace_section","offset":1,"size":1},
                    {"type":"minecraft:set_lore","lore":nbt(r#"["ignored"]"#),"mode":"insert","offset":9},
                    {"type":"minecraft:set_lore","lore":nbt(r#"["appended"]"#),"mode":"append"}
                ]}]},
                {"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:writable_book","modifier":[
                    {"type":"minecraft:set_writable_book_pages","pages":[{"raw":"raw","filtered":"filtered"}],"mode":"replace_all"},
                    {"type":"minecraft:set_writable_book_pages","pages":["next"],"mode":"append"}
                ]}]},
                {"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:written_book","modifier":[
                    {"type":"minecraft:set_book_cover","title":"Loot","author":"Steel","generation":1},
                    {"type":"minecraft:set_written_book_pages","pages":nbt(r#"["first"]"#),"mode":"append"}
                ]}]},
                {"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:firework_star","modifier":[
                    {"type":"minecraft:set_firework_explosion","shape":"star","colors":[16711680]},
                    {"type":"minecraft:set_firework_explosion","twinkle":true}
                ]}]},
                {"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:firework_rocket","modifier":[
                    {"type":"minecraft:set_fireworks","flight_duration":3,"explosions":{"mode":"replace_all","values":[{"shape":"star","colors":[16711680]}]}},
                    {"type":"minecraft:set_fireworks","explosions":{"mode":"append","values":[{"shape":"burst","has_trail":true}]}}
                ]}]},
                {"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:white_banner","modifier":[
                    {"type":"minecraft:set_banner_pattern","append":false,"patterns":[{"pattern":"minecraft:creeper","color":"red"}]},
                    {"type":"minecraft:set_banner_pattern","append":true,"patterns":[{"pattern":"minecraft:flower","color":"blue"}]}
                ]}]},
                {"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:stone","modifier":[
                    {"type":"minecraft:set_custom_model_data","floats":{"mode":"replace_all","values":[1.0,2.0]},"flags":{"mode":"replace_all","values":[true]},"strings":{"mode":"replace_all","values":["variant"]},"colors":{"mode":"replace_all","values":[[1.0,0.0,0.0]]}},
                    {"type":"minecraft:set_custom_model_data","floats":{"mode":"insert","offset":1,"values":[3.0]},"flags":{"mode":"replace_section","offset":0,"values":[false]}}
                ]}]}
            ]}),
        ),
        (
            "ATTRIBUTE_MODIFIERS",
            json!({"pools":[{"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:diamond_sword","modifier":[
                {"type":"minecraft:set_attributes","modifiers":[{"id":"steel:test_damage","attribute":"minecraft:attack_damage","operation":"add_value","amount":2.0,"slot":["mainhand","offhand"]},{"id":"steel:test_armor","attribute":"minecraft:armor","operation":"add_value","amount":1.0,"slot":"armor"}]},
                {"type":"minecraft:set_attributes","replace":false,"modifiers":[{"id":"steel:test_damage","attribute":"minecraft:attack_damage","operation":"add_value","amount":3.0,"slot":"mainhand"}]}
            ]}]}]}),
        ),
        (
            "COPY_TOOL_COMPONENTS",
            json!({"pools":[{"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:stone","modifier":{"type":"minecraft:copy_components","source":"tool","include":["minecraft:custom_name","minecraft:damage"],"exclude":["minecraft:damage"]}}]}]}),
        ),
        (
            "ENTITY_NAME_AND_HEAD",
            json!({"pools":[
                {"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:stone","modifier":[{"type":"minecraft:set_name","name":nbt(r#""old""#)},{"type":"minecraft:copy_name","source":"this"}]}]},
                {"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:player_head","modifier":{"type":"minecraft:fill_player_head","entity":"this"}}]},
                {"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:stone","modifier":{"type":"minecraft:fill_player_head","entity":"this"}}]},
                {"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:stone","modifier":{"type":"minecraft:copy_name","source":"block_entity"}}]}
            ]}),
        ),
    ]
}

fn enchanting_inputs() -> impl IntoIterator<Item = (&'static str, serde_json::Value)> {
    [
        (
            "ENCHANT_RANDOMLY",
            json!({"pools":[
                {"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:book","modifier":[{"type":"minecraft:set_count","count":3},{"type":"minecraft:enchant_randomly","options":"minecraft:mending","include_additional_cost_component":true}]}]},
                {"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:diamond_axe","modifier":{"type":"minecraft:enchant_randomly","options":["minecraft:looting","minecraft:sharpness"]}}]},
                {"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:diamond_sword","modifier":{"type":"minecraft:enchant_randomly","options":"minecraft:aqua_affinity","only_compatible":false}}]},
                {"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:book","modifier":{"type":"minecraft:enchant_randomly","options":[]}}]}
            ]}),
        ),
        (
            "ENCHANT_WITH_LEVELS",
            json!({"pools":[
                {"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:book","modifier":{"type":"minecraft:enchant_with_levels","levels":{"type":"minecraft:uniform","min":25,"max":40},"options":"#minecraft:on_random_loot","include_additional_cost_component":true}}]},
                {"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:book","modifier":[{"type":"minecraft:set_count","count":3},{"type":"minecraft:enchant_with_levels","levels":1,"options":[]}]}]}
            ]}),
        ),
    ]
}

fn exploration_inputs() -> impl IntoIterator<Item = (&'static str, serde_json::Value)> {
    [
        (
            "EXPLORATION_DIRECT_DESTINATION",
            json!({"pools":[{"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:map","modifier":{"type":"minecraft:exploration_map","destination":"minecraft:buried_treasure"}}]}]}),
        ),
        (
            "EXPLORATION_DESTINATION_LIST",
            json!({"pools":[{"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:map","modifier":{"type":"minecraft:exploration_map","destination":["minecraft:buried_treasure","minecraft:monument"]}}]}]}),
        ),
        (
            "EXPLORATION_EMPTY_DESTINATION_LIST",
            json!({"pools":[{"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:map","modifier":{"type":"minecraft:exploration_map","destination":[]}}]}]}),
        ),
    ]
}

pub(super) fn build(vanilla_tables: &[(String, LootTable)]) -> TokenStream {
    let mut compiler = Compiler::default();
    let mut declarations = Vec::new();
    let mut registrations = Vec::new();
    let mut async_registrations = Vec::new();
    for (name, table) in inputs()
        .into_iter()
        .chain(enchanting_inputs())
        .chain(exploration_inputs())
        .chain(super::location_test_tables::inputs())
        .chain(super::name_test_tables::inputs())
        .chain(super::modifier_test_tables::inputs())
        .map(|(name, table)| (name, table.to_string()))
        .chain([(
            "SET_JSON_CUSTOM_DATA",
            super::nbt::custom_data_test_table().to_owned(),
        )])
    {
        let table = serde_json::from_str(&table).unwrap_or_else(|e| panic!("Fixture {name}: {e}"));
        let function = (!super::requirements::requires_resumption(&table, vanilla_tables))
            .then(|| compiler.table(&table));
        let async_function = compiler.resumable_table(&table);
        let symbol = super::ident(name);
        let key = identifier(&format!("steel:test/{}", name.to_lowercase()));
        declarations.push(quote! {
            pub(crate) static #symbol: crate::loot::LootTable = crate::loot::LootTable {
                key: #key,
                param_set: steel_utils::Identifier::vanilla_static("generic"),
                random_sequence: None,
            };
        });
        if let Some(function) = function {
            registrations.push(quote! { registry.register_pair(&#symbol, #function, super::resumable::#async_function); });
        } else {
            async_registrations
                .push(quote! { registry.register_async(&#symbol, #async_function); });
        }
    }
    let direct_definitions = compiler.direct_definitions;
    let resumable_definitions = compiler.resumable_definitions;
    let cached_definitions = compiler.cached_definitions;
    quote! {
        #[cfg(test)]
        pub(super) mod fixtures {
            use super::{LootContext, ItemStack, vanilla_items, REGISTRY, RegistryExt, TaggedRegistryExt, LootContextEntity, vanilla_loot_tables, LootTableBehaviorRegistry};
            #(#declarations)*
            #cached_definitions
            mod direct {
                use super::*;
                use crate::loot::{LootCandidate, LootOutput, OperationResult, with_modifier};
                const fn identity(_: &mut LootContext<'_>, _: &mut ItemStack) -> OperationResult<()> { Ok(()) }
                #direct_definitions
                pub(super) fn register(registry: &mut LootTableBehaviorRegistry) { #(#registrations)* }
            }
            mod resumable {
                use super::*;
                use crate::loot::{AsyncLootCandidate as LootCandidate, LootAsyncModifier as LootModifier,
                    LootAsyncOutput as LootOutput, ModifiedAsyncLootOutput as ModifiedLootOutput, LootFuture};
                fn identity<'a>(_: &'a mut LootContext<'_>, _: &'a mut ItemStack) -> LootFuture<'a> { Box::pin(async { Ok(()) }) }
                #resumable_definitions
                pub(super) fn register(registry: &mut LootTableBehaviorRegistry) { #(#async_registrations)* }
            }
            pub(crate) fn register(registry: &mut LootTableBehaviorRegistry) {
                direct::register(registry);
                resumable::register(registry);
            }
        }
    }
}
