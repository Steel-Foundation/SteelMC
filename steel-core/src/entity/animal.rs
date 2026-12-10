//! Shared vanilla `Animal` state and hooks.

use std::ops::RangeInclusive;
use std::sync::Arc;

use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::{NbtCompound, NbtTag};
use uuid::Uuid;

use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::item_stack::ItemStack;
use steel_registry::vanilla_block_tags::BlockTag;
use steel_registry::vanilla_game_rules::MOB_DROPS;
use steel_registry::{vanilla_blocks, vanilla_entities};
use steel_utils::entity_events::EntityStatus;
use steel_utils::locks::SyncMutex;
use steel_utils::nbt::NbtValueInput as _;
use steel_utils::random::RandomSource;
use steel_utils::types::InteractionHand;
use steel_utils::{BlockPos, UuidExt};

use crate::behavior::InteractionResult;
use crate::entity::ai::path::PathType;
use crate::entity::entities::ExperienceOrbEntity;
use crate::entity::{
    AgeableMob, AgeableMobBase, EntitySpawnReason, Mob, MobBase, SharedEntity, next_entity_id,
};
use crate::player::Player;
use crate::world::{LevelReader, World};

const PARENT_AGE_AFTER_BREEDING: i32 = 6000;
const IN_LOVE_TIME: i32 = 600;
const BREEDING_XP: RangeInclusive<i32> = 1..=7;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AnimalState {
    in_love: i32,
    love_cause: Option<Uuid>,
}

impl AnimalState {
    const fn new() -> Self {
        Self {
            in_love: 0,
            love_cause: None,
        }
    }
}

/// Runtime fields shared by vanilla animals.
#[derive(Debug)]
pub struct AnimalBase {
    state: SyncMutex<AnimalState>,
}

impl AnimalBase {
    /// Creates default animal runtime state.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: SyncMutex::new(AnimalState::new()),
        }
    }

    pub fn initialize_pathfinding_malus(mob_base: &MobBase) {
        let mut malus = mob_base.pathfinding_malus().lock();
        malus.set(PathType::FireInNeighbor, 16.0);
        malus.set(PathType::Fire, -1.0);
    }

    /// Ticks remaining in this animal's in-love state.
    #[must_use]
    pub fn in_love_time(&self) -> i32 {
        self.state.lock().in_love
    }

    /// Sets the ticks remaining in this animal's in-love state.
    pub fn set_in_love_time(&self, in_love: i32) {
        self.state.lock().in_love = in_love;
    }

    /// Decrements vanilla `Animal.inLove` when it is active.
    pub fn tick_in_love_time(&self) {
        let mut state = self.state.lock();
        if state.in_love > 0 {
            state.in_love -= 1;
        }
    }

    /// Returns the UUID of the player who caused this animal to fall in love, if any.
    #[must_use]
    pub fn love_cause_uuid(&self) -> Option<Uuid> {
        self.state.lock().love_cause
    }

    /// Sets the UUID of the player who caused this animal to fall in love.
    pub fn set_love_cause_uuid(&self, love_cause: Option<Uuid>) {
        self.state.lock().love_cause = love_cause;
    }
}

impl Default for AnimalBase {
    fn default() -> Self {
        Self::new()
    }
}

/// Vanilla-shaped behavior shared by entities that extend `Animal`.
pub trait Animal: AgeableMob {
    /// Returns shared animal runtime state.
    fn animal_base(&self) -> &AnimalBase;

    /// Ticks remaining in this animal's in-love state.
    fn in_love_time(&self) -> i32 {
        self.animal_base().in_love_time()
    }

    /// Sets the ticks remaining in this animal's in-love state.
    fn set_in_love_time(&self, in_love: i32) {
        self.animal_base().set_in_love_time(in_love);
    }

    /// Returns the UUID of the player who caused this animal to fall in love, if any.
    fn love_cause_uuid(&self) -> Option<Uuid> {
        self.animal_base().love_cause_uuid()
    }

    /// Sets the UUID of the player who caused this animal to fall in love.
    fn set_love_cause_uuid(&self, love_cause: Option<Uuid>) {
        self.animal_base().set_love_cause_uuid(love_cause);
    }

