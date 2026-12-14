//! Vanilla `Painting`: a hanging decoration with a selectable variant.

use std::str::FromStr;
use std::sync::{Arc, Weak};

use glam::DVec3;
use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;

use steel_macros::entity_behavior;
use steel_math::DEGREE_90;
use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::data_components::vanilla_components::{CUSTOM_NAME, PAINTING_VARIANT};
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::item_stack::ItemStack;
use steel_registry::painting_variant::PaintingVariantRef;
use steel_registry::vanilla_entity_data::PaintingEntityData;
use steel_registry::vanilla_game_rules::ENTITY_DROPS;
use steel_registry::vanilla_painting_variant_tags::PaintingVariantTag;
use steel_registry::{
    REGISTRY, RegistryEntry as _, RegistryExt as _, RegistryHolder, RegistryReference,
    TaggedRegistryExt as _, sound_events, vanilla_entities, vanilla_items,
    vanilla_painting_variants,
};
use steel_utils::axis::Axis;
use steel_utils::locks::SyncMutex;
use steel_utils::nbt::NbtNumeric as _;
use steel_utils::{BlockPos, Direction, Identifier, WorldAabb};

use crate::behavior::BLOCK_BEHAVIORS;
use crate::entity::block_attached::{self, BlockAttached, BlockAttachment};
use crate::entity::prelude::*;
use crate::entity::{
    Entity, EntityBase, EntityBaseLoad, EntityBaseState, EntityMoveError, EntityProps, EntityTable,
    HangingEntity, WeakSelf, next_entity_id,
};
use crate::player::Player;
use crate::world::World;

const PAINTING_DEPTH: f64 = 0.0625;
const WALL_SHIFT: f64 = 0.46875;
const EVEN_SIZE_OFFSET: f64 = 0.5;
const SUPPORT_BOX_OFFSET: f64 = -0.5;
const SUPPORT_BOX_DEFLATE: f64 = 1.0e-7;
const DROP_OFFSET: f64 = 0.15_f32 as f64;

/// A painting hanging on a horizontal block face.
// TODO: implement getPickResult.
#[entity_behavior(class = "Painting")]
#[derive(Entity)]
#[entity(save = Self::save_painting, load = Self::load_painting)]
pub struct PaintingEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    #[entity(component)]
    attachment: BlockAttachment,
    entity_data: SyncMutex<PaintingEntityData>,
}

