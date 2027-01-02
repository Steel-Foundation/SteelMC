use quote::format_ident;
use serde::Deserialize;

use crate::loot_tables::{
    Compiler, TokenStream, ident, identifier,
    model::{CompileModifier, Condition, Holder, HolderSet, yes},
    quote,
};

const fn default_zoom() -> i8 {
    2
}
const fn default_radius() -> i32 {
    50
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExplorationMap {
    pub destination: HolderSet,
    pub decoration: Option<String>,
    #[serde(default = "default_zoom")]
    pub zoom: i8,
    #[serde(default = "default_radius")]
    pub search_radius: i32,
    #[serde(default = "yes")]
    pub skip_existing_chunks: bool,
    pub condition: Option<Holder<Condition>>,
}

impl CompileModifier for ExplorationMap {
    fn compile(&self, _compiler: &mut Compiler) -> TokenStream {
        let destinations = match &self.destination {
            HolderSet::Single(key) if key.starts_with('#') => {
                let tag = identifier(&key[1..]);
                quote! { REGISTRY.structures.get_tag(&#tag).ok_or_else(|| crate::loot::OperationError::WorldData(format!("missing exploration-map structure tag {}", #tag)))?.into() }
            }
            HolderSet::Single(key) => {
                let key = format_ident!("STRUCTURE_{}", ident(key));
                quote! { smallvec::SmallVec::from([&*steel_registry::vanilla_structures::#key]) }
            }
            HolderSet::List(keys) => {
                let structures = keys.iter().map(|key| {
                    let key = format_ident!("STRUCTURE_{}", ident(key));
                    quote! { &*steel_registry::vanilla_structures::#key }
                });
                quote! { smallvec::SmallVec::from([#(#structures),*]) }
            }
        };
        let decoration = ident(self.decoration.as_deref().unwrap_or("minecraft:mansion"));
        let Self {
            zoom,
            search_radius,
            skip_existing_chunks,
            ..
        } = self;
        quote! {
            if !item.is_empty() && let Some(origin) = ctx.origin {
                let Some(world) = ctx.world else { return ctx.unsupported("minecraft:exploration_map requires a world"); };
                let world = world.chunk_map.world_gen_context.world();
                crate::maps::MapItemSavedData::start_exploration(&world, item, #zoom, crate::maps::ExplorationSearch {
                    destinations: #destinations,
                    origin: steel_utils::BlockPos::containing(origin.x, origin.y, origin.z),
                    radius: #search_radius,
                    skip_known_structures: #skip_existing_chunks,
                    decoration: &steel_registry::vanilla_map_decoration_types::#decoration,
                });
            }
        }
    }
}
