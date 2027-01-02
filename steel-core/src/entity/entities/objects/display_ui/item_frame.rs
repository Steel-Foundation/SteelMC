//! Item-frame persistence, interaction, attachment geometry, and map markers.

use std::sync::{Arc, Weak};

use glam::DVec3;

use steel_macros::entity_behavior;
use steel_math::DEGREE_90;
use steel_registry::blocks::block_state_ext::BlockStateExt;
use steel_registry::data_components::vanilla_components::{CUSTOM_NAME, MAP_ID};
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::item_stack::ItemStack;
use steel_registry::vanilla_entity_data::ItemFrameEntityData;
use steel_registry::vanilla_game_rules::ENTITY_DROPS;
use steel_registry::{
    sound_events, vanilla_blocks, vanilla_entities, vanilla_game_events, vanilla_items,
};
use steel_utils::locks::SyncMutex;
use steel_utils::{BlockPos, Direction, WorldAabb, axis::Axis};

use crate::entity::block_attached::{self, BlockAttachment};
use crate::entity::entities::ItemEntity;
use crate::entity::prelude::*;
use crate::entity::{
    Entity, EntityBase, EntityBaseLoad, EntityBaseState, EntityMoveError, HangingEntity, ItemFrame,
    WeakSelf,
};
use crate::world::World;
use crate::{behavior::BLOCK_BEHAVIORS, maps::MapFrame, player::Player};

const FRAME_WALL_OFFSET: f64 = 0.46875;
const FRAME_WIDTH: f64 = 0.75;
const FRAME_THICKNESS: f64 = 0.0625;
const FRAME_DROP_OFFSET: f64 = 0.15_f32 as f64;
/// Keeps drops of frames hanging below a block from spawning inside that block.
const CEILING_FRAME_DROP_Y_OFFSET: f64 = -0.25;

/// Displayed items, including map hit bounds, shared markers, and comparator output.
#[entity_behavior(class = "ItemFrame")]
#[entity_behavior(class = "GlowItemFrame")]
#[derive(Entity)]
#[entity(save = Self::save_item_frame, load = Self::load_item_frame)]
pub struct ItemFrameEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    #[entity(component)]
    attachment: BlockAttachment,
    entity_data: SyncMutex<ItemFrameEntityData>,
    frame_state: SyncMutex<FrameState>,
}

struct FrameState {
    fixed: bool,
    drop_chance: f32,
}

impl Default for FrameState {
    fn default() -> Self {
        Self {
            fixed: false,
            drop_chance: 1.0,
        }
    }
}

impl ItemFrameEntity {
    const NUM_ROTATIONS: i32 = 8;

    /// Creates a fresh item frame from the generic entity factory path.
    #[must_use]
    pub fn new(
        entity_type: EntityTypeRef,
        id: i32,
        position: DVec3,
        world: Weak<World>,
    ) -> Arc<Self> {
        Self::new_attached(
            entity_type,
            id,
            BlockPos::containing(position.x, position.y, position.z),
            Direction::South,
            world,
        )
    }

    /// Creates a fresh item frame attached to `block_pos`.
    #[must_use]
    pub fn new_attached(
        entity_type: EntityTypeRef,
        id: i32,
        block_pos: BlockPos,
        direction: Direction,
        world: Weak<World>,
    ) -> Arc<Self> {
        let mut entity_data = ItemFrameEntityData::new();
        entity_data.hanging_entity.direction.set(direction);
        WeakSelf::build(|this| Self {
            base: EntityBase::new_with_state(
                id,
                EntityBaseState::new_with_bounding_box(
                    Self::frame_center(block_pos, direction),
                    entity_type.dimensions,
                    Self::frame_bounding_box(block_pos, direction, false),
                )
                .with_rotation(Self::rotation_for_direction(direction)),
                world,
                this,
            ),
            entity_type,
            attachment: BlockAttachment::new(block_pos),
            entity_data: SyncMutex::new(entity_data),
            frame_state: SyncMutex::new(FrameState::default()),
        })
    }

    /// Creates an item frame from persistent entity data.
    #[must_use]
    pub fn from_saved(entity_type: EntityTypeRef, load: EntityBaseLoad) -> Arc<Self> {
        let position = load.position;
        WeakSelf::build(|this| {
            let base = EntityBase::from_load(load, entity_type.dimensions, this);
            // A loaded frame can send its initial map before entering entity-ticking range.
            base.mark_velocity_sync();
            Self {
                base,
                entity_type,
                attachment: BlockAttachment::new(BlockPos::containing(
                    position.x, position.y, position.z,
                )),
                entity_data: SyncMutex::new(ItemFrameEntityData::new()),
                frame_state: SyncMutex::new(FrameState::default()),
            }
        })
    }

    /// Sets the framed item, matching vanilla by storing a single item.
    pub fn set_item(&self, item: ItemStack) {
        self.set_item_with_update(item, true);
    }

