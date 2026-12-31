//! # Steel Core
//!
//! The core library for the Steel Minecraft server. Handles everything related to the PLAY state.

#![feature(try_as_dyn, portable_simd)]
// Auto-trait (`Send`/`Sync`) proofs through the World/chunk type graph exceed the default depth of 128.
#![recursion_limit = "256"]

use crate::chunk::chunk_map::ChunkMap;

pub mod behavior;
pub mod block_entity;
mod block_state_provider;
pub mod bootstrap;
pub mod chunk;
pub mod chunk_saver;
pub mod command;
pub mod config;
pub(crate) mod enchantment_helper;
pub(crate) mod enchantment_provider;
pub mod entity;
pub mod fluid;
pub mod inventory;
pub(crate) mod java_block_pos_set;
pub mod level_data;
pub mod maps;
pub mod nameable;
pub mod permission;
pub mod physics;
pub mod player;
pub mod poi;
pub(crate) mod portal;
pub mod scoreboard;
pub mod server;
pub mod special_dates;
#[cfg(test)]
#[path = "../tests/support/mod.rs"]
pub(crate) mod test_support;
pub mod world;
pub mod worldgen;

/// The full hash of the commit this build was made from.
pub const GIT_HASH: &str = env!("GIT_HASH");
/// The short hash of the commit this build was made from.
pub const GIT_HASH_SHORT: &str = env!("GIT_HASH_SHORT");

mod advancement;
/// Compiled loot generation and container filling.
pub mod loot;
