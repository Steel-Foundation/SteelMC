//! Vanilla `NeutralMob`: persistent anger shared by neutral mobs.
//!
//! State lives in the [`NeutralMobBase`] component, which the implementing
//! entity declares as an `#[entity(component)]` so it is saved and loaded with
//! the entity; behavior lives on the [`NeutralMob`] capability.

mod component;

use steel_registry::vanilla_game_rules::{FORGIVE_DEAD_PLAYERS, UNIVERSAL_ANGER};
use steel_utils::types::Difficulty;

use crate::entity::prelude::*;
use crate::entity::{Entity, EntityReference, Living, Mob};
use crate::player::Player;
use crate::world::World;
pub use component::NeutralMobBase;

const NO_ANGER_END_TIME: i64 = -1;

/// A mob with vanilla `NeutralMob` persistent anger.
pub trait NeutralMob: Entity {
    /// Returns the persistent anger state.
    fn neutral_mob_base(&self) -> &NeutralMobBase;

    /// Returns this entity as a mob.
    fn neutral_mob_view(&self) -> Mob<'_>;

    /// Restarts the anger timer with this type's anger duration.
    fn start_persistent_anger_timer(&self);

    /// Returns the game time at which anger ends.
    fn persistent_anger_end_time(&self) -> i64 {
        self.neutral_mob_base().persistent_anger_end_time()
    }

    /// Sets the game time at which anger ends.
    fn set_persistent_anger_end_time(&self, end_time: i64) {
        self.neutral_mob_base()
            .set_persistent_anger_end_time(end_time);
    }

    /// Returns the entity this mob remains angry at.
    fn persistent_anger_target(&self) -> Option<EntityReference> {
        self.neutral_mob_base().persistent_anger_target()
    }

    /// Sets the entity this mob remains angry at.
    fn set_persistent_anger_target(&self, target: Option<EntityReference>) {
        self.neutral_mob_base().set_persistent_anger_target(target);
    }

    /// Sets anger to expire after `remaining_time` ticks.
    fn set_time_to_remain_angry(&self, remaining_time: i64) {
        let Some(world) = self.level() else {
            return;
        };
        self.set_persistent_anger_end_time(world.game_time() + remaining_time);
    }

    /// Refreshes anger from the current and remembered targets.
    fn update_persistent_anger(&self, world: &World, stay_angry_if_target_present: bool) {
        let mob = self.neutral_mob_view();
        let previous_target = mob.target_unchecked();
        let persistent_target = self.persistent_anger_target();

        if let Some(previous) = &previous_target
            && previous
                .cast::<Living<'_>>()
                .is_some_and(|living| living.is_dead_or_dying())
            && persistent_target
                .as_ref()
                .is_some_and(|reference| reference.matches(previous.as_ref()))
            && previous.cast::<Mob<'_>>().is_some()
        {
            self.stop_being_angry();
            return;
        }

        let target = mob.target();
        if let Some(target) = &target {
            let new_target = persistent_target
                .as_ref()
                .is_none_or(|reference| !reference.matches(target.as_ref()));
            if new_target {
                self.set_persistent_anger_target(Some(EntityReference::from_entity(target)));
            }
            if new_target || stay_angry_if_target_present {
                self.start_persistent_anger_timer();
            }
        }

        if persistent_target.is_some()
            && !self.is_angry()
            && (target.is_none()
                || !target
                    .as_ref()
                    .is_some_and(|entity| is_valid_player_target(entity.as_ref()))
                || !stay_angry_if_target_present)
        {
            self.stop_being_angry();
        }

        let player_target = persistent_target.and_then(|reference| reference.get_entity(world));
        if let Some(entity) = player_target
            && entity.cast::<Player>().is_some_and(|player| {
                player.has_infinite_materials()
                    || player.is_spectator()
                    || world.difficulty() == Difficulty::Peaceful
            })
        {
            self.stop_being_angry();
        }
    }

    /// Returns whether this mob is angry at `entity`.
    fn is_angry_at(&self, entity: &dyn Entity, world: &World) -> bool {
        let Some(target) = entity.cast::<Living<'_>>() else {
            return false;
        };
        if !self.neutral_mob_view().can_attack(&target) {
            return false;
        }

        if is_valid_player_target(entity) && self.is_angry_at_all_players(world) {
            return true;
        }

        self.persistent_anger_target()
            .is_some_and(|reference| reference.matches(entity))
    }

    /// Returns whether universal anger makes this mob angry at every player.
    fn is_angry_at_all_players(&self, world: &World) -> bool {
        world.get_game_rule(&UNIVERSAL_ANGER)
            && self.is_angry()
            && self.persistent_anger_target().is_none()
    }

    /// Returns whether the persistent anger timer is still running.
    fn is_angry(&self) -> bool {
        let end_time = self.persistent_anger_end_time();
        if end_time > 0
            && let Some(world) = self.level()
        {
            return end_time - world.game_time() > 0;
        }
        false
    }

    /// Forgives a player on death when `forgiveDeadPlayers` is enabled.
    fn player_died(&self, world: &World, player: &Player) {
        if world.get_game_rule(&FORGIVE_DEAD_PLAYERS)
            && self
                .persistent_anger_target()
                .is_some_and(|reference| reference.matches(player))
        {
            self.stop_being_angry();
        }
    }

    /// Clears the target and refreshes universal anger.
    fn forget_current_target_and_refresh_universal_anger(&self) {
        self.stop_being_angry();
        self.start_persistent_anger_timer();
    }

    /// Clears all anger state and the current target.
    fn stop_being_angry(&self) {
        let mob = self.neutral_mob_view();
        mob.set_last_hurt_by_mob(None);
        self.set_persistent_anger_target(None);
        let _ = mob.set_target(None);
        self.set_persistent_anger_end_time(NO_ANGER_END_TIME);
    }
}

fn is_valid_player_target(target: &dyn Entity) -> bool {
    target.cast::<Player>().is_some_and(|player| {
        !player.has_infinite_materials()
            && !player.is_spectator()
            && player
                .level()
                .is_some_and(|world| world.difficulty() != Difficulty::Peaceful)
    })
}
