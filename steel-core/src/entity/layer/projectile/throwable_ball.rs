//! Hit and break behavior shared by thrown snowballs and ice balls

use glam::DVec3;

use steel_protocol::packets::game::SoundSource;
use steel_registry::sound_event::SoundEventRef;
use steel_utils::entity_events::EntityStatus;

use super::throwable_item::Parts;
use super::{self as projectile, ProjectileHit, throw_sound_pitch, throwable};
use crate::enchantment_helper::{self, EnchantmentPostAttackContext};
use crate::entity::prelude::*;
use crate::entity::{EntityProps, Living, RemovalReason, SharedEntity};

const BREAK_SOUND_VOLUME: f32 = 0.5;

pub(crate) const fn entity_props<E: Parts>() -> EntityProps<E, ThrowableLayer> {
    EntityProps {
        with_weapon_item: |ball, visitor| visitor(Some(&ball.throwable_item().item())),
        ..throwable::entity_props()
    }
}

pub(crate) fn on_hit<E: Parts>(entity: &E, hit: &ProjectileHit, sound: Option<SoundEventRef>) {
    projectile::on_hit(entity, hit);
    entity.broadcast_entity_event(EntityStatus::Death);

    if let Some(sound) = sound
        && !entity.is_silent()
        && let Some(world) = entity.level()
    {
        world.play_sound_at(
            sound,
            SoundSource::Neutral,
            hit.location(),
            BREAK_SOUND_VOLUME,
            throw_sound_pitch(),
            None,
        );
    }

    entity.set_removed(RemovalReason::Discarded);
}

pub(crate) fn on_hit_entity<E: Parts>(
    entity: &E,
    target: &SharedEntity,
    location: DVec3,
    damage: f32,
) {
    projectile::on_hit_entity(entity, target, location);
    let Some(world) = entity.level() else {
        return;
    };

    let Some(source) = entity.projectile().thrown_damage() else {
        return;
    };

    if target.hurt(&world, &source, damage) && damage > 0.0 && target.is_type::<Living<'_>>() {
        let context = EnchantmentPostAttackContext::new(target, &source);

        enchantment_helper::do_post_attack_effects_with_item_source(
            &world,
            target.as_ref(),
            Some(entity.throwable_item().item()),
            &context,
        );
    }
}
