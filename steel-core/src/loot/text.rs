use std::borrow::Cow;

use text_components::TextComponent;

use super::{LootContext, LootContextEntity, LootTextActor};
use crate::command::execution::NameResolutionSource;

pub(super) struct LootTextResolver<'a>(Option<NameResolutionSource<'a>>);

impl<'a> LootTextResolver<'a> {
    pub(super) fn new(ctx: &LootContext<'a>, target: LootContextEntity) -> Self {
        let Some(entity) = ctx.get_entity(target) else {
            return Self(None);
        };
        let actor = entity.text_actor.map(Cow::Borrowed).or_else(|| {
            entity
                .entity
                .and_then(LootTextActor::capture)
                .map(Cow::Owned)
        });
        let (Some(world), Some(actor)) = (ctx.world, actor) else {
            log::warn!("Failed to resolve loot text: no world or shared entity for {target:?}");
            return Self(None);
        };
        match NameResolutionSource::new(world, actor, entity.nbt) {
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
