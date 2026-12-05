#![expect(
    clippy::unwrap_used,
    reason = "build script must fail immediately on invalid extracted entity data"
)]

use std::fs;

use heck::ToShoutySnakeCase;
use proc_macro2::{Ident, Literal, Span, TokenStream};
use quote::quote;
use rustc_hash::FxHashMap;
use serde::Deserialize;

use super::entity_spawn_placements;

#[derive(Deserialize)]
struct EntityTypeEntry {
    name: String,
    width: f32,
    height: f32,
    eye_height: f32,
    fixed: bool,
    attachments: AttachmentsEntry,
    #[serde(default)]
    baby_dimensions: Option<BabyDimensionsEntry>,
    mob_category: String,
    client_tracking_range: i32,
    update_interval: i32,
    fire_immune: bool,
    summonable: bool,
    allowed_in_peaceful: bool,
    can_spawn_far_from_player: bool,
    class_hierarchy: Vec<ClassHierarchyEntry>,
    #[serde(default = "default_can_serialize")]
    can_serialize: bool,
    only_op_can_set_nbt: bool,
    #[serde(default)]
    flags: Option<FlagsEntry>,
    #[serde(default)]
    attributes: Option<FxHashMap<String, f64>>,
}

#[derive(Deserialize)]
struct ClassHierarchyEntry {
    simple_name: String,
}

#[derive(Deserialize)]
struct BabyDimensionsEntry {
    width: f32,
    height: f32,
    eye_height: f32,
    attachments: AttachmentsEntry,
}

#[derive(Deserialize)]
struct AttachmentsEntry {
    passenger: Vec<AttachmentPointEntry>,
    vehicle: Vec<AttachmentPointEntry>,
    name_tag: Vec<AttachmentPointEntry>,
    warden_chest: Vec<AttachmentPointEntry>,
}

#[derive(Deserialize)]
struct AttachmentPointEntry {
    x: f64,
    y: f64,
    z: f64,
}

const fn default_can_serialize() -> bool {
    true
}

fn vanilla_track_deltas(entity_type_name: &str) -> bool {
    !matches!(
        entity_type_name,
        "player"
            | "llama_spit"
            | "wither"
            | "bat"
            | "item_frame"
            | "glow_item_frame"
            | "leash_knot"
            | "painting"
            | "end_crystal"
            | "evoker_fangs"
    )
}

#[derive(Deserialize)]
struct FlagsEntry {
    is_pushable: bool,
    is_attackable: bool,
    is_pickable: bool,
    can_be_collided_with: bool,
    is_pushed_by_fluid: bool,
    can_freeze: bool,
    can_be_hit_by_projectile: bool,
    #[serde(default)]
    is_sensitive_to_water: bool,
    #[serde(default)]
    can_breathe_underwater: bool,
    #[serde(default)]
    can_be_seen_as_enemy: bool,
    #[serde(default = "default_piston_push_reaction")]
    piston_push_reaction: String,
}

fn default_piston_push_reaction() -> String {
    "PUSH_PULL".to_owned()
}

fn piston_push_reaction_variant(reaction: &str) -> TokenStream {
    match reaction {
        "PUSH_PULL" => quote! { PushReaction::PushPull },
        "POPPED" => quote! { PushReaction::Popped },
        "IMMOVEABLE" => quote! { PushReaction::Immoveable },
        "IGNORE_ENTITY" => quote! { PushReaction::IgnoreEntity },
        "PUSH" => quote! { PushReaction::Push },
        _ => panic!("Unknown piston push reaction: {reaction}"),
    }
}

fn mob_category_variant(category: &str) -> TokenStream {
    match category {
        "MONSTER" => quote! { MobCategory::Monster },
        "CREATURE" => quote! { MobCategory::Creature },
        "AMBIENT" => quote! { MobCategory::Ambient },
        "AXOLOTLS" => quote! { MobCategory::Axolotls },
        "UNDERGROUND_WATER_CREATURE" => quote! { MobCategory::UndergroundWaterCreature },
        "WATER_CREATURE" => quote! { MobCategory::WaterCreature },
        "WATER_AMBIENT" => quote! { MobCategory::WaterAmbient },
        "MISC" => quote! { MobCategory::Misc },
        _ => panic!("Unknown mob category: {category}"),
    }
}

