use std::ptr;

use steel_utils::{Direction, WorldAabb};

use super::{Entity, physics_state_for_move};
use crate::entity::EntityCast as _;
use crate::physics::{CollisionWorld, WorldCollisionProvider};

/// Attachment geometry shared by item frames and paintings.
pub trait HangingEntity: Entity {
    /// Direction from the supporting block toward this attachment.
    fn direction(&self) -> Direction;

    /// Bounds used for support and coexistence, independently of map hit bounds.
    fn pop_box(&self) -> WorldAabb;

    /// Checks the world border, which only matters while placing: an attachment
    /// the border moves across stays up.
    fn crosses_world_border(&self) -> bool {
        self.level().is_some_and(|world| {
            WorldCollisionProvider::for_entity(&world, self.as_entity())
                .has_world_border_collision(&self.pop_box())
        })
    }

    /// Checks blocks using this entity's collision context.
    fn collides_with_blocks(&self) -> bool {
        let Some(world) = self.level() else {
            return false;
        };
        let collisions = WorldCollisionProvider::for_entity(&world, self.as_entity());
        collisions.has_block_collision_with_context(
            &self.pop_box(),
            physics_state_for_move(self.as_entity()).block_collision_context(),
        )
    }

    /// Allows perpendicular frames to share attachment space, as in vanilla.
    fn can_coexist(&self, allow_intersecting_same_type: bool) -> bool {
        let Some(world) = self.level() else {
            return true;
        };
        !world.has_entity_in_aabb_matching(&self.pop_box(), |entity| {
            entity.cast::<dyn HangingEntity>().is_some_and(|other| {
                !ptr::eq(entity, self.as_entity())
                    && ((!allow_intersecting_same_type
                        && entity.entity_type() == self.entity_type())
                        || other.direction() == self.direction())
            })
        })
    }
}
