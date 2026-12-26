//! Fire block behavior implementation.
//!
//! Vanilla splits fire into `BaseFireBlock` (portal logic, placement checks) and `FireBlock`
//! (spreading, aging). This combines the portal-relevant parts from `BaseFireBlock`.

use std::sync::Arc;

use steel_macros::block_behavior;
use steel_registry::blocks::BlockRef;
use steel_registry::blocks::block_state_ext::BlockStateExt;
use steel_registry::blocks::properties::BlockStateProperties;
use steel_registry::level_events;
use steel_registry::vanilla_block_tags::BlockTag;
use steel_registry::vanilla_blocks;
use steel_registry::vanilla_damage_types;
use steel_registry::vanilla_dimension_types;
use steel_registry::vanilla_game_rules;
use steel_utils::axis::Axis;
use steel_utils::random::Random;
use steel_utils::random::legacy_random::LegacyRandom;
use steel_utils::types::UpdateFlags;
use steel_utils::{BlockPos, BlockStateId, Direction, Identifier};

use crate::behavior::block::BlockBehavior;
use crate::behavior::blocks::redstone::TntBlock;
use crate::behavior::context::BlockPlaceContext;
use crate::behavior::fire_flammables;
use crate::entity::damage::DamageSource;
use crate::entity::{
    Entity, EntityMethods as _, InsideBlockEffectCollector, InsideBlockEffectType,
};
use crate::player::Player;
use crate::portal::portal_shape::{PortalShape, nether_portal_config};
use crate::world::{LevelReader, ScheduledTickAccess, World};

/// Minimum delay before fire reschedules its next tick, in ticks.
const FIRE_TICK_DELAY_MIN: i32 = 30;
/// Maximum delay before fire reschedules its next tick, in ticks.
const FIRE_TICK_DELAY_MAX: i32 = 39;

/// Maximum fire age, derived from the vanilla `age` property.
const MAX_FIRE_AGE: i32 = BlockStateProperties::AGE_15.max as i32;

/// Bound for the random age increase applied on each fire tick.
const FIRE_TICK_AGE_BOUND: i32 = 3;
/// Divisor applied to the random age increase on each fire tick.
const FIRE_TICK_AGE_DIVISOR: i32 = 2;

/// Base chance for rain to extinguish fire.
const RAIN_EXTINGUISH_CHANCE: f32 = 0.2;
/// Additional rain extinguish chance per fire age.
const RAIN_EXTINGUISH_CHANCE_PER_AGE: f32 = 0.03;

/// Fire older than this without a sturdy base or flammable neighbor burns out.
const MAX_UNSUPPORTED_FIRE_AGE: i32 = 3;
/// Roll bound for fire at max age to extinguish when nothing below can burn.
const FIRE_SELF_EXTINGUISH_ROLL: i32 = 4;

/// Burn-out roll bound for horizontal neighbors.
const BURN_OUT_ROLL_BOUND_HORIZONTAL: i32 = 300;
/// Burn-out roll bound for the blocks above and below.
const BURN_OUT_ROLL_BOUND_VERTICAL: i32 = 250;
/// Reduction to the burn-out roll bounds with Increased Fire Burnout.
const INCREASED_FIRE_BURNOUT_REDUCTION: i32 = 50;

/// Age offset in the burn-out survival roll.
const BURN_OUT_SURVIVAL_AGE_OFFSET: i32 = 10;
/// Threshold in the burn-out survival roll.
const BURN_OUT_SURVIVAL_THRESHOLD: i32 = 5;

/// Bound for the random age increase when fire spreads or survives a burn-out.
const FIRE_SPREAD_AGE_BOUND: i32 = 5;
/// Divisor for the random age increase when fire spreads or survives a burn-out.
const FIRE_SPREAD_AGE_DIVISOR: i32 = 4;

