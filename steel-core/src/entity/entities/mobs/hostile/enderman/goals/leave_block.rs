//! Vanilla `EnderMan.EndermanLeaveBlockGoal`.

use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::blocks::shapes::is_shape_full_block;
use steel_registry::vanilla_game_rules::MOB_GRIEFING;
use steel_registry::{vanilla_blocks, vanilla_game_events};
use steel_utils::types::UpdateFlags;
use steel_utils::{BlockPos, BlockStateId, Downcast as _};

use crate::behavior::{BLOCK_BEHAVIORS, BlockCollisionContext};
use crate::entity::Mob;
use crate::entity::ai::goal::{Goal, GoalControls, reduced_tick_delay};
use crate::entity::entities::EndermanEntity;
use crate::entity::prelude::*;
use crate::world::World;
use crate::world::game_event::GameEventContext;

const LEAVE_BLOCK_DELAY: i32 = 2000;

pub(crate) struct EndermanLeaveBlockGoal;

impl EndermanLeaveBlockGoal {
    pub(crate) const fn new() -> Self {
        Self
    }

    fn can_place_block(
        world: &World,
        pos: BlockPos,
        carried: BlockStateId,
        target_state: BlockStateId,
        below_state: BlockStateId,
        below: BlockPos,
        mob: &dyn Entity,
    ) -> bool {
        if !target_state.is_air() || below_state.is_air() {
            return false;
        }
        if below_state.get_block() == &vanilla_blocks::BEDROCK {
            return false;
        }

        let below_behavior = BLOCK_BEHAVIORS.get_behavior(below_state.get_block());
        let below_shape = below_behavior.get_collision_shape(
            below_state,
            world,
            below,
            BlockCollisionContext::empty(),
        );
        if !is_shape_full_block(below_shape) {
            return false;
        }

        let carried_behavior = BLOCK_BEHAVIORS.get_behavior(carried.get_block());
        carried_behavior.can_survive(carried, world, pos)
            && world
                .get_entities_in_aabb_excluding(
                    &steel_utils::WorldAabb::single(pos.0),
                    mob,
                    |entity| !entity.is_spectator(),
                )
                .is_empty()
    }
}

impl Goal for EndermanLeaveBlockGoal {
    fn controls(&self) -> GoalControls {
        GoalControls::EMPTY
    }

    fn can_use(&mut self, mob: &Mob<'_>) -> bool {
        let Some(enderman) = mob.downcast_ref::<EndermanEntity>() else {
            return false;
        };
        if enderman.carried_block_state().is_none() {
            return false;
        }
        let Some(world) = mob.level() else {
            return false;
        };
        world.get_game_rule(&MOB_GRIEFING)
            && rand::random_range(0..reduced_tick_delay(LEAVE_BLOCK_DELAY)) == 0
    }

    fn tick(&mut self, mob: &Mob<'_>) {
        let Some(enderman) = mob.downcast_ref::<EndermanEntity>() else {
            return;
        };
        let Some(carried) = enderman.carried_block_state() else {
            return;
        };
        let Some(world) = mob.level() else {
            return;
        };
        let position = mob.position();
        let x = (position.x + rand::random_range(-1.0..1.0)).floor() as i32;
        let y = (position.y + rand::random_range(0.0..2.0)).floor() as i32;
        let z = (position.z + rand::random_range(-1.0..1.0)).floor() as i32;
        let pos = BlockPos::new(x, y, z);
        let target_state = world.get_block_state(pos);
        let below = pos.below();
        let below_state = world.get_block_state(below);
        let carried = world.update_from_neighbor_shapes(carried, pos);

        if Self::can_place_block(
            world.as_ref(),
            pos,
            carried,
            target_state,
            below_state,
            below,
            mob.as_entity(),
        ) {
            world.set_block(pos, carried, UpdateFlags::UPDATE_ALL);
            world.game_event(
                &vanilla_game_events::BLOCK_PLACE,
                pos,
                &GameEventContext::new(Some(mob.as_entity()), Some(carried)),
            );
            enderman.set_carried_block(None);
        }
    }
}
