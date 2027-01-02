use std::sync::Arc;

use steel_macros::item_behavior;
use steel_protocol::packets::game::SoundSource;
use steel_registry::{sound_events, vanilla_entities};

use super::throw_projectile::{ThrowParams, throw_item_projectile};
use crate::behavior::context::{InteractionResult, UseItemContext};
use crate::behavior::item::ItemBehavior;
use crate::entity::entities::IceBallEntity;
use crate::entity::{FromEntityBase as _, next_entity_id};

const THROW: ThrowParams = ThrowParams {
    sound: &sound_events::ENTITY_ICE_BALL_THROW,
    sound_source: SoundSource::Players,
    sound_volume: 0.5,
    y_offset: 0.0,
    power: 1.5,
    uncertainty: 1.0,
};

/// Behavior for the ice ball item
#[item_behavior]
pub struct IceBallItem;

impl ItemBehavior for IceBallItem {
    fn use_item(&self, context: &mut UseItemContext) -> InteractionResult {
        let world = context.world;

        throw_item_projectile(context, &THROW, |spawn_pos| {
            IceBallEntity::new(
                &vanilla_entities::ICE_BALL,
                next_entity_id(),
                spawn_pos,
                Arc::downgrade(world),
            )
        });

        InteractionResult::Success
    }
}
