use serde::Deserialize;

use super::ContextSource;
use crate::loot_tables::{
    Compiler, TokenStream,
    model::{CompileModifier, Condition, EntityTarget, Holder},
    quote,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CopyName {
    source: ContextSource,
    pub condition: Option<Holder<Condition>>,
}

impl CompileModifier for CopyName {
    fn compile(&self, _compiler: &mut Compiler) -> TokenStream {
        let name = match &self.source {
            ContextSource::Entity(target) => {
                let target = target.compile();
                quote! { ctx.get_entity(#target).map(|entity| entity.custom_name()) }
            }
            ContextSource::BlockEntity(_) => {
                quote! { ctx.block_entity.and_then(|entity| entity.as_nameable()).map(|entity| entity.custom_name()) }
            }
        };
        quote! {
            use steel_registry::data_components::vanilla_components::CUSTOM_NAME;
            if let Some(name) = #name {
                match name { Some(name) => item.set(CUSTOM_NAME, name), None => item.remove(CUSTOM_NAME) }
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FillPlayerHead {
    entity: EntityTarget,
    pub condition: Option<Holder<Condition>>,
}

impl CompileModifier for FillPlayerHead {
    fn compile(&self, _compiler: &mut Compiler) -> TokenStream {
        let target = self.entity.compile();
        quote! {
            if item.is(&vanilla_items::PLAYER_HEAD)
                && let Some(profile) = ctx.get_entity(#target).and_then(|entity| entity.player_profile())
            {
                item.set(steel_registry::data_components::vanilla_components::PROFILE,
                    steel_registry::data_components::vanilla_components::ResolvableProfile::from(profile.clone()));
            }
        }
    }
}