/// Constant ignite odds bonus in the spread odds formula.
const FIRE_SPREAD_IGNITE_BONUS: i32 = 40;
/// Difficulty multiplier in the spread odds formula.
const FIRE_SPREAD_DIFFICULTY_MULTIPLIER: i32 = 7;
/// Age offset in the spread odds formula.
const FIRE_SPREAD_AGE_OFFSET: i32 = 30;
/// Divisor for spread odds with Increased Fire Burnout.
const INCREASED_FIRE_BURNOUT_ODDS_DIVISOR: i32 = 2;

/// Base spread roll bound.
const FIRE_SPREAD_RATE_BASE: i32 = 100;
/// Additional spread roll bound per block above the first extra height level.
const FIRE_SPREAD_RATE_PER_LEVEL: i32 = 100;

/// Behavior for fire blocks.
#[block_behavior]
pub struct FireBlock {
    block: BlockRef,
}

impl FireBlock {
    /// Creates a new fire block behavior.
    #[must_use]
    pub const fn new(block: BlockRef) -> Self {
        Self { block }
    }

    /// Returns true if the world supports nether portal creation.
    ///
    /// Vanilla expresses this in terms of dimensions; Steel checks the loaded
    /// world's vanilla dimension type.
    pub(crate) fn in_portal_world(world: &World) -> bool {
        world.dimension_type == &vanilla_dimension_types::OVERWORLD
            || world.dimension_type == &vanilla_dimension_types::THE_NETHER
    }

    /// Checks if fire can be placed at `pos`, matching vanilla's `BaseFireBlock.canBePlacedAt`.
    /// Position must be air AND (fire can survive there OR it's a valid portal location).
    pub(crate) fn can_be_placed_at(
        world: &Arc<World>,
        pos: BlockPos,
        forward_dir: Direction,
    ) -> bool {
        if !world.get_block_state(pos).is_air() {
            return false;
        }
        Self::selected_fire_can_survive_at(world.as_ref(), pos)
            || Self::is_portal(world, pos, forward_dir)
    }

    /// Steel equivalent of vanilla's `BaseFireBlock.getState` for selecting
    /// between soul fire and regular fire.
    pub(crate) fn get_state(world: &dyn LevelReader, pos: BlockPos) -> BlockStateId {
        if SoulFireBlock::can_survive_at(world, pos) {
            vanilla_blocks::SOUL_FIRE.default_state()
        } else {
            Self::placement_state(world, pos, &vanilla_blocks::FIRE)
        }
    }

    fn selected_fire_can_survive_at(world: &dyn LevelReader, pos: BlockPos) -> bool {
        SoulFireBlock::can_survive_at(world, pos) || Self::can_survive_at(world, pos)
    }

    /// Matches vanilla's `FireBlock.canSurvive`: block below has a sturdy top face,
    /// or an adjacent block is flammable.
    fn can_survive_at(world: &dyn LevelReader, pos: BlockPos) -> bool {
        let below_pos = pos.below();
        world.is_face_sturdy(world.get_block_state(below_pos), below_pos, Direction::Up)
            || Self::is_valid_fire_location(world, pos)
    }

    /// Connects fire to flammable neighbors when placed above a non sturdy block.
    fn placement_state(world: &dyn LevelReader, pos: BlockPos, block: BlockRef) -> BlockStateId {
        let below_pos = pos.below();
        let below_state = world.get_block_state(below_pos);
        if Self::can_burn(below_state)
            || world.is_face_sturdy(below_state, below_pos, Direction::Up)
        {
            return block.default_state();
        }
        let mut state = block.default_state();
        for (direction, property) in [
            (Direction::Up, &BlockStateProperties::UP),
            (Direction::North, &BlockStateProperties::NORTH),
            (Direction::East, &BlockStateProperties::EAST),
            (Direction::South, &BlockStateProperties::SOUTH),
            (Direction::West, &BlockStateProperties::WEST),
        ] {
            if Self::can_burn(world.get_block_state(pos.relative(direction))) {
                state = state.set_value(property, true);
            }
        }
        state
    }

