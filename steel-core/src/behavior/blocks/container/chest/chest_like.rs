//! Server behavior shared by normal, trapped, and copper chests.
// TODO: Check sitting cats above the chest when combining halves
// TODO: Anger nearby piglins on interaction
// TODO: Support facing rotation and mirroring for structure transforms

use std::sync::Arc;

use glam::DVec3;
use smallvec::SmallVec;
use text_components::TextComponent;

use steel_protocol::packets::game::SoundSource;
use steel_registry::{
    block_entity_type::BlockEntityTypeRef,
    blocks::{
        BlockRef,
        block_state_ext::BlockStateExt as _,
        properties::{BlockStateProperties, BoolProperty, ChestType, EnumProperty},
    },
    sound_event::SoundEventRef,
    sound_events,
    stat::custom::CustomStatRef,
    vanilla_block_entity_types, vanilla_custom_stats,
};
use steel_utils::{BlockPos, BlockStateId, Direction, Downcast as _, translations};

use crate::{
    behavior::{
        BlockBehavior, BlockPlaceContext, InteractionResult,
        block::schedule_water_tick_if_waterlogged, blocks::ChestBlock,
    },
    block_entity::{
        SharedBlockEntity,
        entities::{CHEST_SLOTS, ChestBlockEntity, JukeboxBlockEntity},
    },
    entity::EntityMethods as _,
    inventory::{
        container::calculate_redstone_signal_from_containers,
        lock::{ContainerLockGuard, ContainerRef},
        menu::kinds::{block_chest, jukebox_chest},
    },
    loot::OperationResult,
    nameable::Nameable,
    player::Player,
    world::{LevelReader, ScheduledTickAccess, World, is_redstone_conductor},
};

pub(super) const FACING: &EnumProperty<Direction> = &BlockStateProperties::HORIZONTAL_FACING;
pub(super) const TYPE: &EnumProperty<ChestType> = &BlockStateProperties::CHEST_TYPE;
const WATERLOGGED: &BoolProperty = &BlockStateProperties::WATERLOGGED;

/// Number of block halves making up a double chest.
pub(crate) const DOUBLE_CHEST_HALVES: usize = 2;

/// A chest's inventories in vanilla slot order, retaining their real owners.
pub(super) struct ChestContainer {
    owners: SmallVec<SharedBlockEntity, DOUBLE_CHEST_HALVES>,
    /// Right half first for doubles; each half remains independently lockable.
    containers: SmallVec<ContainerRef, DOUBLE_CHEST_HALVES>,
}

impl ChestContainer {
    /// Combines compatible halves; automation can request ignoring lid obstruction.
    fn find(
        block_entity_type: BlockEntityTypeRef,
        state: BlockStateId,
        world: &dyn LevelReader,
        pos: BlockPos,
        ignore_blocked: bool,
    ) -> Option<Self> {
        let first = world.get_block_entity(pos)?;
        if first.get_type() != block_entity_type
            || (!ignore_blocked && Self::is_blocked(world, pos))
        {
            return None;
        }
        let chest_type = state.get_value(TYPE);
        let mut owners: SmallVec<SharedBlockEntity, DOUBLE_CHEST_HALVES> = SmallVec::from([first]);
        if chest_type != ChestType::Single {
            let neighbor_pos = pos.relative(ChestBlock::connected_direction(state));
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
                    && other.get_type() == block_entity_type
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
        Some(Self { owners, containers })
    }

    fn is_blocked(world: &dyn LevelReader, pos: BlockPos) -> bool {
        let above = pos.above();
        is_redstone_conductor(world, world.get_block_state(above), above)
    }

    const fn is_double(&self) -> bool {
        self.owners.len() == DOUBLE_CHEST_HALVES
    }

    fn display_name(&self) -> TextComponent {
        for owner in &self.owners {
            if let Some(name) = owner.as_nameable().and_then(Nameable::custom_name) {
                return name;
            }
        }
        if self.is_double() {
            translations::CONTAINER_CHEST_DOUBLE.msg().component()
        } else {
            translations::CONTAINER_CHEST.msg().component()
        }
    }

    /// Whether `player` passes the lock and loot checks of every half.
    fn can_open(&self, player: &Player) -> bool {
        self.owners.iter().all(|owner| {
            owner
                .downcast_ref::<ChestBlockEntity>()
                .is_some_and(|chest| chest.can_open(player))
        })
    }
}

/// Hooks and shared behavior for every block that acts as a single or double chest.
pub(super) trait ChestLikeBlock: BlockBehavior {
    /// The registered block this behavior belongs to.
    fn block(&self) -> BlockRef;

