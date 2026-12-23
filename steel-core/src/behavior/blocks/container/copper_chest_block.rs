//! Copper chest behavior
// TODO: Check sitting cats above the chest when combining halves
// TODO: Anger nearby piglins on interaction
// TODO: Support facing rotation and mirroring for structure transforms
// TODO: Provide copperblock conversion with connected half and oxidation normalization

use std::sync::{Arc, Weak};

use steel_macros::block_behavior;
use steel_registry::blocks::BlockRef;
use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::blocks::properties::{
    BlockStateProperties, BoolProperty, ChestType, EnumProperty,
};
use steel_registry::items::item::BlockHitResult;
use steel_registry::sound_event::SoundEventRef;
use steel_registry::vanilla_block_tags::BlockTag;
use steel_registry::{REGISTRY, vanilla_block_entity_types};
use steel_utils::{BlockPos, BlockStateId, Direction, Downcast};

use crate::behavior::block::{BlockBehavior, schedule_water_tick_if_waterlogged};
use crate::behavior::blocks::{
    WeatherState, WeatheringCopper, get_comparator_output, use_without_item,
};
use crate::behavior::waxables::get_normal_from_waxed_variant;
use crate::behavior::weathering::get_weather_state;
use crate::behavior::{BlockEntityCreation, BlockPlaceContext, InteractionResult, InventoryAccess};
use crate::block_entity::BLOCK_ENTITIES;
use crate::block_entity::entities::ChestBlockEntity;
use crate::entity::ai::path::PathComputationType;
use crate::loot::OperationResult;
use crate::player::Player;
use crate::world::{LevelReader, ScheduledTickAccess, World};

const CHEST_TYPE: &EnumProperty<ChestType> = &BlockStateProperties::CHEST_TYPE;
const FACING: &EnumProperty<Direction> = &BlockStateProperties::FACING;
const WATERLOGGED: &BoolProperty = &BlockStateProperties::WATERLOGGED;

/// Copper chest behaviour
#[block_behavior]
pub struct CopperChestBlock {
    block: BlockRef,
    #[allow(unused)]
    #[json_arg(r#enum = "WeatherState", json = "weather_state")]
    weathering: WeatheringCopper,
    #[json_arg(sound_events)]
    pub(crate) open_sound: SoundEventRef,
    #[json_arg(sound_events)]
    pub(crate) close_sound: SoundEventRef,
}

impl CopperChestBlock {
    /// creates a new chest behaviour
    #[must_use]
    pub const fn new(
        block: BlockRef,
        weathering: WeatherState,
        open_sound: SoundEventRef,
        close_sound: SoundEventRef,
    ) -> Self {
        Self {
            block,
            weathering: WeatheringCopper::new(weathering),
            open_sound,
            close_sound,
        }
    }
}

impl BlockBehavior for CopperChestBlock {
    fn update_shape(
        &self,
        state: BlockStateId,
        world: &dyn ScheduledTickAccess,
        pos: BlockPos,
        direction: Direction,
        _neighbor_pos: BlockPos,
        neighbor_state: BlockStateId,
    ) -> BlockStateId {
        schedule_water_tick_if_waterlogged(state, world, pos);
        update_shape(state, direction, neighbor_state)
    }

    fn get_state_for_placement(&self, context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        let state = state_for_placement(context, self.block)?;
        let connected_pos = context.place_pos().relative(connected_direction(state));
        Some(least_oxidized_chest_of_connected_blocks(
            state,
            context.world.get_block_state(connected_pos),
        ))
    }

    fn affect_neighbors_after_removal(
        &self,
        state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        _moved: bool,
    ) {
        world.update_neighbor_for_output_signal(pos, state.get_block());
    }

    fn use_without_item(
        &self,
        state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        player: &Player,
        _hit_result: &BlockHitResult,
        _inv: &mut InventoryAccess,
    ) -> InteractionResult {
        use_without_item(state, world, pos, player)
    }

    fn chest_sounds(&self) -> Option<(SoundEventRef, SoundEventRef)> {
        Some((self.open_sound, self.close_sound))
    }

    fn trigger_event(
        &self,
        _state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        a: i32,
        b: i32,
    ) -> bool {
        world
            .get_block_entity(pos)
            .is_some_and(|entity| entity.trigger_event(a, b))
    }

    fn is_pathfindable(&self, _state: BlockStateId, _kind: PathComputationType) -> bool {
        false
    }

    fn tick(&self, _state: BlockStateId, world: &Arc<World>, pos: BlockPos) {
        if let Some(entity) = world.get_block_entity(pos)
            && let Some(chest) = entity.downcast_ref::<ChestBlockEntity>()
        {
            chest.recheck_open();
        }
    }