    /// Returns whether this animal is currently in love.
    fn is_in_love(&self) -> bool {
        self.in_love_time() > 0
    }

    /// Returns whether this animal can currently be fed to fall in love.
    fn can_fall_in_love(&self) -> bool {
        self.in_love_time() <= 0
    }

    /// Sets vanilla love mode and records the player that caused it.
    fn set_in_love(&self, player: Option<&Player>) {
        self.set_in_love_time(IN_LOVE_TIME);
        if let Some(player) = player {
            self.set_love_cause_uuid(Some(player.gameprofile.id()));
        }

        self.broadcast_entity_event(EntityStatus::InLoveHearts);
    }

    /// Resets vanilla love mode without clearing the stored love cause.
    fn reset_love(&self) {
        self.set_in_love_time(0);
    }

    /// Returns whether this animal and `partner` are eligible to breed:
    /// distinct entities of the same type, both currently in love.
    fn can_mate(&self, partner: &dyn Animal) -> bool {
        self.uuid() != partner.uuid()
            && self.entity_type() == partner.entity_type()
            && self.is_in_love()
            && partner.is_in_love()
    }

    /// Returns whether the stack is valid food for this animal.
    fn is_food(&self, _item_stack: &ItemStack) -> bool {
        false
    }

    /// Returns the base breeding experience reward: 1 to 3, randomly.
    fn base_experience_reward_animal(&self) -> i32 {
        1 + rand::random_range(0..3)
    }

    /// Returns the default ticks between ambient sounds for animals.
    fn ambient_sound_interval_animal(&self) -> i32 {
        120
    }

    /// Returns how attractive `pos` is as an AI walk target: favors grass
    /// blocks, otherwise falls back to light-level pathfinding cost.
    fn animal_walk_target_value(&self, pos: BlockPos) -> f32 {
        let Some(world) = self.level() else {
            return 0.0;
        };

        if world.get_block_state(pos.below()).get_block() == &vanilla_blocks::GRASS_BLOCK {
            10.0
        } else {
            world.pathfinding_cost_from_light_levels(pos)
        }
    }

    /// Returns whether light at `pos` is bright enough for an animal to naturally spawn.
    fn is_bright_enough_to_spawn(level: &(impl LevelReader + ?Sized), pos: BlockPos) -> bool
    where
        Self: Sized,
    {
        level.raw_brightness(pos, 0) > 8
    }

    /// Returns whether an animal may naturally spawn at `pos`: the block
    /// below must allow animal spawning, and light must be sufficient unless
    /// the spawn reason ignores light requirements.
    fn check_animal_spawn_rules(
        _entity_type: EntityTypeRef,
        level: &(impl LevelReader + ?Sized),
        spawn_reason: EntitySpawnReason,
        pos: BlockPos,
        _random: &mut RandomSource,
    ) -> bool
    where
        Self: Sized,
    {
        Self::check_animal_spawn_placement(level, spawn_reason, pos)
    }

    /// Checks the animal's supporting block and light for either spawn path.
    fn check_animal_spawn_placement(
        level: &(impl LevelReader + ?Sized),
        spawn_reason: EntitySpawnReason,
        pos: BlockPos,
    ) -> bool
    where
        Self: Sized,
    {
        let bright_enough = spawn_reason.ignores_light_requirements()
            || Self::is_bright_enough_to_spawn(level, pos);
        level
            .get_block_state(pos.below())
            .get_block()
            .has_tag(BlockTag::ANIMALS_SPAWNABLE_ON)
            && bright_enough
    }

    /// Plays this animal's vanilla eating sound.
    fn play_eating_sound(&self) {}