    /// Valid when a neighbor can burn.
    fn is_valid_fire_location(world: &dyn LevelReader, pos: BlockPos) -> bool {
        Direction::ALL
            .iter()
            .any(|&direction| Self::can_burn(world.get_block_state(pos.relative(direction))))
    }

    fn can_burn(state: BlockStateId) -> bool {
        Self::get_ignite_odds(state) > 0
    }

    fn get_burn_odds(state: BlockStateId) -> i32 {
        if state.try_get_value(&BlockStateProperties::WATERLOGGED) == Some(true) {
            return 0;
        }
        fire_flammables::odds(state.get_block()).1
    }

    /// Fire reschedules itself 30 to 39 ticks later.
    fn fire_tick_delay(random: &mut impl Random) -> i32 {
        random.next_i32_between(FIRE_TICK_DELAY_MIN, FIRE_TICK_DELAY_MAX)
    }

    fn is_near_rain(world: &World, pos: BlockPos) -> bool {
        world.is_raining_at(pos)
            || world.is_raining_at(pos.west())
            || world.is_raining_at(pos.east())
            || world.is_raining_at(pos.north())
            || world.is_raining_at(pos.south())
    }

    /// Highest ignite odds among the neighbors of an empty position.
    fn get_ignite_odds_at(world: &World, pos: BlockPos) -> i32 {
        if !world.get_block_state(pos).is_air() {
            return 0;
        }
        Direction::ALL
            .into_iter()
            .map(|direction| Self::get_ignite_odds(world.get_block_state(pos.relative(direction))))
            .max()
            .unwrap_or(0)
    }

    /// Computes the next fire age after surviving a burn-out or spreading.
    fn next_fire_age(age: i32, random: &mut impl Random) -> i32 {
        MAX_FIRE_AGE
            .min(age + random.next_i32_bounded(FIRE_SPREAD_AGE_BOUND) / FIRE_SPREAD_AGE_DIVISOR)
    }

    fn check_burn_out(
        world: &Arc<World>,
        pos: BlockPos,
        roll_bound: i32,
        random: &mut impl Random,
        age: i32,
    ) {
        let old_state = world.get_block_state(pos);
        let burn_odds = Self::get_burn_odds(old_state);

        if random.next_i32_bounded(roll_bound) >= burn_odds {
            return;
        }

        let replacement = if random.next_i32_bounded(age + BURN_OUT_SURVIVAL_AGE_OFFSET)
            < BURN_OUT_SURVIVAL_THRESHOLD
            && !world.is_raining_at(pos)
        {
            let new_age = Self::next_fire_age(age, random);
            Self::get_state_with_age(world, pos, new_age)
        } else {
            vanilla_blocks::AIR.default_state()
        };

        world.set_block(pos, replacement, UpdateFlags::UPDATE_ALL);

        if old_state.get_block() == &vanilla_blocks::TNT {
            TntBlock::prime(world, pos);
        }
    }

    /// Extinguishes fire when it rains nearby. Returns true when the fire was removed.
    fn extinguished_by_rain(
        world: &Arc<World>,
        pos: BlockPos,
        age: i32,
        infini_burn: bool,
        random: &mut impl Random,
    ) -> bool {
        let extinguish = !infini_burn
            && world.is_raining()
            && Self::is_near_rain(world, pos)
            && random.next_f32()
                < RAIN_EXTINGUISH_CHANCE
                    + f32::from(clamp_age(age)) * RAIN_EXTINGUISH_CHANCE_PER_AGE;
        if extinguish {
            world.set_block(
                pos,
                vanilla_blocks::AIR.default_state(),
                UpdateFlags::UPDATE_ALL,
            );
        }
        extinguish
    }