    fn new_block_entity(
        &self,
        level: Weak<World>,
        pos: BlockPos,
        state: BlockStateId,
    ) -> BlockEntityCreation {
        BlockEntityCreation::from_registered_factory(BLOCK_ENTITIES.create(
            &vanilla_block_entity_types::CHEST,
            level,
            pos,
            state,
        ))
    }
    fn has_analog_output_signal(&self, _state: BlockStateId) -> bool {
        true
    }

    fn get_analog_output_signal(
        &self,
        state: BlockStateId,
        world: &World,
        pos: BlockPos,
        _direction: Direction,
    ) -> OperationResult<i32> {
        get_comparator_output(state, world, pos)
    }
}

/// Copper chest behaviour
#[block_behavior]
pub struct WeatheringCopperChestBlock {
    block: BlockRef,
    #[json_arg(r#enum = "WeatherState", json = "weather_state")]
    weathering: WeatheringCopper,
    #[json_arg(sound_events)]
    pub(crate) open_sound: SoundEventRef,
    #[json_arg(sound_events)]
    pub(crate) close_sound: SoundEventRef,
}

impl WeatheringCopperChestBlock {
    /// creates a new chest behaviour
    #[must_use]
    pub const fn new(
        block: BlockRef,
        weathering: WeatherState,
        open_sound: SoundEventRef,
        close_sound: SoundEventRef,
    ) -> Self {
        Self {
            block,
            weathering: WeatheringCopper::new(weathering),
            open_sound,
            close_sound,
        }
    }
}

impl BlockBehavior for WeatheringCopperChestBlock {
    fn update_shape(
        &self,
        state: BlockStateId,
        world: &dyn ScheduledTickAccess,
        pos: BlockPos,
        direction: Direction,
        _neighbor_pos: BlockPos,
        neighbor_state: BlockStateId,
    ) -> BlockStateId {
        schedule_water_tick_if_waterlogged(state, world, pos);
        update_shape(state, direction, neighbor_state)
    }

    fn get_state_for_placement(&self, context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        let state = state_for_placement(context, self.block)?;
        let connected_pos = context.place_pos().relative(connected_direction(state));
        Some(least_oxidized_chest_of_connected_blocks(
            state,
            context.world.get_block_state(connected_pos),
        ))
    }

    fn affect_neighbors_after_removal(
        &self,
        state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        _moved: bool,
    ) {
        world.update_neighbor_for_output_signal(pos, state.get_block());
    }

    fn use_without_item(
        &self,
        state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        player: &Player,
        _hit_result: &BlockHitResult,
        _inv: &mut InventoryAccess,
    ) -> InteractionResult {
        use_without_item(state, world, pos, player)
    }

    fn chest_sounds(&self) -> Option<(SoundEventRef, SoundEventRef)> {
        Some((self.open_sound, self.close_sound))
    }

    fn trigger_event(
        &self,
        _state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        a: i32,
        b: i32,
    ) -> bool {
        world
            .get_block_entity(pos)
            .is_some_and(|entity| entity.trigger_event(a, b))
    }

    fn is_pathfindable(&self, _state: BlockStateId, _kind: PathComputationType) -> bool {
        false
    }

    fn random_tick(&self, state: BlockStateId, world: &Arc<World>, pos: BlockPos) {
        // The left half drives weathering for a double chest; the right half follows via `update_shape`.
        if state.get_value(CHEST_TYPE) == ChestType::Right {
            return;
        }
        let Some(entity) = world.get_block_entity(pos) else {
            return;
        };
        let Some(chest) = entity.downcast_ref::<ChestBlockEntity>() else {
            return;
        };
        if chest.has_entities_with_container_open() {
            return;
        }
        self.weathering.change_over_time(state, world, pos);
    }

    fn tick(&self, _state: BlockStateId, world: &Arc<World>, pos: BlockPos) {
        if let Some(entity) = world.get_block_entity(pos)
            && let Some(chest) = entity.downcast_ref::<ChestBlockEntity>()
        {
            chest.recheck_open();
        }
    }

    fn new_block_entity(
        &self,
        level: Weak<World>,
        pos: BlockPos,
        state: BlockStateId,
    ) -> BlockEntityCreation {
        BlockEntityCreation::from_registered_factory(BLOCK_ENTITIES.create(
            &vanilla_block_entity_types::CHEST,
            level,
            pos,
            state,
        ))
    }

    fn has_analog_output_signal(&self, _state: BlockStateId) -> bool {
        true
    }

    fn get_analog_output_signal(
        &self,
        state: BlockStateId,
        world: &World,
        pos: BlockPos,
        _direction: Direction,
    ) -> OperationResult<i32> {
        get_comparator_output(state, world, pos)
    }
}

