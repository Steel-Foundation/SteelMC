//! Shared entity predicates.

use super::Entity;
use crate::entity::EntityCast as _;
use crate::player::Player;

/// excludes creative and spectator players and accepts all other entities
#[must_use]
pub fn no_creative_or_spectator(entity: &dyn Entity) -> bool {
    !entity
        .cast::<Player>()
        .is_some_and(|player| entity.is_spectator() || player.has_infinite_materials())
}