    /// The open and close sounds.
    fn sounds(&self) -> (SoundEventRef, SoundEventRef);

    /// The block entity type owned by each half.
    fn block_entity_type(&self) -> BlockEntityTypeRef {
        &vanilla_block_entity_types::CHEST
    }

    /// Whether this chest may form a double chest with `state`.
    fn can_connect_to(&self, state: BlockStateId) -> bool {
        state.get_block() == self.block()
    }

    /// The statistic awarded for opening this chest.
    fn open_stat(&self) -> CustomStatRef {
        &vanilla_custom_stats::OPEN_CHEST
    }

    /// Facing of the single chest next to `pos` that a new chest could pair with.
    fn candidate_partner_facing(
        &self,
        world: &dyn LevelReader,
        pos: BlockPos,
        direction: Direction,
    ) -> Option<Direction> {
        let state = world.get_block_state(pos.relative(direction));
        (self.can_connect_to(state) && state.get_value(TYPE) == ChestType::Single)
            .then(|| state.get_value(FACING))
    }

    /// Joins or detaches halves when a neighbor changes.
    fn default_update_shape(
        &self,
        state: BlockStateId,
        world: &dyn ScheduledTickAccess,
        pos: BlockPos,
        direction: Direction,
        neighbor: BlockStateId,
    ) -> BlockStateId {
        schedule_water_tick_if_waterlogged(state, world, pos);
        if self.can_connect_to(neighbor) && direction.is_horizontal() {
            let neighbor_type = neighbor.get_value(TYPE);
            if state.get_value(TYPE) == ChestType::Single
                && neighbor_type != ChestType::Single
                && state.get_value(FACING) == neighbor.get_value(FACING)
                && ChestBlock::connected_direction(neighbor) == direction.opposite()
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
        } else if ChestBlock::connected_direction(state) == direction {
            return state.set_value(TYPE, ChestType::Single);
        }
        state
    }

    /// Picks facing and half for a newly placed chest.
    fn default_state_for_placement(&self, context: &BlockPlaceContext<'_>) -> BlockStateId {
        let pos = context.place_pos();
        let world = context.world.as_ref();
        let mut facing = context.horizontal_direction().opposite();
        let mut chest_type = ChestType::Single;
        let clicked = context.clicked_face();
        let secondary = context.is_secondary_use_active();
        if clicked.is_horizontal()
            && secondary
            && let Some(neighbor_facing) =
                self.candidate_partner_facing(world, pos, clicked.opposite())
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
            if self.candidate_partner_facing(world, pos, facing.rotate_y_clockwise())
                == Some(facing)
            {
                chest_type = ChestType::Left;
            } else if self.candidate_partner_facing(world, pos, facing.rotate_y_counter_clockwise())
                == Some(facing)
            {
                chest_type = ChestType::Right;
            }
        }
        self.block()
            .default_state()
            .set_value(FACING, facing)
            .set_value(TYPE, chest_type)
            .set_value(WATERLOGGED, context.is_water_source())
    }

    /// Resolves the single or double container at `pos`.
    fn get_container(
        &self,
        state: BlockStateId,
        world: &dyn LevelReader,
        pos: BlockPos,
        ignore_blocked: bool,
    ) -> Option<ChestContainer> {
        ChestContainer::find(self.block_entity_type(), state, world, pos, ignore_blocked)
    }