fn update_shape(
    mut state: BlockStateId,
    direction: Direction,
    neighbor_state: BlockStateId,
) -> BlockStateId {
    let neighbor_type = neighbor_state
        .get_block()
        .has_tag(BlockTag::COPPER_CHESTS)
        .then(|| neighbor_state.try_get_value(CHEST_TYPE))
        .flatten();
    if let Some(neighbor_type) = &neighbor_type
        && direction.is_horizontal()
    {
        if state.get_value(CHEST_TYPE) == ChestType::Single
            && *neighbor_type != ChestType::Single
            && state.get_value(FACING) == neighbor_state.get_value(FACING)
            && connected_direction(neighbor_state) == direction.opposite()
        {
            let opposite_type = match neighbor_type {
                ChestType::Left => ChestType::Right,
                ChestType::Right => ChestType::Left,
                ChestType::Single => ChestType::Single,
            };
            state = state.set_value(CHEST_TYPE, opposite_type);
        }
    } else if connected_direction(state) == direction {
        state = state.set_value(CHEST_TYPE, ChestType::Single);
    }

    if neighbor_type.is_some()
        && state.get_value(CHEST_TYPE) != ChestType::Single
        && connected_direction(state) == direction
    {
        return neighbor_state.with_properties_of(state);
    }
    state
}

fn connected_direction(state: BlockStateId) -> Direction {
    let facing = state.get_value(FACING);
    if state.get_value(CHEST_TYPE) == ChestType::Left {
        facing.rotate_y_clockwise()
    } else {
        facing.rotate_y_counter_clockwise()
    }
}

/// Picks the block both halves of a double chest should use: the less oxidized one,
/// unwaxed unless both halves are waxed. The connected half adopts it in `update_shape`.
fn least_oxidized_chest_of_connected_blocks(
    state: BlockStateId,
    connected_state: BlockStateId,
) -> BlockStateId {
    let block = state.get_block();
    let connected_block = connected_state.get_block();
    if state.get_value(CHEST_TYPE) == ChestType::Single
        || !connected_block.has_tag(BlockTag::COPPER_CHESTS)
    {
        return state;
    }

    let normal = get_normal_from_waxed_variant(block);
    let connected_normal = get_normal_from_waxed_variant(connected_block);
    let unwaxed = normal.unwrap_or(block);
    let connected_unwaxed = connected_normal.unwrap_or(connected_block);
    let (Some(weather_state), Some(connected_weather_state)) = (
        get_weather_state(unwaxed),
        get_weather_state(connected_unwaxed),
    ) else {
        return state;
    };

    let (candidate, connected_candidate) = if normal.is_some() == connected_normal.is_some() {
        (block, connected_block)
    } else {
        (unwaxed, connected_unwaxed)
    };
    let least_oxidized = if weather_state <= connected_weather_state {
        candidate
    } else {
        connected_candidate
    };
    REGISTRY
        .blocks
        .copy_matching_properties(state, least_oxidized)
}

fn candidate_partner_facing(
    world: &dyn LevelReader,
    pos: BlockPos,
    direction: Direction,
) -> Option<Direction> {
    let state = world.get_block_state(pos.relative(direction));
    (state.get_block().has_tag(BlockTag::COPPER_CHESTS)
        && state.get_value(CHEST_TYPE) == ChestType::Single)
        .then(|| state.get_value(FACING))
}

fn state_for_placement(context: &BlockPlaceContext<'_>, block: BlockRef) -> Option<BlockStateId> {
    let pos = context.place_pos();
    let world = context.world.as_ref();
    let mut facing = context.horizontal_direction().opposite();
    let mut chest_type = ChestType::Single;
    let clicked = context.clicked_face();
    let secondary = context.is_secondary_use_active();
    if clicked.get_axis().is_horizontal()
        && secondary
        && let Some(neighbor_facing) = candidate_partner_facing(world, pos, clicked.opposite())
        && neighbor_facing.get_axis() != clicked.get_axis()
    {
        facing = neighbor_facing;
        chest_type = if facing.rotate_y_counter_clockwise() == clicked.opposite() {
            ChestType::Right
        } else {
            ChestType::Left
        };
    }
    if chest_type == ChestType::Single && !secondary {
        if candidate_partner_facing(world, pos, facing.rotate_y_clockwise()) == Some(facing) {
            chest_type = ChestType::Left;
        } else if candidate_partner_facing(world, pos, facing.rotate_y_counter_clockwise())
            == Some(facing)
        {
            chest_type = ChestType::Right;
        }
    }
    Some(
        block
            .default_state()
            .set_value(FACING, facing)
            .set_value(CHEST_TYPE, chest_type)
            .set_value(WATERLOGGED, context.is_water_source()),
    )
}