    /// Attempts to burn out the blocks neighboring a fire.
    fn burn_out_neighbors(
        world: &Arc<World>,
        pos: BlockPos,
        age: i32,
        increased_burnout: bool,
        random: &mut impl Random,
    ) {
        let extra = if increased_burnout {
            -INCREASED_FIRE_BURNOUT_REDUCTION
        } else {
            0
        };
        for (neighbor_pos, roll_bound) in [
            (pos.east(), BURN_OUT_ROLL_BOUND_HORIZONTAL),
            (pos.west(), BURN_OUT_ROLL_BOUND_HORIZONTAL),
            (pos.below(), BURN_OUT_ROLL_BOUND_VERTICAL),
            (pos.above(), BURN_OUT_ROLL_BOUND_VERTICAL),
            (pos.north(), BURN_OUT_ROLL_BOUND_HORIZONTAL),
            (pos.south(), BURN_OUT_ROLL_BOUND_HORIZONTAL),
        ] {
            Self::check_burn_out(world, neighbor_pos, roll_bound + extra, random, age);
        }
    }

    /// Spreads fire into nearby empty positions with positive ignite odds.
    fn spread_fire(
        world: &Arc<World>,
        pos: BlockPos,
        age: i32,
        increased_burnout: bool,
        random: &mut impl Random,
    ) {
        for xx in -1..=1 {
            for zz in -1..=1 {
                for yy in -1..=4 {
                    if xx == 0 && yy == 0 && zz == 0 {
                        continue;
                    }
                    let test_pos = pos.offset(xx, yy, zz);
                    let ignite_odds = Self::get_ignite_odds_at(world, test_pos);
                    if ignite_odds <= 0 {
                        continue;
                    }
                    let odds = (ignite_odds
                        + FIRE_SPREAD_IGNITE_BONUS
                        + world.difficulty() as i32 * FIRE_SPREAD_DIFFICULTY_MULTIPLIER)
                        / (age + FIRE_SPREAD_AGE_OFFSET)
                        / if increased_burnout {
                            INCREASED_FIRE_BURNOUT_ODDS_DIVISOR
                        } else {
                            1
                        };
                    if odds <= 0 {
                        continue;
                    }
                    let rate = FIRE_SPREAD_RATE_BASE
                        + if yy > 1 {
                            (yy - 1) * FIRE_SPREAD_RATE_PER_LEVEL
                        } else {
                            0
                        };
                    if random.next_i32_bounded(rate) <= odds
                        && (!world.is_raining() || !Self::is_near_rain(world, test_pos))
                    {
                        let spread_age = Self::next_fire_age(age, random);
                        let spread_state = Self::get_state_with_age(world, test_pos, spread_age);
                        world.set_block(test_pos, spread_state, UpdateFlags::UPDATE_ALL);
                    }
                }
            }
        }
    }

    fn get_state_with_age(world: &dyn LevelReader, pos: BlockPos, age: i32) -> BlockStateId {
        let state = Self::get_state(world, pos);
        if state.get_block() == &vanilla_blocks::FIRE {
            state.set_value(&BlockStateProperties::AGE_15, clamp_age(age))
        } else {
            state
        }
    }

    /// Whether `state`'s block is in the dimension's infiniburn tag.
    fn is_infiniburn(world: &World, state: BlockStateId) -> bool {
        let infiniburn = world.dimension_type.infiniburn;
        let tag = infiniburn.strip_prefix('#').unwrap_or(infiniburn);

        tag.parse::<Identifier>()
            .is_ok_and(|tag| state.get_block().has_tag(&tag))
    }

    /// The fire radius game rule. A finite radius also needs a player
    /// within it.
    fn can_spread_fire_around(world: &World, pos: BlockPos) -> bool {
        let radius = world.get_game_rule(&vanilla_game_rules::FIRE_SPREAD_RADIUS_AROUND_PLAYER);
        radius == -1 || Self::any_player_close_enough_to(world, pos, radius)
    }

    fn any_player_close_enough_to(world: &World, pos: BlockPos, radius: i32) -> bool {
        let corner = pos.0.as_dvec3();
        let radius = f64::from(radius);

        let mut found = false;
        world.players.iter_players(|_, player| {
            if !player.is_spectator() && player.position().distance(corner) < radius {
                found = true;
                return false;
            }
            true
        });
        found
    }