impl PaintingEntity {
    /// Creates a fresh painting from the generic entity factory path.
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
            &vanilla_painting_variants::ALBAN,
            world,
        )
    }

    /// Creates a painting attached to `block_pos` facing `direction` with `variant`.
    #[must_use]
    pub fn new_attached(
        entity_type: EntityTypeRef,
        id: i32,
        block_pos: BlockPos,
        direction: Direction,
        variant: PaintingVariantRef,
        world: Weak<World>,
    ) -> Arc<Self> {
        let direction = horizontal_or_south(direction);
        let mut entity_data = PaintingEntityData::new();
        entity_data.hanging_entity.direction.set(direction);
        entity_data
            .painting_variant
            .set(RegistryReference::new(variant));
        let bounds = Self::calculate_bounding_box(block_pos, direction, variant);
        let yaw = Self::yaw_for_direction(direction);
        WeakSelf::build(|this| Self {
            base: EntityBase::new_with_state(
                id,
                EntityBaseState::new_with_bounding_box(
                    bounds.center(),
                    entity_type.dimensions,
                    bounds,
                )
                .with_rotation((yaw, 0.0)),
                world,
                this,
            ),
            entity_type,
            attachment: BlockAttachment::new(block_pos),
            entity_data: SyncMutex::new(entity_data),
        })
    }

    /// Creates a painting from persistent entity data.
    #[must_use]
    pub fn from_saved(entity_type: EntityTypeRef, load: EntityBaseLoad) -> Arc<Self> {
        let position = load.position;
        WeakSelf::build(|this| Self {
            base: EntityBase::from_load(load, entity_type.dimensions, this),
            entity_type,
            attachment: BlockAttachment::new(BlockPos::containing(
                position.x, position.y, position.z,
            )),
            entity_data: SyncMutex::new(PaintingEntityData::new()),
        })
    }

    /// Picks a random largest placeable painting variant that survives at `(block_pos, direction)`.
    #[must_use]
    pub fn create(
        world: &Arc<World>,
        block_pos: BlockPos,
        direction: Direction,
    ) -> Option<Arc<Self>> {
        if !direction.is_horizontal() {
            return None;
        }
        let mut candidates: Vec<PaintingVariantRef> = REGISTRY
            .painting_variants
            .iter_tag(PaintingVariantTag::PLACEABLE)
            .collect();
        if candidates.is_empty() {
            return None;
        }

        let painting = Self::new_attached(
            &vanilla_entities::PAINTING,
            next_entity_id(),
            block_pos,
            direction,
            candidates[0],
            Arc::downgrade(world),
        );
        candidates.retain(|&variant| {
            painting.set_variant(variant);
            painting.survives()
        });
        if candidates.is_empty() {
            return None;
        }

        let largest_area = candidates
            .iter()
            .map(|variant| variant_area(variant))
            .max()
            .unwrap_or(0);
        candidates.retain(|variant| variant_area(variant) >= largest_area);

        let selected = candidates[rand::random_range(0..candidates.len())];
        painting.set_variant(selected);
        painting.set_direction(direction);
        Some(painting)
    }

    /// Returns this painting's variant.
    #[must_use]
    pub fn variant(&self) -> PaintingVariantRef {
        self.entity_data.lock().painting_variant.get().value()
    }

    /// Sets this painting's variant and recalculates its bounding box.
    pub fn set_variant(&self, variant: PaintingVariantRef) {
        self.entity_data
            .lock()
            .painting_variant
            .set(RegistryReference::new(variant));
        self.recalculate_position_or_warn();
    }

    /// Sets this painting's horizontal facing direction and recalculates its bounding box.
    pub fn set_direction(&self, direction: Direction) {
        let direction = horizontal_or_south(direction);
        self.entity_data
            .lock()
            .hanging_entity
            .direction
            .set(direction);
        self.base
            .set_rotation((Self::yaw_for_direction(direction), 0.0));
        self.recalculate_position_or_warn();
    }

    /// Plays the vanilla painting placement sound.
    pub fn play_placement_sound(&self) {
        self.play_sound(&sound_events::ENTITY_PAINTING_PLACE, 1.0, 1.0);
    }

    fn yaw_for_direction(direction: Direction) -> f32 {
        (direction.get_2d_data_value() as f32) * DEGREE_90
    }

    fn calculate_bounding_box(
        pos: BlockPos,
        direction: Direction,
        variant: PaintingVariantRef,
    ) -> WorldAabb {
        let value = variant.value();
        let width = f64::from(value.width);
        let height = f64::from(value.height);
        let attached_to_wall =
            pos.0.as_dvec3() + DVec3::splat(0.5) + direction.offset_vec().as_dvec3() * -WALL_SHIFT;
        let horizontal_offset = offset_for_size(value.width);
        let vertical_offset = offset_for_size(value.height);
        let left = direction.rotate_y_counter_clockwise();
        let center = attached_to_wall
            + left.offset_vec().as_dvec3() * horizontal_offset
            + DVec3::Y * vertical_offset;

        let x_size = if direction.axis() == Axis::X {
            PAINTING_DEPTH
        } else {
            width
        };
        let z_size = if direction.axis() == Axis::Z {
            PAINTING_DEPTH
        } else {
            width
        };
        WorldAabb::new(
            center.x - x_size / 2.0,
            center.y - height / 2.0,
            center.z - z_size / 2.0,
            center.x + x_size / 2.0,
            center.y + height / 2.0,
            center.z + z_size / 2.0,
        )
    }

    fn try_recalculate_position(&self) -> Result<(), EntityMoveError> {
        let block_pos = self.block_pos();
        let (direction, variant) = {
            let data = self.entity_data.lock();
            (
                *data.hanging_entity.direction.get(),
                data.painting_variant.get().value(),
            )
        };
        let bounds = Self::calculate_bounding_box(block_pos, direction, variant);
        self.base.try_set_position(bounds.center())?;
        self.base.set_bounding_box(bounds);
        Ok(())
    }

    fn recalculate_position_or_warn(&self) {
        if let Err(error) = self.try_recalculate_position() {
            log::warn!(
                "failed to commit painting {} position recalculation: {error}",
                self.base.id()
            );
        }
    }

    fn entity_apply_implicit_item_components(&self, item_stack: &ItemStack) {
        if let Some(component) = item_stack.get(PAINTING_VARIANT)
            && let RegistryHolder::Reference(variant) = component.variant()
        {
            self.set_variant(variant);
        }
    }

    fn save_painting(&self, nbt: &mut NbtCompound) {
        let (direction, variant) = {
            let data = self.entity_data.lock();
            (
                *data.hanging_entity.direction.get(),
                data.painting_variant.get().value(),
            )
        };
        #[expect(
            clippy::cast_possible_truncation,
            reason = "horizontal 2D data values are in 0..=3"
        )]
        let facing = direction.get_2d_data_value() as i8;
        nbt.insert("facing", facing);
        nbt.insert("variant", variant.key().to_string());
    }

    fn load_painting(&self, nbt: BorrowedNbtCompoundView<'_, '_>) {
        let direction = nbt
            .get("facing")
            .and_then(|tag| tag.codec_i8())
            .map_or(Direction::South, |value| {
                Direction::from_2d_data_value(i32::from(value))
            });
        self.set_direction(direction);

        if let Some(variant) = nbt
            .string("variant")
            .and_then(|value| Identifier::from_str(value.to_str().as_ref()).ok())
            .and_then(|key| REGISTRY.painting_variants.by_key(&key))
        {
            self.set_variant(variant);
        }
    }
}

