use std::sync::{Arc, Weak};

use glam::DVec3;
use smallvec::{SmallVec, smallvec};
use text_components::TextComponent;

use steel_macros::block_behavior;
use steel_protocol::packets::game::SoundSource;
use steel_registry::vanilla_blocks::CHEST;
use steel_registry::{
    blocks::{
        BlockRef,
        block_state_ext::BlockStateExt as _,
        properties::{BlockStateProperties, BoolProperty, ChestType, EnumProperty},
    },
    sound_event::SoundEventRef,
    sound_events, vanilla_block_entity_types, vanilla_custom_stats,
};
use steel_utils::{BlockPos, BlockStateId, Direction, Downcast as _, translations};

use crate::loot::OperationResult;
use crate::{
    behavior::{
        BlockBehavior, BlockHitResult, BlockPlaceContext, InteractionResult, InventoryAccess,
        block::{BlockEntityCreation, schedule_water_tick_if_waterlogged},
    },
    block_entity::{
        BLOCK_ENTITIES, SharedBlockEntity,
        entities::{CHEST_SLOTS, ChestBlockEntity, JukeboxBlockEntity},
    },
    entity::{EntityMethods as _, ai::path::PathComputationType},
    inventory::{
        container::calculate_redstone_signal_from_containers,
        lock::{ContainerLockGuard, ContainerRef},
        menu::kinds::{block_chest, jukebox_chest},
    },
    nameable::Nameable,
    player::Player,
    world::{LevelReader, ScheduledTickAccess, World, is_redstone_conductor},
};
// TODO: Check sitting cats above the chest when combining halves

/// Normal single/double chest behavior. Sitting-cat blocking and piglin anger
/// are explicitly deferred until their entity foundations exist.
#[block_behavior]
pub struct ChestBlock {
    block: BlockRef,
    #[json_arg(sound_events)]
    pub(crate) open_sound: SoundEventRef,
    #[json_arg(sound_events)]
    pub(crate) close_sound: SoundEventRef,
}

/// A chest's inventories in vanilla slot order, retaining their real owners.
pub struct ChestContainer {
    pub(crate) owners: SmallVec<[SharedBlockEntity; 2]>,
    /// Right half first for doubles; each half remains independently lockable.
    pub containers: SmallVec<[ContainerRef; 2]>,
}

const FACING: &EnumProperty<Direction> = &BlockStateProperties::HORIZONTAL_FACING;
const TYPE: &EnumProperty<ChestType> = &BlockStateProperties::CHEST_TYPE;
const WATERLOGGED: &BoolProperty = &BlockStateProperties::WATERLOGGED;

impl ChestBlock {
    /// Creates behavior using extracted chest sounds.
    #[must_use]
    pub const fn new(
        block: BlockRef,
        open_sound: SoundEventRef,
        close_sound: SoundEventRef,
    ) -> Self {
        Self {
            block,
            open_sound,
            close_sound,
        }
    }

    /// Direction from a chest half to its partner.
    #[must_use]
    pub fn connected_direction(state: BlockStateId) -> Direction {
        let facing = state.get_value(FACING);
        if state.get_value(TYPE) == ChestType::Left {
            facing.rotate_y_clockwise()
        } else {
            facing.rotate_y_counter_clockwise()
        }
    }

    fn is_blocked(world: &dyn LevelReader, pos: BlockPos) -> bool {
        let above = pos.above();
        is_redstone_conductor(world, world.get_block_state(above), above)
    }

    /// Combines compatible halves; automation can request ignoring lid obstruction.
    #[must_use]
    pub fn get_container(
        state: BlockStateId,
        world: &dyn LevelReader,
        pos: BlockPos,
        ignore_blocked: bool,
    ) -> Option<ChestContainer> {
        let first = world.get_block_entity(pos)?;
        if first.get_type() != &vanilla_block_entity_types::CHEST
            || (!ignore_blocked && Self::is_blocked(world, pos))
        {
            return None;
        }
        let chest_type = state.get_value(TYPE);
        let mut owners: SmallVec<[SharedBlockEntity; 2]> = smallvec![first];
        if chest_type != ChestType::Single {
            let neighbor_pos = pos.relative(Self::connected_direction(state));
            let neighbor = world.get_block_state(neighbor_pos);
            if neighbor.get_block() == state.get_block()
                && neighbor.get_value(TYPE) != ChestType::Single
                && neighbor.get_value(TYPE) != chest_type
                && neighbor.get_value(FACING) == state.get_value(FACING)
            {
                if !ignore_blocked && Self::is_blocked(world, neighbor_pos) {
                    return None;
                }
                if let Some(other) = world.get_block_entity(neighbor_pos)
                    && other.get_type() == &vanilla_block_entity_types::CHEST
                {
                    if chest_type == ChestType::Right {
                        owners.push(other);
                    } else {
                        owners.insert(0, other);
                    }
                }
            }
        }
        let containers = owners
            .iter()
            .map(|owner| owner.container_ref())
            .collect::<Option<_>>()?;
        Some(ChestContainer { owners, containers })
    }

    fn display_name(chest: &ChestContainer) -> TextComponent {
        for owner in &chest.owners {
            if let Some(name) = owner.as_nameable().and_then(Nameable::custom_name) {
                return name;
            }
        }
        if chest.owners.len() == 2 {
            translations::CONTAINER_CHEST_DOUBLE.msg().component()
        } else {
            translations::CONTAINER_CHEST.msg().component()
        }
    }

    fn candidate_partner_facing(
        world: &dyn LevelReader,
        pos: BlockPos,
        direction: Direction,
    ) -> Option<Direction> {
        let state = world.get_block_state(pos.relative(direction));
        (state.get_block() == &CHEST && state.get_value(TYPE) == ChestType::Single)
            .then(|| state.get_value(FACING))
    }
}

