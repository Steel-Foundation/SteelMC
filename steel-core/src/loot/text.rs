use text_components::TextComponent;

use super::{LootContext, LootContextEntity};
use crate::command::execution::{NameResolutionActor, NameResolutionSource};

pub(super) struct LootTextResolver(Option<NameResolutionSource>);

impl LootTextResolver {
    pub(super) fn new(ctx: &LootContext<'_>, target: LootContextEntity) -> Self {
        let Some(entity) = ctx.get_entity(target) else {
            return Self(None);
        };
        let actor = entity.entity.and_then(NameResolutionActor::capture);
        let (Some(world), Some(actor)) = (ctx.world, actor) else {
            log::warn!("Failed to resolve loot text: no world or shared entity for {target:?}");
            return Self(None);
        };
        match NameResolutionSource::new(world, actor) {
            Ok(source) => Self(Some(source)),
            Err(error) => {
                log::warn!("Failed to resolve loot text: {error}");
                Self(None)
            }
        }
    }

    pub(super) fn resolve(&self, text: TextComponent) -> TextComponent {
        let Some(source) = &self.0 else {
            return text;
        };
        match source.resolve(&text) {
            Ok(resolved) => resolved,
            Err(error) => {
                log::warn!("Failed to resolve loot text: {error}");
                text
            }
        }
    }
}