const fn horizontal_or_south(direction: Direction) -> Direction {
    if direction.is_horizontal() {
        direction
    } else {
        Direction::South
    }
}

const fn offset_for_size(size: i32) -> f64 {
    if size % 2 == 0 { EVEN_SIZE_OFFSET } else { 0.0 }
}

const fn variant_area(variant: PaintingVariantRef) -> i32 {
    let value = variant.value();
    value.width * value.height
}

impl HangingEntity for PaintingEntity {
    fn direction(&self) -> Direction {
        *self.entity_data.lock().hanging_entity.direction.get()
    }

    fn pop_box(&self) -> WorldAabb {
        self.bounding_box()
    }
}

impl BlockAttached for PaintingEntity {
    fn survives(&self) -> bool {
        if self.has_level_collision() {
            return false;
        }
        let Some(world) = self.level() else {
            return false;
        };
        let direction = self.direction();
        let support_box = self
            .bounding_box()
            .translate(direction.offset_vec().as_dvec3() * SUPPORT_BOX_OFFSET)
            .deflate(SUPPORT_BOX_DEFLATE);

        let min_x = support_box.min_x().floor() as i32;
        let min_y = support_box.min_y().floor() as i32;
        let min_z = support_box.min_z().floor() as i32;
        let max_x = support_box.max_x().floor() as i32;
        let max_y = support_box.max_y().floor() as i32;
        let max_z = support_box.max_z().floor() as i32;

        for x in min_x..=max_x {
            for y in min_y..=max_y {
                for z in min_z..=max_z {
                    let state = world.get_block_state(BlockPos::new(x, y, z));
                    if !state.is_solid()
                        && !BLOCK_BEHAVIORS.get_behavior(state.get_block()).is_diode()
                    {
                        return false;
                    }
                }
            }
        }
        self.can_coexist(false)
    }

