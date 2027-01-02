use std::collections::BTreeMap;

use serde::{Deserialize, de::IgnoredAny};

use crate::loot_tables::{
    Compiler, TokenStream, ident, identifier,
    model::{CompileCondition, HolderSet, StateProperties},
    quote,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct LocationCheck {
    #[serde(default)]
    offset_x: i32,
    #[serde(default)]
    offset_y: i32,
    #[serde(default)]
    offset_z: i32,
    predicate: Option<LocationPredicate>,
}

/// Implements the biome and block predicates used by vanilla loot tables. Other
/// location fields retain explicit errors until their gameplay support exists.
#[derive(Deserialize)]
struct LocationPredicate {
    biomes: Option<HolderSet>,
    block: Option<BlockPredicate>,
    #[expect(
        clippy::zero_sized_map_values,
        reason = "unsupported payloads are discarded while field names are retained for errors"
    )]
    #[serde(flatten)]
    unsupported: BTreeMap<String, IgnoredAny>,
}

#[derive(Deserialize)]
struct BlockPredicate {
    blocks: Option<HolderSet>,
    #[serde(default)]
    state: StateProperties,
    #[expect(
        clippy::zero_sized_map_values,
        reason = "unsupported payloads are discarded while field names are retained for errors"
    )]
    #[serde(flatten)]
    unsupported: BTreeMap<String, IgnoredAny>,
}

impl CompileCondition for LocationCheck {
    fn compile(&self, _compiler: &mut Compiler) -> TokenStream {
        let Some(predicate) = &self.predicate else {
            return quote! { ctx.origin.is_some() };
        };
        if let Some(field) = predicate.unsupported.keys().next() {
            let operation = format!("minecraft:location_check predicate {field}");
            return quote! { ctx.origin.is_some() && ctx.unsupported::<bool>(#operation)? };
        }
        if let Some(field) = predicate
            .block
            .as_ref()
            .and_then(|block| block.unsupported.keys().next())
        {
            let operation = format!("minecraft:location_check block predicate {field}");
            return quote! { ctx.origin.is_some() && ctx.unsupported::<bool>(#operation)? };
        }

        let mut checks = Vec::new();
        if let Some(biomes) = &predicate.biomes {
            checks.push(Self::compile_biomes(biomes));
        }
        if let Some(block) = &predicate.block {
            checks.push(Self::compile_block(block));
        }
        if checks.is_empty() {
            return quote! { ctx.origin.is_some() };
        }

        let matches = Compiler::all(&checks);
        let Self {
            offset_x,
            offset_y,
            offset_z,
            ..
        } = self;
        quote! {
            if let Some(origin) = ctx.origin {
                let Some(world) = ctx.world else {
                    return ctx.unsupported("minecraft:location_check requires a world");
                };
                let pos = steel_utils::BlockPos::containing(
                    origin.x + f64::from(#offset_x),
                    origin.y + f64::from(#offset_y),
                    origin.z + f64::from(#offset_z),
                );
                #matches
            } else { false }
        }
    }
}

impl LocationCheck {
    fn compile_biomes(biomes: &HolderSet) -> TokenStream {
        let matches = match biomes {
            HolderSet::Single(key) if key.starts_with('#') => {
                let tag = identifier(&key[1..]);
                quote! { REGISTRY.biomes.is_in_tag(biome, &#tag) }
            }
            HolderSet::Single(key) => Self::biome_match(key),
            HolderSet::List(keys) => {
                let checks = keys
                    .iter()
                    .map(|key| Self::biome_match(key))
                    .collect::<Vec<_>>();
                Compiler::any(&checks)
            }
        };
        let binding = if matches!(biomes, HolderSet::List(keys) if keys.is_empty()) {
            quote! { _ }
        } else {
            quote! { biome }
        };
        quote! {
            crate::loot::predicates::location_biome(world, pos)
                .is_some_and(|#binding| #matches)
        }
    }

    fn compile_block(block: &BlockPredicate) -> TokenStream {
        let mut checks = Vec::new();
        if let Some(blocks) = &block.blocks {
            let matches = match blocks {
                HolderSet::Single(key) if key.starts_with('#') => {
                    let tag = identifier(&key[1..]);
                    quote! { REGISTRY.blocks.is_in_tag(state.get_block(), &#tag) }
                }
                HolderSet::Single(key) => Self::block_match(key),
                HolderSet::List(keys) => {
                    let checks = keys
                        .iter()
                        .map(|key| Self::block_match(key))
                        .collect::<Vec<_>>();
                    Compiler::any(&checks)
                }
            };
            checks.push(matches);
        }
        for (name, expected) in &block.state {
            checks.push(
                quote! { state.get_property_str(#name).is_some_and(|value| value == #expected) },
            );
        }
        let uses_state = block
            .blocks
            .as_ref()
            .is_some_and(|blocks| !matches!(blocks, HolderSet::List(keys) if keys.is_empty()))
            || !block.state.is_empty();
        let binding = if uses_state {
            quote! { state }
        } else {
            quote! { _ }
        };
        let matches = Compiler::all(&checks);
        quote! {
            crate::loot::predicates::location_block_state(world, pos)
                .is_some_and(|#binding| #matches)
        }
    }

    fn biome_match(key: &str) -> TokenStream {
        assert!(
            !key.starts_with('#'),
            "biome holder lists cannot contain tags"
        );
        let biome = ident(key);
        quote! { biome == &*steel_registry::vanilla_biomes::#biome }
    }

    fn block_match(key: &str) -> TokenStream {
        assert!(
            !key.starts_with('#'),
            "block holder lists cannot contain tags"
        );
        let block = ident(key);
        quote! { state.get_block() == &steel_registry::vanilla_blocks::#block }
    }
}