fn dimensions_tokens(
    width: f32,
    height: f32,
    eye_height: f32,
    attachments: &AttachmentsEntry,
) -> TokenStream {
    let width = Literal::f32_suffixed(width);
    let height = Literal::f32_suffixed(height);
    let eye_height = Literal::f32_suffixed(eye_height);
    let passenger = attachment_points(&attachments.passenger);
    let vehicle = attachment_points(&attachments.vehicle);
    let name_tag = attachment_points(&attachments.name_tag);
    let warden_chest = attachment_points(&attachments.warden_chest);
    quote! {
        EntityDimensions::new_with_attachments(
            #width,
            #height,
            #eye_height,
            EntityAttachments::new(
                &[#(#passenger),*],
                &[#(#vehicle),*],
                &[#(#name_tag),*],
                &[#(#warden_chest),*],
            ),
        )
    }
}

fn attachment_points(points: &[AttachmentPointEntry]) -> Vec<TokenStream> {
    points
        .iter()
        .map(|point| {
            let x = Literal::f64_suffixed(point.x);
            let y = Literal::f64_suffixed(point.y);
            let z = Literal::f64_suffixed(point.z);
            quote! { EntityAttachmentPoint::new(#x, #y, #z) }
        })
        .collect()
}

pub(crate) fn build() -> TokenStream {
    println!("cargo:rerun-if-changed=build_assets/entities.json");

    let entities_file = "build_assets/entities.json";
    let content = fs::read_to_string(entities_file).unwrap();
    let entity_types: Vec<EntityTypeEntry> = serde_json::from_str(&content)
        .unwrap_or_else(|e| panic!("Failed to parse entities.json: {e}"));
    let mut spawn_placements = entity_spawn_placements::read();

    let mut stream = TokenStream::new();

    stream.extend(quote! {
        use crate::entity_type::{
            EntityAttachmentPoint, EntityAttachments, EntityDimensions, EntityFlags, EntityType,
            EntityTypeRegistry, MobCategory,
        };
        use crate::blocks::behavior::PushReaction;
        use steel_utils::Identifier;
    });

    let mut register_stream = TokenStream::new();
    let mut placement_definitions = TokenStream::new();
    for entity_type in &entity_types {
        let entity_type_ident =
            Ident::new(&entity_type.name.to_shouty_snake_case(), Span::call_site());
        let entity_type_key = &entity_type.name;
        let client_tracking_range = entity_type.client_tracking_range;
        let update_interval = entity_type.update_interval;
        let track_deltas = vanilla_track_deltas(entity_type_key);

        // Dimensions
        let dimensions = dimensions_tokens(
            entity_type.width,
            entity_type.height,
            entity_type.eye_height,
            &entity_type.attachments,
        );
        let baby_dimensions = entity_type.baby_dimensions.as_ref().map_or_else(
            || quote! { None },
            |baby| {
                let dimensions =
                    dimensions_tokens(baby.width, baby.height, baby.eye_height, &baby.attachments);
                quote! { Some(#dimensions) }
            },
        );
        let fixed = entity_type.fixed;

        // Classification
        let mob_category = mob_category_variant(&entity_type.mob_category);
        let spawn_placement = spawn_placements
            .remove(&format!("minecraft:{entity_type_key}"))
            .map_or_else(
                || quote! { None },
                |placement| {
                    placement_definitions.extend(quote! {
                        pub const #entity_type_ident: SpawnPlacement = #placement;
                    });
                    quote! { Some(spawn_placements::#entity_type_ident) }
                },
            );

        let fire_immune = entity_type.fire_immune;
        let summonable = entity_type.summonable;
        let allowed_in_peaceful = entity_type.allowed_in_peaceful;
        let can_spawn_far = entity_type.can_spawn_far_from_player;
        let can_serialize = entity_type.can_serialize;
        let only_op_can_set_nbt = entity_type.only_op_can_set_nbt;
        let is_abstract_boat = entity_type
            .class_hierarchy
            .iter()
            .any(|class| class.simple_name == "AbstractBoat");
        let is_abstract_minecart = entity_type
            .class_hierarchy
            .iter()
            .any(|class| class.simple_name == "AbstractMinecart");
        let is_projectile = entity_type
            .class_hierarchy
            .iter()
            .any(|class| class.simple_name == "Projectile");
        let is_abstract_arrow = entity_type
            .class_hierarchy
            .iter()
            .any(|class| class.simple_name == "AbstractArrow");
        let is_abstract_horse = entity_type
            .class_hierarchy
            .iter()
            .any(|class| class.simple_name == "AbstractHorse");
        let is_abstract_nautilus = entity_type
            .class_hierarchy
            .iter()
            .any(|class| class.simple_name == "AbstractNautilus");

        // Flags (with defaults for entities that don't have them, like fishing_bobber)
        let flags = entity_type.flags.as_ref();
        let is_pushable = flags.is_some_and(|f| f.is_pushable);
        let is_attackable = flags.is_some_and(|f| f.is_attackable);
        let is_pickable = flags.is_some_and(|f| f.is_pickable);
        let can_be_collided_with = flags.is_some_and(|f| f.can_be_collided_with);
        let is_pushed_by_fluid = flags.is_none_or(|f| f.is_pushed_by_fluid);
        let can_freeze = flags.is_none_or(|f| f.can_freeze);
        let can_be_hit_by_projectile = flags.is_some_and(|f| f.can_be_hit_by_projectile);
        let is_sensitive_to_water = flags.is_some_and(|f| f.is_sensitive_to_water);
        let can_breathe_underwater = flags.is_some_and(|f| f.can_breathe_underwater);
        let can_be_seen_as_enemy = flags.is_some_and(|f| f.can_be_seen_as_enemy);
        let piston_push_reaction = flags.map_or_else(
            || quote! { PushReaction::PushPull },
            |flags| piston_push_reaction_variant(&flags.piston_push_reaction),
        );

        let default_attributes_tokens = if let Some(attrs) = &entity_type.attributes {
            let mut sorted: Vec<(&String, &f64)> = attrs.iter().collect();
            sorted.sort_by_key(|(k, _)| *k);
            let entries: Vec<TokenStream> = sorted
                .iter()
                .map(|(name, value)| {
                    let val = Literal::f64_suffixed(**value);
                    quote! { (#name, #val) }
                })
                .collect();
            quote! { &[#(#entries),*] }
        } else {
            quote! { &[] }
        };

        stream.extend(quote! {
            pub static #entity_type_ident: EntityType = EntityType {
                key: Identifier::vanilla_static(#entity_type_key),
                client_tracking_range: #client_tracking_range,
                update_interval: #update_interval,
                track_deltas: #track_deltas,
                dimensions: #dimensions,
                baby_dimensions: #baby_dimensions,
                fixed: #fixed,
                mob_category: #mob_category,
                spawn_placement: #spawn_placement,
                fire_immune: #fire_immune,
                summonable: #summonable,
                allowed_in_peaceful: #allowed_in_peaceful,
                can_spawn_far_from_player: #can_spawn_far,
                can_serialize: #can_serialize,
                only_op_can_set_nbt: #only_op_can_set_nbt,
                is_abstract_boat: #is_abstract_boat,
                is_abstract_minecart: #is_abstract_minecart,
                is_projectile: #is_projectile,
                is_abstract_arrow: #is_abstract_arrow,
                is_abstract_horse: #is_abstract_horse,
                is_abstract_nautilus: #is_abstract_nautilus,
                flags: EntityFlags {
                    is_pushable: #is_pushable,
                    is_attackable: #is_attackable,
                    is_pickable: #is_pickable,
                    can_be_collided_with: #can_be_collided_with,
                    is_pushed_by_fluid: #is_pushed_by_fluid,
                    can_freeze: #can_freeze,
                    can_be_hit_by_projectile: #can_be_hit_by_projectile,
                    is_sensitive_to_water: #is_sensitive_to_water,
                    can_breathe_underwater: #can_breathe_underwater,
                    can_be_seen_as_enemy: #can_be_seen_as_enemy,
                    piston_push_reaction: #piston_push_reaction,
                },
                default_attributes: #default_attributes_tokens,
            };
        });
        register_stream.extend(quote! {
            registry.register(&#entity_type_ident);
        });
    }

    assert!(
        spawn_placements.is_empty(),
        "Unknown entity types in entity spawn placements: {:?}",
        spawn_placements.keys()
    );

    stream.extend(quote! {
        /// Explicit vanilla spawn placements referenced by worldgen spawn entries.
        pub mod spawn_placements {
            use crate::entity_type::{SpawnPlacement, SpawnPlacementHeightmap, SpawnPlacementKind};

            #placement_definitions
        }

        pub fn register_entity_types(registry: &mut EntityTypeRegistry) {
            #register_stream
        }
    });

    stream
}