    /// Feeds this animal when holding valid food: triggers love mode for
    /// adults, or speeds up growth for babies; falls back to the
    /// ageable-mob interaction otherwise.
    fn mob_interact_animal(&self, player: &Player, hand: InteractionHand) -> InteractionResult {
        let item_stack = {
            let inventory = player.inventory.lock();
            let item_stack = inventory.get_item_in_hand(hand);
            item_stack.copy_with_count(item_stack.count())
        };

        if !self.is_food(&item_stack) {
            return self.mob_interact_ageable(player, hand);
        }

        let age = self.get_age();
        if age == 0 && self.can_fall_in_love() {
            Mob::use_player_item(self, player, hand);
            self.set_in_love(Some(player));
            self.play_eating_sound();
            return InteractionResult::SuccessServer;
        }

        if self.can_age_up() {
            Mob::use_player_item(self, player, hand);
            self.age_up(
                AgeableMobBase::get_speed_up_seconds_when_feeding(-age),
                true,
            );
            self.play_eating_sound();
            return InteractionResult::Success;
        }

        self.mob_interact_ageable(player, hand)
    }

    /// Creates, initializes, and inserts vanilla breeding offspring.
    fn spawn_child_from_breeding(&self, world: &Arc<World>, partner: &dyn Animal) {
        let Some(offspring) = self.get_breed_offspring(world, partner) else {
            return;
        };

        {
            let Some(offspring_animal) = offspring.as_animal() else {
                log::error!(
                    "breeding entity type {} created non-animal offspring",
                    self.entity_type().key
                );
                return;
            };
            offspring_animal.set_baby(true);
            if let Err(error) = offspring_animal.try_set_position(self.position()) {
                log::error!(
                    "failed to position breeding offspring {} at parent {}: {error}",
                    offspring.id(),
                    self.id()
                );
                return;
            }
            offspring_animal.set_rotation((0.0, 0.0));
            offspring_animal.set_old_position_to_current();

            self.finalize_spawn_child_from_breeding(world, partner, Some(offspring_animal));
        }

        if let Err(error) = world.try_add_entity(offspring) {
            log::error!(
                "failed to add breeding offspring for entity {} to world: {error}",
                self.id()
            );
        }
    }

    /// Applies vanilla breeding side effects after offspring creation.
    fn finalize_spawn_child_from_breeding(
        &self,
        world: &Arc<World>,
        partner: &dyn Animal,
        _offspring: Option<&dyn Animal>,
    ) {
        if self
            .love_cause_uuid()
            .or_else(|| partner.love_cause_uuid())
            .is_some()
        {
            // TODO: Award the animals-bred stat and advancement once those foundations exist.
        }

        self.set_age(PARENT_AGE_AFTER_BREEDING);
        partner.set_age(PARENT_AGE_AFTER_BREEDING);
        self.reset_love();
        partner.reset_love();
        self.broadcast_entity_event(EntityStatus::InLoveHearts);

        if world.get_game_rule(&MOB_DROPS) {
            let orb: SharedEntity = Arc::new(ExperienceOrbEntity::with_value(
                &vanilla_entities::EXPERIENCE_ORB,
                next_entity_id(),
                self.position(),
                rand::random_range(BREEDING_XP),
                Arc::downgrade(world),
            ));
            if let Err(error) = world.try_add_entity(orb) {
                log::debug!("failed to add breeding experience orb: {error}");
            }
        }
    }

    /// Ticks vanilla animal love state.
    fn tick_animal_love(&self) {
        if self.get_age() != 0 {
            self.reset_love();
            return;
        }

        self.animal_base().tick_in_love_time();
        // VANILLA CLIENT-LOCAL: `Animal.aiStep` creates the periodic heart particles.
    }

    /// Clears this animal's in-love state whenever its age isn't exactly zero (adult).
    fn custom_server_ai_step_animal(&self) {
        if self.get_age() != 0 {
            self.reset_love();
        }
    }

    /// Returns vanilla animal far-away despawn behavior.
    fn remove_when_far_away_animal(&self, _dist_sqr: f64) -> bool {
        false
    }

    /// Saves vanilla animal fields.
    fn save_animal(&self, nbt: &mut NbtCompound) {
        nbt.insert("InLove", self.in_love_time());
        if let Some(love_cause) = self.love_cause_uuid() {
            nbt.insert(
                "LoveCause",
                NbtTag::IntArray(love_cause.to_int_array().to_vec()),
            );
        }
    }

