//! # Steel Macros
//!
//! Macros for the Steel Minecraft server.

mod behavior;
mod block_entity;
mod entity;
mod packet;
mod read_from;
mod strategy;
mod write_to;

use proc_macro::TokenStream;

/// Marks a struct as a block behavior for auto-registration.
///
/// The build script scans source files for this attribute and generates
/// `register_block_behaviors()` from `classes.json`.
///
/// Use `#[json_arg(...)]` on fields to describe extra constructor arguments.
/// These attributes are stripped before compilation.
#[proc_macro_attribute]
pub fn block_behavior(attr: TokenStream, item: TokenStream) -> TokenStream {
    behavior::block_behavior(attr.into(), item.into()).into()
}

/// Marks a struct as an item behavior for auto-registration.
///
/// The build script scans source files for this attribute and generates
/// `register_item_behaviors()` from `classes.json`.
///
/// Use `#[json_arg(...)]` on fields to describe extra constructor arguments.
/// These attributes are stripped before compilation.
#[proc_macro_attribute]
pub fn item_behavior(attr: TokenStream, item: TokenStream) -> TokenStream {
    behavior::item_behavior(attr.into(), item.into()).into()
}

/// Marks a struct as an entity implementation for auto-registration.
///
/// The build script scans source files for this attribute and generates
/// `register_entity_factories()` from `classes.json`.
///
/// Repeat the attribute to register one implementation for multiple classes.
/// Use `#[json_arg(...)]` on fields to describe extra constructor arguments.
/// These attributes are stripped before compilation.
///
/// Add `spawn_rule` to register the struct's `SPAWN_RULE` constant, the spawn predicate that
/// vanilla keeps in `SpawnPlacements` for this entity. The build script generates
/// `register_spawn_rules()` from it.
#[proc_macro_attribute]
pub fn entity_behavior(attr: TokenStream, item: TokenStream) -> TokenStream {
    behavior::entity_behavior(attr.into(), item.into()).into()
}

/// Derives `Entity` and `DowncastType` for a struct of entity components.
///
/// Fields take their role from their name, components from an attribute:
/// - `base`: the `EntityBase`.
/// - `entity_type`: the `EntityTypeRef`, unless the struct option
///   `entity_type = ..` gives a fixed one.
/// - `entity_data`: the generated synced entity data, for a type that has any.
/// - `#[entity(component)]`: a `Component`. Emits `Has<C>`, keyed lookup
///   through `erased_component`, and saves/loads it in field order.
///
/// Struct options in `#[entity(..)]`:
/// - `entity_type = <expr>`: a fixed `EntityTypeRef` instead of a field.
/// - `save = Self::save_x, load = Self::load_x`: type-specific NBT, run after
///   the components (must be specified together).
/// - `no_save_data`: the type saves nothing beyond the base entity data.
///
/// The `DowncastType` key is `steel:entity/<module_path>::<StructName>`.
///
/// This derive does not implement `EntityTable`; each entity type implements
/// `EntityTable` (and its layer tables) explicitly, naming its layer and
/// building each table on that layer's preset.
///
/// Expands to `crate::` paths, so it is only usable inside `steel-core`.
#[proc_macro_derive(Entity, attributes(entity))]
pub fn entity_derive(input: TokenStream) -> TokenStream {
    entity::derive(input.into()).into()
}

/// Registers block-entity constructors on a `BlockEntityRegistry`.
///
/// Each entry maps a constant from `steel_registry::vanilla_block_entity_types` to a
/// constructor accepting the world, position, and block state. Entries use the syntax
/// `TYPE => Type::constructor` and are separated by commas.
#[proc_macro]
pub fn register_block_entities(input: TokenStream) -> TokenStream {
    block_entity::register_block_entities(input.into()).into()
}

/// Derives the `ReadFrom` trait for a struct.
///
/// # Panics
/// - If the derive macro is used on a union.
/// - If the derive macro is used on a struct with unnamed fields.
/// - If the `read` attribute is malformed.
/// - If an unknown read strategy is specified.
#[proc_macro_derive(ReadFrom, attributes(read))]
pub fn read_from_derive(input: TokenStream) -> TokenStream {
    read_from::derive(input)
}

/// Derives the `WriteTo` trait for a struct.
///
/// # Panics
/// - If the derive macro is used on a union.
/// - If the derive macro is used on a struct with unnamed fields.
/// - If the `write` attribute is malformed.
/// - If an unknown write strategy is specified.
#[proc_macro_derive(WriteTo, attributes(write))]
pub fn write_to_derive(input: TokenStream) -> TokenStream {
    write_to::derive(input)
}

/// Derives the `ClientPacket` trait for a struct.
///
/// # Panics
/// - If the `packet_id` attribute is missing or malformed.
#[proc_macro_derive(ClientPacket, attributes(packet_id))]
pub fn client_packet_derive(input: TokenStream) -> TokenStream {
    packet::client_packet_derive(input)
}

/// Derives the `ServerPacket` trait for a struct.
#[proc_macro_derive(ServerPacket, attributes(packet_id))]
pub fn server_packet_derive(input: TokenStream) -> TokenStream {
    packet::server_packet_derive(input)
}