    fn get_ignite_odds(state: BlockStateId) -> i32 {
        if state.try_get_value(&BlockStateProperties::WATERLOGGED) == Some(true) {
            return 0;
        }
        fire_flammables::odds(state.get_block()).0
    }

    /// Matches vanilla's `BaseFireBlock.isPortal`: checks if placing fire here could form a portal.
    /// Requires a portal-capable world, adjacent obsidian, and a valid empty portal shape.
    fn is_portal(world: &Arc<World>, pos: BlockPos, forward_dir: Direction) -> bool {
        if !Self::in_portal_world(world) {
            return false;
        }

        let has_obsidian = Direction::ALL.iter().any(|&dir| {
            world.get_block_state(pos.relative(dir)).get_block() == &vanilla_blocks::OBSIDIAN
        });
        if !has_obsidian {
            return false;
        }

        let preferred_axis = if forward_dir.get_axis().is_horizontal() {
            forward_dir.rotate_y_counter_clockwise().get_axis()
        } else if rand::random::<bool>() {
            Axis::X
        } else {
            Axis::Z
        };

        let config = nether_portal_config();
        PortalShape::find_empty_portal_shape_with_axis(world, pos, preferred_axis, &config)
            .is_some()
    }

    fn queue_entity_contact_effects(
        effect_collector: &mut InsideBlockEffectCollector,
        fire_damage: f32,
    ) {
        effect_collector.apply(InsideBlockEffectType::ClearFreeze);
        effect_collector.apply(InsideBlockEffectType::FireIgnite);
        effect_collector.run_after(
            InsideBlockEffectType::FireIgnite,
            Box::new(move |entity| {
                if !entity.fire_immune()
                    && let Some(entity_world) = entity.level()
                {
                    entity.hurt(
                        &entity_world,
                        &DamageSource::environment(&vanilla_damage_types::IN_FIRE),
                        fire_damage,
                    );
                }
            }),
        );
    }
}

impl BlockBehavior for FireBlock {
    /// Ages, extinguishes, burns out and spreads fire.
    fn tick(&self, state: BlockStateId, world: &Arc<World>, pos: BlockPos) {
        let mut random = LegacyRandom::from_seed(rand::random());
        world.schedule_block_tick_default(pos, self.block, Self::fire_tick_delay(&mut random));
        if !Self::can_spread_fire_around(world, pos) {
            return;
        }
        if !self.can_survive(state, world, pos) {
            world.set_block(
                pos,
                vanilla_blocks::AIR.default_state(),
                UpdateFlags::UPDATE_ALL,
            );
        }

        let below_pos = pos.below();
        let below_state = world.get_block_state(below_pos);
        let infini_burn = Self::is_infiniburn(world, below_state);
        let age = i32::from(
            state
                .try_get_value(&BlockStateProperties::AGE_15)
                .unwrap_or(0),
        );

        if Self::extinguished_by_rain(world, pos, age, infini_burn, &mut random) {
            return;
        }

        let new_age = MAX_FIRE_AGE
            .min(age + random.next_i32_bounded(FIRE_TICK_AGE_BOUND) / FIRE_TICK_AGE_DIVISOR);
        if age != new_age {
            let aged = state.set_value(&BlockStateProperties::AGE_15, clamp_age(new_age));
            world.set_block(pos, aged, UpdateFlags::UPDATE_NONE);
        }

        if !infini_burn {
            if !Self::is_valid_fire_location(world, pos) {
                if !world.is_face_sturdy(below_state, below_pos, Direction::Up)
                    || age > MAX_UNSUPPORTED_FIRE_AGE
                {
                    world.set_block(
                        pos,
                        vanilla_blocks::AIR.default_state(),
                        UpdateFlags::UPDATE_ALL,
                    );
                }
                return;
            }
            if age == MAX_FIRE_AGE
                && random.next_i32_bounded(FIRE_SELF_EXTINGUISH_ROLL) == 0
                && !Self::can_burn(below_state)
            {
                world.set_block(
                    pos,
                    vanilla_blocks::AIR.default_state(),
                    UpdateFlags::UPDATE_ALL,
                );
                return;
            }
        }

        // TODO: Read INCREASED_FIRE_BURNOUT once environment attributes land.
        let increased_burnout = false;
        Self::burn_out_neighbors(world, pos, age, increased_burnout, &mut random);
        Self::spread_fire(world, pos, age, increased_burnout, &mut random);
    }