    /// Opens the single or double chest menu at `pos` for `player`.
    ///
    /// A locked chest shows the locked message and sound instead. Always returns
    /// [`InteractionResult::Success`], even when the chest is blocked or locked.
    fn open_chest(
        &self,
        state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        player: &Player,
    ) -> InteractionResult {
        let Some(chest) = self.get_container(state, world.as_ref(), pos, false) else {
            return InteractionResult::Success;
        };
        let title = chest.display_name();
        player.award_custom_stat(self.open_stat());
        if !chest.can_open(player) {
            if !player.is_spectator() {
                player.send_overlay_message(
                    &translations::CONTAINER_IS_LOCKED
                        .message([title])
                        .component(),
                );
                let mut center = pos.get_center();
                if chest.is_double() {
                    center +=
                        DVec3::from(ChestBlock::connected_direction(state).offset_vec()) * 0.5;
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
        if !player.unpack_container_loot(&chest.owners) {
            return InteractionResult::Success;
        }
        player.open_menu(title, move |context| {
            if !chest.is_double()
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
        InteractionResult::Success
    }

    /// Returns the comparator signal at `pos`, counting both halves of a double chest.
    ///
    /// Returns `0` when the chest is blocked or has no container.
    ///
    /// # Errors
    ///
    /// Returns a loot preparation error if generating a container's pending loot fails.
    fn comparator_output(
        &self,
        state: BlockStateId,
        world: &World,
        pos: BlockPos,
    ) -> OperationResult<i32> {
        let Some(chest) = self.get_container(state, world, pos, false) else {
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
}

/// Emits the `BlockBehavior` methods that are identical for every [`ChestLikeBlock`].
macro_rules! chest_behavior_methods {
    () => {
        fn affect_neighbors_after_removal(
            &self,
            state: ::steel_utils::BlockStateId,
            world: &::std::sync::Arc<$crate::world::World>,
            pos: ::steel_utils::BlockPos,
            _moved: bool,
        ) {
            use ::steel_registry::blocks::block_state_ext::BlockStateExt as _;

            world.update_neighbor_for_output_signal(pos, state.get_block());
        }

        fn use_without_item(
            &self,
            state: ::steel_utils::BlockStateId,
            world: &::std::sync::Arc<$crate::world::World>,
            pos: ::steel_utils::BlockPos,
            player: &$crate::player::Player,
            _hit: &$crate::behavior::BlockHitResult,
            _inv: &mut $crate::behavior::InventoryAccess,
        ) -> $crate::behavior::InteractionResult {
            self.open_chest(state, world, pos, player)
        }

        fn chest_sounds(
            &self,
        ) -> Option<(
            ::steel_registry::sound_event::SoundEventRef,
            ::steel_registry::sound_event::SoundEventRef,
        )> {
            Some(self.sounds())
        }

        fn trigger_event(
            &self,
            _state: ::steel_utils::BlockStateId,
            world: &::std::sync::Arc<$crate::world::World>,
            pos: ::steel_utils::BlockPos,
            a: i32,
            b: i32,
        ) -> bool {
            world
                .get_block_entity(pos)
                .is_some_and(|entity| entity.trigger_event(a, b))
        }

        fn is_pathfindable(
            &self,
            _state: ::steel_utils::BlockStateId,
            _kind: $crate::entity::ai::path::PathComputationType,
        ) -> bool {
            false
        }

        fn tick(
            &self,
            _state: ::steel_utils::BlockStateId,
            world: &::std::sync::Arc<$crate::world::World>,
            pos: ::steel_utils::BlockPos,
        ) {
            use ::steel_utils::Downcast as _;

            if let Some(entity) = world.get_block_entity(pos)
                && let Some(chest) =
                    entity.downcast_ref::<$crate::block_entity::entities::ChestBlockEntity>()
            {
                chest.recheck_open();
            }
        }

        fn new_block_entity(
            &self,
            level: ::std::sync::Weak<$crate::world::World>,
            pos: ::steel_utils::BlockPos,
            state: ::steel_utils::BlockStateId,
        ) -> $crate::behavior::BlockEntityCreation {
            $crate::behavior::BlockEntityCreation::from_registered_factory(
                $crate::block_entity::BLOCK_ENTITIES.create(
                    self.block_entity_type(),
                    level,
                    pos,
                    state,
                ),
            )
        }

        fn has_analog_output_signal(&self, _state: ::steel_utils::BlockStateId) -> bool {
            true
        }

        fn get_analog_output_signal(
            &self,
            state: ::steel_utils::BlockStateId,
            world: &$crate::world::World,
            pos: ::steel_utils::BlockPos,
            _direction: ::steel_utils::Direction,
        ) -> $crate::loot::OperationResult<i32> {
            self.comparator_output(state, world, pos)
        }
    };
}

pub(super) use chest_behavior_methods;