    /// Sets the framed item and optionally notifies nearby comparators.
    pub(crate) fn set_item_with_update(&self, mut item: ItemStack, update_comparators: bool) {
        if !item.is_empty() {
            item.set_count(1);
        }
        let has_item = !item.is_empty();
        let comparator_update = if update_comparators {
            ComparatorUpdate::Always
        } else {
            ComparatorUpdate::None
        };
        self.set_item_slot(item, has_item, comparator_update);
    }

    /// Single writer for `entity_data.item` so every update keeps the frame's
    /// bounding box and comparator signal in sync.
    fn set_item_slot(
        &self,
        item: ItemStack,
        play_add_sound: bool,
        comparator_update: ComparatorUpdate,
    ) {
        let occupancy_changed = {
            let mut data = self.entity_data.lock();
            let changed = data.item.get().is_empty() != item.is_empty();
            data.item.set(item);
            changed
        };
        self.recalculate_position_or_warn();
        if play_add_sound {
            self.play_sound(
                if self.entity_type == &vanilla_entities::GLOW_ITEM_FRAME {
                    &sound_events::ENTITY_GLOW_ITEM_FRAME_ADD_ITEM
                } else {
                    &sound_events::ENTITY_ITEM_FRAME_ADD_ITEM
                },
                1.0,
                1.0,
            );
        }
        let should_update = match comparator_update {
            ComparatorUpdate::None => false,
            ComparatorUpdate::OnOccupancyChange => occupancy_changed,
            ComparatorUpdate::Always => true,
        };
        if should_update && let Some(world) = self.level() {
            world.update_neighbor_for_output_signal(self.block_pos(), &vanilla_blocks::AIR);
        }
    }

    /// Sets the displayed rotation, preserving Java's signed remainder behavior.
    pub fn set_rotation(&self, rotation: i32) {
        self.entity_data
            .lock()
            .rotation
            .set(rotation % Self::NUM_ROTATIONS);
        if let Some(world) = self.level() {
            world.update_neighbor_for_output_signal(self.block_pos(), &vanilla_blocks::AIR);
        }
    }

    fn remove_framed_map(&self, stack: &ItemStack) {
        let Some(world) = self.level() else { return };
        let Some(id) = stack.get(MAP_ID) else { return };
        let Some(data) = world.get_map_data(*id) else {
            return;
        };
        data.lock().removed_from_frame(&MapFrame {
            pos: self.block_pos(),
            rotation: self.direction().get_2d_data_value() * DEGREE_90 as i32,
            entity_id: self.id(),
        });
    }

    fn frame_item(&self) -> ItemStack {
        let mut stack = ItemStack::new(if self.entity_type == &vanilla_entities::GLOW_ITEM_FRAME {
            &vanilla_items::GLOW_ITEM_FRAME
        } else {
            &vanilla_items::ITEM_FRAME
        });
        if let Some(name) = self.custom_name() {
            stack.set(CUSTOM_NAME, name);
        }
        stack
    }

    fn drop_at_frame_location(&self, item: ItemStack) -> Option<Arc<ItemEntity>> {
        let direction = self.direction();
        let y_offset = if direction == Direction::Down {
            CEILING_FRAME_DROP_Y_OFFSET
        } else {
            0.0
        };
        let direction = direction.offset_vec().as_dvec3();
        self.spawn_at_location_with_offset(
            item,
            DVec3::new(
                direction.x * FRAME_DROP_OFFSET,
                y_offset,
                direction.z * FRAME_DROP_OFFSET,
            ),
        )
    }

    fn drop_contents(&self, caused_by: Option<&dyn Entity>, with_frame: bool) {
        let state = self.frame_state.lock();
        if state.fixed {
            return;
        }
        let chance = state.drop_chance;
        drop(state);
        let Some(world) = self.level() else { return };
        let item = self.item();
        self.set_item(ItemStack::empty());
        if !world.get_game_rule(&ENTITY_DROPS) {
            if caused_by.is_none() {
                self.remove_framed_map(&item);
            }
            return;
        }
        if caused_by
            .and_then(EntityCast::cast::<Player>)
            .is_some_and(Player::has_infinite_materials)
        {
            self.remove_framed_map(&item);
            return;
        }
        if with_frame {
            self.drop_at_frame_location(self.frame_item());
        }
        if !item.is_empty() {
            self.remove_framed_map(&item);
            if rand::random::<f32>() < chance {
                self.drop_at_frame_location(item);
            }
        }
    }

    fn set_direction(&self, direction: Direction) {
        self.entity_data
            .lock()
            .hanging_entity
            .direction
            .set(direction);
        self.base
            .set_rotation(Self::rotation_for_direction(direction));
        self.recalculate_position_or_warn();
    }