    /// Keeps fire's age while it can survive.
    fn update_shape(
        &self,
        state: BlockStateId,
        world: &dyn ScheduledTickAccess,
        pos: BlockPos,
        _direction: Direction,
        _neighbor_pos: BlockPos,
        _neighbor_state: BlockStateId,
    ) -> BlockStateId {
        if !self.can_survive(state, world, pos) {
            return vanilla_blocks::AIR.default_state();
        }
        let age = state
            .try_get_value(&BlockStateProperties::AGE_15)
            .unwrap_or(0);
        Self::get_state_with_age(world, pos, i32::from(age))
    }

    fn get_state_for_placement(&self, context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        Some(Self::get_state(context.world.as_ref(), context.place_pos()))
    }

    fn can_survive(&self, _state: BlockStateId, world: &dyn LevelReader, pos: BlockPos) -> bool {
        Self::can_survive_at(world, pos)
    }

    fn entity_inside(
        &self,
        _state: BlockStateId,
        _world: &Arc<World>,
        _pos: BlockPos,
        _entity: &dyn Entity,
        effect_collector: &mut InsideBlockEffectCollector,
        _is_precise: bool,
    ) {
        Self::queue_entity_contact_effects(effect_collector, 1.0);
    }

    fn on_place(
        &self,
        state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        old_state: BlockStateId,
        _moved_by_piston: bool,
    ) {
        world.schedule_block_tick_default(
            pos,
            self.block,
            Self::fire_tick_delay(&mut LegacyRandom::from_seed(rand::random())),
        );

        // Only attempt portal creation when fire is newly placed, not when replacing itself
        if old_state.get_block() == state.get_block() {
            return;
        }

        if Self::in_portal_world(world)
            && let Some(shape) =
                PortalShape::find_empty_portal_shape(world, pos, &nether_portal_config())
        {
            shape.place_portal_blocks(world);
            return;
        }

        if !self.can_survive(state, world, pos) {
            world.set_block(
                pos,
                vanilla_blocks::AIR.default_state(),
                UpdateFlags::UPDATE_ALL,
            );
        }
    }
    fn player_will_destroy(
        &self,
        state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        _player: &Player,
    ) -> BlockStateId {
        world.level_event(level_events::SOUND_EXTINGUISH_FIRE, pos, 0, None);
        state
    }
}

/// Saturates a computed age to the property's range.
fn clamp_age(age: i32) -> u8 {
    let min = i32::from(BlockStateProperties::AGE_15.min);
    u8::try_from(age.clamp(min, MAX_FIRE_AGE)).unwrap_or(BlockStateProperties::AGE_15.max)
}

/// Behavior for soul fire survival.
///
/// Vanilla keeps this as `SoulFireBlock`, separate from normal `FireBlock`.

#[block_behavior]
pub struct SoulFireBlock {
    block: BlockRef,
}

impl SoulFireBlock {
    /// Creates a new soul fire block behavior.
    #[must_use]
    pub const fn new(block: BlockRef) -> Self {
        Self { block }
    }

    fn can_survive_at(world: &dyn LevelReader, pos: BlockPos) -> bool {
        let block_below = world.get_block_state(pos.below()).get_block();
        block_below.has_tag(BlockTag::SOUL_FIRE_BASE_BLOCKS)
    }
}

