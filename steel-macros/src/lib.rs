//! # Steel Macros
//!
//! Macros for the Steel Minecraft server.

mod behavior;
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
/// Standard field names are recognized automatically, or can be named
/// explicitly with `#[entity(..)]`:
/// - `base` / `#[entity(base)]`: the `EntityBase`.
/// - `entity_type` / `#[entity(entity_type)]`: the `EntityTypeRef`, unless the
///   struct option `entity_type = ..` gives a fixed one.
/// - `entity_data` / `#[entity(synced)]`: the generated synced entity data.
/// - `#[entity(component)]`: a `Component`. Emits `Has<C>`, keyed lookup
///   through `erased_component`, and saves/loads it in field order.
///
/// Struct options in `#[entity(..)]`:
/// - `entity_type = <expr>`: a fixed `EntityTypeRef` instead of a field.
/// - `save = Self::save_x, load = Self::load_x`: type-specific NBT, run after
///   the components (must be specified together).
/// - `no_save_data`: the type saves nothing beyond the base entity data.
/// - `key = "steel:entity/x"`: optional explicit `DowncastType` key; defaults
///   to `steel:entity/<module_path>::<StructName>`.
///
/// This derive does not implement `EntityTable`; each entity type implements
/// `EntityTable` (and its layer tables) explicitly, choosing the layer preset.
///
/// Expands to `crate::` paths, so it is only usable inside `steel-core`.
#[proc_macro_derive(Entity, attributes(entity))]
pub fn entity_derive(input: TokenStream) -> TokenStream {
    entity::derive(input.into()).into()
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