    fn try_recalculate_position(&self) -> Result<(), EntityMoveError> {
        let block_pos = self.block_pos();
        let direction = *self.entity_data.lock().hanging_entity.direction.get();
        let position = Self::frame_center(block_pos, direction);
        self.base.try_set_position(position)?;
        self.base.set_bounding_box(Self::frame_bounding_box(
            block_pos,
            direction,
            self.has_framed_map(),
        ));

        Ok(())
    }

    fn recalculate_position_or_warn(&self) {
        if let Err(error) = self.try_recalculate_position() {
            log::warn!(
                "failed to commit item frame {} position recalculation: {error}",
                self.base.id()
            );
        }
    }

    fn has_framed_map(&self) -> bool {
        self.entity_data.lock().item.get().has(MAP_ID)
    }

    fn frame_center(block_pos: BlockPos, direction: Direction) -> DVec3 {
        let off = direction.offset_vec().as_dvec3() * FRAME_WALL_OFFSET;
        block_pos.0.as_dvec3() + DVec3::splat(0.5) - off
    }

    fn rotation_for_direction(direction: Direction) -> (f32, f32) {
        if direction.is_horizontal() {
            (
                f32::from(direction_2d_data_value(direction)) * DEGREE_90,
                0.0,
            )
        } else {
            let pitch = match direction {
                Direction::Up => -DEGREE_90,
                Direction::Down => DEGREE_90,
                Direction::North | Direction::South | Direction::West | Direction::East => 0.0,
            };
            (0.0, pitch)
        }
    }

    fn frame_bounding_box(
        block_pos: BlockPos,
        direction: Direction,
        has_framed_map: bool,
    ) -> WorldAabb {
        let center = Self::frame_center(block_pos, direction);
        let size = if has_framed_map { 1.0 } else { FRAME_WIDTH };
        let x_size = if direction.axis() == Axis::X {
            FRAME_THICKNESS
        } else {
            size
        };
        let y_size = if direction.axis() == Axis::Y {
            FRAME_THICKNESS
        } else {
            size
        };
        let z_size = if direction.axis() == Axis::Z {
            FRAME_THICKNESS
        } else {
            size
        };
        WorldAabb::new(
            center.x - x_size / 2.0,
            center.y - y_size / 2.0,
            center.z - z_size / 2.0,
            center.x + x_size / 2.0,
            center.y + y_size / 2.0,
            center.z + z_size / 2.0,
        )
    }
}

impl HangingEntity for ItemFrameEntity {
    fn direction(&self) -> Direction {
        *self.entity_data.lock().hanging_entity.direction.get()
    }

    fn pop_box(&self) -> WorldAabb {
        Self::frame_bounding_box(self.block_pos(), self.direction(), false)
    }
}

impl ItemFrame for ItemFrameEntity {
    fn item(&self) -> ItemStack {
        self.entity_data.lock().item.get().clone()
    }

    fn replace_map(&self, map: ItemStack) {
        self.set_item_slot(map, false, ComparatorUpdate::OnOccupancyChange);
    }

    fn analog_output(&self) -> i32 {
        let entity_data = self.entity_data.lock();
        if entity_data.item.get().is_empty() {
            0
        } else {
            *entity_data.rotation.get() % Self::NUM_ROTATIONS + 1
        }
    }
}

mod entity_impl;

impl block_attached::BlockAttached for ItemFrameEntity {
    fn survives(&self) -> bool {
        if self.frame_state.lock().fixed {
            return true;
        }
        if self.collides_with_blocks() {
            return false;
        }
        let Some(world) = self.level() else {
            return false;
        };
        let direction = self.direction();
        let state = world.get_block_state(self.block_pos().relative(direction.opposite()));
        (state.is_solid()
            || (direction.get_axis().is_horizontal()
                && BLOCK_BEHAVIORS.get_behavior(state.get_block()).is_diode()))
            && self.can_coexist(true)
    }

    fn drop_item(&self, _world: &World, caused_by: Option<&dyn Entity>) {
        self.play_sound(
            if self.entity_type == &vanilla_entities::GLOW_ITEM_FRAME {
                &sound_events::ENTITY_GLOW_ITEM_FRAME_BREAK
            } else {
                &sound_events::ENTITY_ITEM_FRAME_BREAK
            },
            1.0,
            1.0,
        );
        self.drop_contents(caused_by, true);
        self.game_event_with_source_entity(&vanilla_game_events::BLOCK_CHANGE, caused_by);
    }

    fn recalculate_bounding_box(&self) -> Result<(), EntityMoveError> {
        self.try_recalculate_position()
    }
}

enum ComparatorUpdate {
    None,
    OnOccupancyChange,
    Always,
}

const fn direction_2d_data_value(direction: Direction) -> u8 {
    match direction {
        Direction::South | Direction::Down | Direction::Up => 0,
        Direction::West => 1,
        Direction::North => 2,
        Direction::East => 3,
    }
}

#[cfg(test)]
mod tests;