    fn drop_item(&self, world: &World, caused_by: Option<&dyn Entity>) {
        if !world.get_game_rule(&ENTITY_DROPS) {
            return;
        }
        self.play_sound(&sound_events::ENTITY_PAINTING_BREAK, 1.0, 1.0);
        if caused_by
            .and_then(EntityCast::cast::<Player>)
            .is_some_and(Player::has_infinite_materials)
        {
            return;
        }
        let mut stack = ItemStack::new(&vanilla_items::PAINTING);
        if let Some(name) = self.custom_name() {
            stack.set(CUSTOM_NAME, name);
        }
        let direction = self.direction().offset_vec().as_dvec3();
        self.spawn_at_location_with_offset(
            stack,
            DVec3::new(direction.x * DROP_OFFSET, 0.0, direction.z * DROP_OFFSET),
        );
    }

    fn recalculate_bounding_box(&self) -> Result<(), EntityMoveError> {
        self.try_recalculate_position()
    }
}

impl EntityTable for PaintingEntity {
    type Layer = BlockAttachedLayer;
    const ENTITY: EntityProps<Self> = EntityProps {
        spawn_data: |painting| painting.direction().get_3d_data_value(),
        apply_implicit_item_components: Self::entity_apply_implicit_item_components,
        ..block_attached::entity_props()
    };
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use simdnbt::owned::NbtCompound;

    use steel_registry::{init_vanilla_registry, vanilla_blocks, vanilla_painting_variants};
    use steel_utils::types::UpdateFlags;
    use steel_utils::{BlockPos, ChunkPos, Direction};

    use super::*;
    use crate::behavior::init_behaviors;
    use crate::test_support::{fresh_test_world, insert_ready_full_chunk, load_additional};

    #[test]
    fn create_picks_1x1_painting_on_single_solid_block_and_fails_without_support() {
        init_vanilla_registry();
        init_behaviors();
        let fixture = fresh_test_world("painting_create");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));

        let pos = BlockPos::new(8, 65, 8);
        assert!(PaintingEntity::create(world, pos, Direction::South).is_none());

        // Solid block behind `pos` (to the north of a south-facing painting).
        world.set_block(
            pos.relative(Direction::North),
            vanilla_blocks::STONE.default_state(),
            UpdateFlags::UPDATE_CLIENTS,
        );

        let painting = PaintingEntity::create(world, pos, Direction::South)
            .expect("single stone block should support a 1x1 painting");
        assert_eq!(painting.variant().value().width, 1);
        assert_eq!(painting.variant().value().height, 1);
        assert!(painting.survives());
        assert_eq!(painting.spawn_data(), Direction::South.get_3d_data_value());
    }

    #[test]
    fn facing_and_variant_persist_through_nbt() {
        init_vanilla_registry();
        init_behaviors();
        let fixture = fresh_test_world("painting_nbt");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));

        let painting = PaintingEntity::new_attached(
            &vanilla_entities::PAINTING,
            next_entity_id(),
            BlockPos::new(8, 65, 8),
            Direction::West,
            &vanilla_painting_variants::CREEBET,
            Arc::downgrade(world),
        );

        let mut saved = NbtCompound::new();
        painting.save_additional(&mut saved);

        let loaded = PaintingEntity::new_attached(
            &vanilla_entities::PAINTING,
            next_entity_id(),
            BlockPos::new(8, 65, 8),
            Direction::South,
            &vanilla_painting_variants::ALBAN,
            Arc::downgrade(world),
        );
        load_additional(&*loaded, &saved);

        assert_eq!(loaded.direction(), Direction::West);
        assert_eq!(
            loaded.variant().key(),
            vanilla_painting_variants::CREEBET.key()
        );
    }
}