impl BlockBehavior for SoulFireBlock {
    /// Removes soul fire when its supporting block no longer allows it to survive
    fn update_shape(
        &self,
        state: BlockStateId,
        world: &dyn ScheduledTickAccess,
        pos: BlockPos,
        direction: Direction,
        _neighbor_pos: BlockPos,
        _neighbor_state: BlockStateId,
    ) -> BlockStateId {
        if direction == Direction::Down && !self.can_survive(state, world, pos) {
            return vanilla_blocks::AIR.default_state();
        }
        state
    }

    fn get_state_for_placement(&self, context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        let state = self.block.default_state();
        self.can_survive(state, context.world, context.place_pos())
            .then_some(state)
    }

    fn can_survive(&self, _state: BlockStateId, world: &dyn LevelReader, pos: BlockPos) -> bool {
        Self::can_survive_at(world, pos)
    }

    fn entity_inside(
        &self,
        _state: BlockStateId,
        _world: &Arc<World>,
        _pos: BlockPos,
        _entity: &dyn Entity,
        effect_collector: &mut InsideBlockEffectCollector,
        _is_precise: bool,
    ) {
        FireBlock::queue_entity_contact_effects(effect_collector, 2.0);
    }
    fn player_will_destroy(
        &self,
        state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        _player: &Player,
    ) -> BlockStateId {
        world.level_event(level_events::SOUND_EXTINGUISH_FIRE, pos, 0, None);
        state
    }
}

#[cfg(test)]
mod tests {
    use steel_registry::{
        blocks::block_state_ext::BlockStateExt, init_vanilla_registry, vanilla_blocks,
    };
    use steel_utils::{BlockPos, BlockStateId, Direction};

    use super::{FireBlock, SoulFireBlock};
    use crate::behavior::block::BlockBehavior;
    use crate::test_support::TestLevel;

    const POS: BlockPos = BlockPos::new(0, 64, 0);

    fn level_with_support(support_state: BlockStateId) -> TestLevel {
        TestLevel::default()
            .with_min_y(0)
            .with_block(POS.below(), support_state)
    }

    #[test]
    fn get_state_selects_soul_fire_on_soul_fire_base_block() {
        init_vanilla_registry();

        let level = level_with_support(vanilla_blocks::SOUL_SAND.default_state());

        assert_eq!(
            FireBlock::get_state(&level, POS).get_block(),
            &vanilla_blocks::SOUL_FIRE
        );
        assert!(FireBlock::selected_fire_can_survive_at(&level, POS));
    }

    #[test]
    fn get_state_selects_regular_fire_otherwise() {
        init_vanilla_registry();

        let level = level_with_support(vanilla_blocks::STONE.default_state());

        assert_eq!(
            FireBlock::get_state(&level, POS).get_block(),
            &vanilla_blocks::FIRE
        );
    }
    #[test]
    fn update_shape_removes_unsupported_fire() {
        init_vanilla_registry();
        let behavior = FireBlock::new(&vanilla_blocks::FIRE);
        let state = vanilla_blocks::FIRE.default_state();
        let level = TestLevel::default();
        let result = behavior.update_shape(
            state,
            &level,
            POS,
            Direction::Down,
            POS.below(),
            vanilla_blocks::AIR.default_state(),
        );
        assert_eq!(result.get_block(), &vanilla_blocks::AIR);
    }

    #[test]
    fn update_shape_removes_unsupported_soul_fire() {
        init_vanilla_registry();
        let behavior = SoulFireBlock::new(&vanilla_blocks::SOUL_FIRE);
        let state = vanilla_blocks::SOUL_FIRE.default_state();
        let level = TestLevel::default();
        let result = behavior.update_shape(
            state,
            &level,
            POS,
            Direction::Down,
            POS.below(),
            vanilla_blocks::AIR.default_state(),
        );
        assert_eq!(result.get_block(), &vanilla_blocks::AIR);
    }
}