impl BlockBehavior for ChestBlock {
    fn update_shape(
        &self,
        state: BlockStateId,
        world: &dyn ScheduledTickAccess,
        pos: BlockPos,
        direction: Direction,
        _neighbor_pos: BlockPos,
        neighbor: BlockStateId,
    ) -> BlockStateId {
        schedule_water_tick_if_waterlogged(state, world, pos);
        if neighbor.get_block() == self.block && direction.get_axis().is_horizontal() {
            let neighbor_type = neighbor.get_value(TYPE);
            if state.get_value(TYPE) == ChestType::Single
                && neighbor_type != ChestType::Single
                && state.get_value(FACING) == neighbor.get_value(FACING)
                && Self::connected_direction(neighbor) == direction.opposite()
            {
                return state.set_value(
                    TYPE,
                    if neighbor_type == ChestType::Left {
                        ChestType::Right
                    } else {
                        ChestType::Left
                    },
                );
            }
        } else if Self::connected_direction(state) == direction {
            return state.set_value(TYPE, ChestType::Single);
        }
        state
    }

    fn get_state_for_placement(&self, context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        let pos = context.place_pos();
        let world = context.world.as_ref();
        let mut facing = context.horizontal_direction().opposite();
        let mut chest_type = ChestType::Single;
        let clicked = context.clicked_face();
        let secondary = context.is_secondary_use_active();
        if clicked.get_axis().is_horizontal()
            && secondary
            && let Some(neighbor_facing) =
                Self::candidate_partner_facing(world, pos, clicked.opposite())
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
            if Self::candidate_partner_facing(world, pos, facing.rotate_y_clockwise())
                == Some(facing)
            {
                chest_type = ChestType::Left;
            } else if Self::candidate_partner_facing(
                world,
                pos,
                facing.rotate_y_counter_clockwise(),
            ) == Some(facing)
            {
                chest_type = ChestType::Right;
            }
        }
        Some(
            self.block
                .default_state()
                .set_value(FACING, facing)
                .set_value(TYPE, chest_type)
                .set_value(WATERLOGGED, context.is_water_source()),
        )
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
        _hit: &BlockHitResult,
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

/// Opens the single or double chest menu at `pos` for `player`, shared by all chest blocks.
///
/// A locked chest shows the locked message and sound instead. Always returns
/// [`InteractionResult::Success`], even when the chest is blocked or locked.
pub(crate) fn use_without_item(
    state: BlockStateId,
    world: &Arc<World>,
    pos: BlockPos,
    player: &Player,
) -> InteractionResult {
    let Some(chest) = ChestBlock::get_container(state, world.as_ref(), pos, false) else {
        return InteractionResult::Success;
    };
    let title = ChestBlock::display_name(&chest);
    player.award_custom_stat(&vanilla_custom_stats::OPEN_CHEST);
    if !chest.owners.iter().all(|owner| {
        owner
            .downcast_ref::<ChestBlockEntity>()
            .is_some_and(|chest| chest.can_open(player))
    }) {
        if !player.is_spectator() {
            player.send_overlay_message(
                &translations::CONTAINER_IS_LOCKED
                    .message([title])
                    .component(),
            );
            let mut center = pos.get_center();
            if chest.owners.len() == 2 {
                center += DVec3::from(ChestBlock::connected_direction(state).offset_vec()) * 0.5;
            }
            world.play_sound_at(
                &sound_events::BLOCK_CHEST_LOCKED,
                SoundSource::Blocks,
                center,
                1.0,
                1.0,
                None,
            );
        }
        return InteractionResult::Success;
    }
    let inventory = Arc::clone(&player.inventory);
    let open_world = Arc::clone(world);
    player.open_loot_container_menu(
        chest.owners.iter().map(Arc::clone).collect(),
        move |player| {
            let current_state = open_world.get_block_state(pos);
            if current_state != state
                || ChestBlock::get_container(current_state, &open_world, pos, false).is_none()
                || !chest.owners.iter().all(|owner| {
                    owner
                        .downcast_ref::<ChestBlockEntity>()
                        .is_some_and(|chest| chest.can_open(player))
                })
            {
                return;
            }
            player.open_menu(title, move |context| {
                if chest.owners.len() == 1
                    && let Some(jukebox) = open_world.get_block_entity(pos.below())
                    && jukebox.is::<JukeboxBlockEntity>()
                {
                    return jukebox_chest(
                        inventory,
                        context.container_id,
                        chest.owners,
                        chest.containers,
                        jukebox,
                    );
                }

                block_chest(
                    inventory,
                    context.container_id,
                    chest.owners,
                    chest.containers,
                    CHEST_SLOTS,
                )
            });
        },
    );
    InteractionResult::Success
}

/// Returns the comparator signal for the chest at `pos`, counting both halves of a double chest.
///
/// Returns `0` when the chest is blocked or has no container.
///
/// # Errors
///
/// Returns a loot preparation error if generating a container's pending loot fails.
pub fn get_comparator_output(
    state: BlockStateId,
    world: &World,
    pos: BlockPos,
) -> OperationResult<i32> {
    let Some(chest) = ChestBlock::get_container(state, world, pos, false) else {
        return Ok(0);
    };
    let guard = ContainerLockGuard::lock_all(&chest.containers)?;
    Ok(calculate_redstone_signal_from_containers(
        chest
            .containers
            .iter()
            .filter_map(|container| guard.get(container.container_id())),
    ))
}

#[cfg(test)]
mod tests;
