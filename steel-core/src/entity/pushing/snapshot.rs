use glam::DVec3;

use super::EntityPush;
use crate::entity::Entity;
use crate::entity::EntityCast as _;
use crate::entity::Living;

/// Saved inputs for one push contact.
#[derive(Clone, Copy, Debug)]
pub struct EntityPushSnapshot {
    position: DVec3,
    no_physics: bool,
    receives_impulse: bool,
    sleeping: bool,
}

impl EntityPushSnapshot {
    /// Push inputs for one contact, or `None` while riding. `known_pushable` skips the
    /// `is_pushable` check when the selector has already passed this entity.
    pub(super) fn for_entity(entity: &dyn Entity, known_pushable: bool) -> Option<Self> {
        let state = entity.base().unmounted_push_state()?;

        Some(Self {
            position: state.position,
            no_physics: state.no_physics,
            receives_impulse: !state.is_vehicle && (known_pushable || entity.is_pushable()),
            sleeping: entity
                .cast::<Living<'_>>()
                .is_some_and(|living| living.is_sleeping()),
        })
    }
}

impl EntityPush {
    pub(super) fn apply_contact(
        source: &dyn Entity,
        source_state: EntityPushSnapshot,
        target: &dyn Entity,
        target_state: EntityPushSnapshot,
    ) {
        if source_state.sleeping || source_state.no_physics || target_state.no_physics {
            return;
        }

        let Some(impulse) = Self::impulse(source_state.position, target_state.position) else {
            return;
        };

        if source_state.receives_impulse {
            source
                .base()
                .push_impulse(DVec3::new(-impulse.x, 0.0, -impulse.z));
        }

        if target_state.receives_impulse {
            target.base().push_impulse(impulse);
        }
    }
}