    /// Loads vanilla animal fields.
    fn load_animal(&self, nbt: BorrowedNbtCompoundView<'_, '_>) {
        self.set_in_love_time(nbt.int_value("InLove").unwrap_or(0));
        if let Some(love_cause) = nbt.int_array("LoveCause")
            && let Some(uuid) = Uuid::from_int_array(&love_cause)
        {
            self.set_love_cause_uuid(Some(uuid));
        }
    }
}

#[cfg(test)]
mod tests {
    use steel_registry::{REGISTRY, init_vanilla_registry, vanilla_blocks};
    use steel_utils::BlockStateId;
    use steel_utils::random::RandomSource;
    use steel_utils::random::legacy_random::LegacyRandom;
    use steel_worldgen::density_functions::overworld::OverworldNoiseSettings;

    use super::*;
    use crate::entity::entities::PigEntity;

    struct SpawnRuleLevel {
        below_pos: BlockPos,
        below_state: BlockStateId,
        raw_brightness: u8,
    }

    impl LevelReader for SpawnRuleLevel {
        fn get_block_state(&self, pos: BlockPos) -> BlockStateId {
            if pos == self.below_pos {
                return self.below_state;
            }

            REGISTRY.blocks.get_default_state_id(&vanilla_blocks::AIR)
        }

        fn raw_brightness(&self, _pos: BlockPos, _sky_darkening: u8) -> u8 {
            self.raw_brightness
        }

        fn min_y(&self) -> i32 {
            OverworldNoiseSettings::MIN_Y
        }

        fn height(&self) -> i32 {
            OverworldNoiseSettings::HEIGHT
        }

        fn sea_level(&self) -> i32 {
            OverworldNoiseSettings::SEA_LEVEL
        }
    }

    fn spawn_rule_level(block_below: BlockStateId, raw_brightness: u8) -> SpawnRuleLevel {
        SpawnRuleLevel {
            below_pos: BlockPos::new(0, 63, 0),
            below_state: block_below,
            raw_brightness,
        }
    }

    #[test]
    fn animal_spawn_rules_require_spawnable_block_tag() {
        init_vanilla_registry();
        let level = spawn_rule_level(vanilla_blocks::STONE.default_state(), 15);

        assert!(!<PigEntity as Animal>::check_animal_spawn_rules(
            &vanilla_entities::PIG,
            &level,
            EntitySpawnReason::Natural,
            BlockPos::new(0, 64, 0),
            &mut RandomSource::Legacy(LegacyRandom::from_seed(0)),
        ));
    }

    #[test]
    fn animal_spawn_rules_require_raw_brightness_above_eight() {
        init_vanilla_registry();
        let level = spawn_rule_level(vanilla_blocks::GRASS_BLOCK.default_state(), 8);

        assert!(!<PigEntity as Animal>::check_animal_spawn_rules(
            &vanilla_entities::PIG,
            &level,
            EntitySpawnReason::Natural,
            BlockPos::new(0, 64, 0),
            &mut RandomSource::Legacy(LegacyRandom::from_seed(0)),
        ));

        let level = spawn_rule_level(vanilla_blocks::GRASS_BLOCK.default_state(), 9);

        assert!(<PigEntity as Animal>::check_animal_spawn_rules(
            &vanilla_entities::PIG,
            &level,
            EntitySpawnReason::Natural,
            BlockPos::new(0, 64, 0),
            &mut RandomSource::Legacy(LegacyRandom::from_seed(0)),
        ));
    }

    #[test]
    fn animal_spawn_rules_trial_spawner_ignores_light() {
        init_vanilla_registry();
        let level = spawn_rule_level(vanilla_blocks::GRASS_BLOCK.default_state(), 0);

        assert!(<PigEntity as Animal>::check_animal_spawn_rules(
            &vanilla_entities::PIG,
            &level,
            EntitySpawnReason::TrialSpawner,
            BlockPos::new(0, 64, 0),
            &mut RandomSource::Legacy(LegacyRandom::from_seed(0)),
        ));
    }
}
