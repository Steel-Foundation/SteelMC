//! Vanilla `EnderMan.EndermanTakeBlockGoal`.

use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::vanilla_block_tags::BlockTag;
use steel_registry::vanilla_game_events;
use steel_registry::vanilla_game_rules::MOB_GRIEFING;
use steel_utils::{BlockPos, Downcast as _};

use crate::behavior::BlockCollisionContext;
use crate::entity::Mob;
use crate::entity::ai::goal::{Goal, GoalControls, reduced_tick_delay};
use crate::entity::entities::EndermanEntity;
use crate::entity::prelude::*;
use crate::world::game_event::GameEventContext;
use crate::world::{ClipBlockShape, ClipFluid};

const TAKE_BLOCK_DELAY: i32 = 20;

pub(crate) struct EndermanTakeBlockGoal;

impl EndermanTakeBlockGoal {
    pub(crate) const fn new() -> Self {
        Self
    }
}

impl Goal for EndermanTakeBlockGoal {
    fn controls(&self) -> GoalControls {
        GoalControls::EMPTY
    }

    fn can_use(&mut self, mob: &Mob<'_>) -> bool {
        let Some(enderman) = mob.downcast_ref::<EndermanEntity>() else {
            return false;
        };
        if enderman.carried_block_state().is_some() {
            return false;
        }
        let Some(world) = mob.level() else {
            return false;
        };
        world.get_game_rule(&MOB_GRIEFING)
            && rand::random_range(0..reduced_tick_delay(TAKE_BLOCK_DELAY)) == 0
    }

    fn tick(&mut self, mob: &Mob<'_>) {
        let Some(enderman) = mob.downcast_ref::<EndermanEntity>() else {
            return;
        };
        let Some(world) = mob.level() else {
            return;
        };
        let position = mob.position();
        let x = (position.x + rand::random_range(-2.0..2.0)).floor() as i32;
        let y = (position.y + rand::random_range(0.0..3.0)).floor() as i32;
        let z = (position.z + rand::random_range(-2.0..2.0)).floor() as i32;
        let pos = BlockPos::new(x, y, z);
        let state = world.get_block_state(pos);
        let block_pos = mob.block_position();
        let from = block_pos.get_center().with_y(f64::from(y) + 0.5);
        let to = pos.get_center();
        let reached = world
            .clip(
                from,
                to,
                ClipBlockShape::Outline,
                ClipFluid::None,
                BlockCollisionContext::entity(mob.position().y, mob.is_descending()),
            )
            .block_pos
            == pos;

        if state.get_block().has_tag(BlockTag::ENDERMAN_HOLDABLE) && reached {
            world.remove_block(pos, false);
            world.game_event(
                &vanilla_game_events::BLOCK_DESTROY,
                pos,
                &GameEventContext::new(Some(mob.as_entity()), Some(state)),
            );
            enderman.set_carried_block(Some(state.get_block().default_state()));
        }
    }
}
