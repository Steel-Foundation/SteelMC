//! Copper chest behavior
// TODO: Provide copperblock conversion with connected half and oxidation normalization

use std::sync::Arc;

use steel_macros::block_behavior;
use steel_registry::REGISTRY;
use steel_registry::blocks::BlockRef;
use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::blocks::properties::ChestType;
use steel_registry::sound_event::SoundEventRef;
use steel_registry::vanilla_block_tags::BlockTag;
use steel_utils::{BlockPos, BlockStateId, Direction, Downcast as _};

use super::chest_like::{ChestLikeBlock, TYPE, chest_behavior_methods};
use crate::behavior::blocks::{ChestBlock, WeatherState, WeatheringCopper};
use crate::behavior::waxables::get_normal_from_waxed_variant;
use crate::behavior::weathering::get_weather_state;
use crate::behavior::{BlockBehavior, BlockPlaceContext};
use crate::block_entity::entities::ChestBlockEntity;
use crate::world::{ScheduledTickAccess, World};

/// Waxed copper chest behaviour
#[block_behavior]
pub struct CopperChestBlock {
    block: BlockRef,
    #[expect(unused, reason = "because it still has this state")]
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

impl ChestLikeBlock for CopperChestBlock {
    fn block(&self) -> BlockRef {
        self.block
    }

    fn sounds(&self) -> (SoundEventRef, SoundEventRef) {
        (self.open_sound, self.close_sound)
    }

    fn can_connect_to(&self, state: BlockStateId) -> bool {
        is_connectable_copper_chest(state)
    }
}

impl BlockBehavior for CopperChestBlock {
    chest_behavior_methods!();

    fn update_shape(
        &self,
        state: BlockStateId,
        world: &dyn ScheduledTickAccess,
        pos: BlockPos,
        direction: Direction,
        _neighbor_pos: BlockPos,
        neighbor: BlockStateId,
    ) -> BlockStateId {
        let state = self.default_update_shape(state, world, pos, direction, neighbor);
        match_connected_oxidation(state, direction, neighbor)
    }

    fn get_state_for_placement(&self, context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        let state = self.default_state_for_placement(context);
        let connected_pos = context
            .place_pos()
            .relative(ChestBlock::connected_direction(state));
        Some(least_oxidized_chest_of_connected_blocks(
            state,
            context.world.get_block_state(connected_pos),
        ))
    }
}

/// Unwaxed copper chest behaviour, which oxidizes over time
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

impl ChestLikeBlock for WeatheringCopperChestBlock {
    fn block(&self) -> BlockRef {
        self.block
    }

    fn sounds(&self) -> (SoundEventRef, SoundEventRef) {
        (self.open_sound, self.close_sound)
    }

    fn can_connect_to(&self, state: BlockStateId) -> bool {
        is_connectable_copper_chest(state)
    }
}

impl BlockBehavior for WeatheringCopperChestBlock {
    chest_behavior_methods!();

    fn update_shape(
        &self,
        state: BlockStateId,
        world: &dyn ScheduledTickAccess,
        pos: BlockPos,
        direction: Direction,
        _neighbor_pos: BlockPos,
        neighbor: BlockStateId,
    ) -> BlockStateId {
        let state = self.default_update_shape(state, world, pos, direction, neighbor);
        match_connected_oxidation(state, direction, neighbor)
    }

    fn get_state_for_placement(&self, context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        let state = self.default_state_for_placement(context);
        let connected_pos = context
            .place_pos()
            .relative(ChestBlock::connected_direction(state));
        Some(least_oxidized_chest_of_connected_blocks(
            state,
            context.world.get_block_state(connected_pos),
        ))
    }

    fn random_tick(&self, state: BlockStateId, world: &Arc<World>, pos: BlockPos) {
        // The left half drives weathering for a double chest; the right half follows via `update_shape`.
        if state.get_value(TYPE) == ChestType::Right {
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
}

fn is_connectable_copper_chest(state: BlockStateId) -> bool {
    state.get_block().has_tag(BlockTag::COPPER_CHESTS) && state.try_get_value(TYPE).is_some()
}

/// Makes a connected half adopt its partner's block when that partner changes.
fn match_connected_oxidation(
    state: BlockStateId,
    direction: Direction,
    neighbor: BlockStateId,
) -> BlockStateId {
    if is_connectable_copper_chest(neighbor)
        && state.get_value(TYPE) != ChestType::Single
        && ChestBlock::connected_direction(state) == direction
    {
        return neighbor.with_properties_of(state);
    }
    state
}

fn least_oxidized_chest_of_connected_blocks(
    state: BlockStateId,
    connected_state: BlockStateId,
) -> BlockStateId {
    let block = state.get_block();
    let connected_block = connected_state.get_block();
    if state.get_value(TYPE) == ChestType::Single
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
