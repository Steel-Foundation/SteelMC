//! Vanilla `MinecartFurnace`: a fuel-powered minecart.

use glam::DVec3;
use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;

use steel_macros::entity_behavior;
use steel_math::vector;
use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::blocks::properties::{BlockStateProperties, Direction};
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::item_stack::ItemStack;
use steel_registry::items::ItemRef;
use steel_registry::vanilla_entity_data::FurnaceMinecartEntityData;
use steel_registry::vanilla_item_tags::ItemTag;
use steel_registry::{REGISTRY, TaggedRegistryExt as _, vanilla_blocks, vanilla_items};
use steel_utils::BlockStateId;
use steel_utils::locks::SyncMutex;
use steel_utils::nbt::NbtValueInput as _;
use steel_utils::types::InteractionHand;

use super::abstract_minecart::{
    self, AbstractMinecartBase, AbstractMinecartProps, AbstractMinecartTable,
};
use super::vehicle_entity::VehicleEntity;
use crate::behavior::InteractionResult;
use crate::entity::prelude::*;
use crate::entity::{EntityBase, EntityProps, EntityTable};
use crate::player::Player;
use crate::world::World;

const FUEL_TICKS_PER_ITEM: i32 = 3600;
const MAX_FUEL_TICKS: i32 = 32000;
const DEFAULT_FUEL: i16 = 0;
const WATER_MAX_SPEED_MULTIPLIER: f64 = 0.75;
const LAND_MAX_SPEED_MULTIPLIER: f64 = 0.5;
const PUSH_LENGTH_EPSILON_SQR: f64 = 1.0e-7;
const HORIZONTAL_PUSH_EPSILON_SQR: f64 = 1.0e-4;
const HORIZONTAL_MOVEMENT_EPSILON_SQR: f64 = 0.001;
const POWERED_DRAG: f64 = 0.8;
const UNPOWERED_DRAG: f64 = 0.98;
const POWERED_WATER_SCALE: f64 = 0.1;

struct FurnaceMinecartState {
    fuel: i32,
    push: DVec3,
}

impl FurnaceMinecartState {
    const fn new() -> Self {
        Self {
            fuel: 0,
            push: DVec3::ZERO,
        }
    }
}

/// A minecart powered by coal or charcoal fuel.
// TODO: implement getPickResult.
#[entity_behavior(class = "MinecartFurnace")]
#[derive(Entity)]
#[entity(save = Self::save_furnace, load = Self::load_furnace)]
pub struct FurnaceMinecartEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    entity_data: SyncMutex<FurnaceMinecartEntityData>,
    #[entity(component)]
    minecart: AbstractMinecartBase,
    state: SyncMutex<FurnaceMinecartState>,
}

impl FromEntityBase for FurnaceMinecartEntity {
    fn from_base(base: EntityBase, entity_type: EntityTypeRef) -> Self {
        Self {
            base,
            entity_type,
            entity_data: SyncMutex::new(FurnaceMinecartEntityData::new()),
            minecart: AbstractMinecartBase::new(),
            state: SyncMutex::new(FurnaceMinecartState::new()),
        }
    }
}

impl VehicleEntity for FurnaceMinecartEntity {
    fn drop_item(&self) -> ItemRef {
        &vanilla_items::FURNACE_MINECART
    }
}

impl FurnaceMinecartEntity {
    /// Whether this furnace minecart currently has fuel.
    #[must_use]
    pub fn has_fuel(&self) -> bool {
        *self.entity_data.lock().minecart_furnace.id_fuel.get()
    }

    fn set_has_fuel(&self, has_fuel: bool) {
        self.entity_data
            .lock()
            .minecart_furnace
            .id_fuel
            .set(has_fuel);
    }

    /// Returns the remaining burn time in ticks.
    #[must_use]
    pub fn fuel(&self) -> i32 {
        self.state.lock().fuel
    }

    /// Returns the current horizontal push vector.
    #[must_use]
    pub fn push(&self) -> DVec3 {
        self.state.lock().push
    }

    /// Adds one item's worth of fuel if `item_stack` is valid fuel and fits in the tank.
    pub fn add_fuel(&self, interacting_pos: DVec3, item_stack: &ItemStack) -> bool {
        if !REGISTRY
            .items
            .is_in_tag(item_stack.item(), ItemTag::FURNACE_MINECART_FUEL)
        {
            return false;
        }
        let mut state = self.state.lock();
        if state.fuel + FUEL_TICKS_PER_ITEM > MAX_FUEL_TICKS {
            return false;
        }
        state.fuel += FUEL_TICKS_PER_ITEM;
        if state.fuel > 0 {
            let delta = self.position() - interacting_pos;
            state.push = DVec3::new(delta.x, 0.0, delta.z);
        }
        true
    }

    fn entity_tick(&self) {
        abstract_minecart::tick(self);
        let has_fuel = {
            let mut state = self.state.lock();
            if state.fuel > 0 {
                state.fuel -= 1;
            }
            if state.fuel <= 0 {
                state.push = DVec3::ZERO;
            }
            state.fuel > 0
        };
        self.set_has_fuel(has_fuel);
        // VANILLA CLIENT-LOCAL: `ParticleTypes.LARGE_SMOKE` is emitted on clients while fueled.
    }

    fn entity_interact(&self, player: &Player, hand: InteractionHand) -> InteractionResult {
        let has_infinite_materials = player.living().has_infinite_materials();
        let mut inventory = player.inventory.lock();
        let item_stack = inventory.get_item_in_hand(hand).clone();
        if self.add_fuel(player.position(), &item_stack) {
            inventory
                .get_item_in_hand_mut(hand)
                .consume_one(has_infinite_materials);
        }
        InteractionResult::Success
    }

    fn minecart_max_speed(&self, world: &World) -> f64 {
        let base_speed = abstract_minecart::max_speed(self, world);
        if self.is_in_water() {
            base_speed * WATER_MAX_SPEED_MULTIPLIER
        } else {
            base_speed * LAND_MAX_SPEED_MULTIPLIER
        }
    }

    fn minecart_apply_natural_slowdown(&self, movement: DVec3) -> DVec3 {
        let new_movement = {
            let mut state = self.state.lock();
            if state.push.length_squared() > PUSH_LENGTH_EPSILON_SQR {
                state.push = calculate_new_push_along(state.push, movement);
                let mut next = movement * DVec3::new(POWERED_DRAG, 0.0, POWERED_DRAG) + state.push;
                if self.is_in_water() {
                    next *= POWERED_WATER_SCALE;
                }
                next
            } else {
                movement * DVec3::new(UNPOWERED_DRAG, 0.0, UNPOWERED_DRAG)
            }
        };
        abstract_minecart::apply_natural_slowdown(self, new_movement)
    }

    fn default_display_block_state(&self) -> BlockStateId {
        vanilla_blocks::FURNACE
            .default_state()
            .set_value(&BlockStateProperties::HORIZONTAL_FACING, Direction::North)
            .set_value(&BlockStateProperties::LIT, self.has_fuel())
    }

    fn save_furnace(&self, nbt: &mut NbtCompound) {
        let state = self.state.lock();
        nbt.insert("PushX", state.push.x);
        nbt.insert("PushZ", state.push.z);
        #[expect(
            clippy::cast_possible_truncation,
            reason = "vanilla writes Fuel with `(short)this.fuel`"
        )]
        let fuel = state.fuel as i16;
        nbt.insert("Fuel", fuel);
    }

    fn load_furnace(&self, nbt: BorrowedNbtCompoundView<'_, '_>) {
        let push_x = nbt.double_value("PushX").unwrap_or(0.0);
        let push_z = nbt.double_value("PushZ").unwrap_or(0.0);
        let fuel = nbt.short_value("Fuel").unwrap_or(DEFAULT_FUEL);
        let mut state = self.state.lock();
        state.push = DVec3::new(push_x, 0.0, push_z);
        state.fuel = i32::from(fuel);
    }
}

fn calculate_new_push_along(push: DVec3, movement: DVec3) -> DVec3 {
    let push_horiz_sqr = push.x * push.x + push.z * push.z;
    let move_horiz_sqr = movement.x * movement.x + movement.z * movement.z;
    if push_horiz_sqr > HORIZONTAL_PUSH_EPSILON_SQR
        && move_horiz_sqr > HORIZONTAL_MOVEMENT_EPSILON_SQR
    {
        let onto_len_sqr = movement.length_squared();
        let projected = if onto_len_sqr == 0.0 {
            movement
        } else {
            movement * push.dot(movement) * (1.0 / onto_len_sqr)
        };
        vector::normalize(projected) * push.length()
    } else {
        push
    }
}

impl EntityTable for FurnaceMinecartEntity {
    type Layer = AbstractMinecartLayer;
    const ENTITY: EntityProps<Self> = EntityProps {
        tick: Self::entity_tick,
        interact: |cart, player, hand, _| cart.entity_interact(player, hand),
        ..abstract_minecart::entity_props()
    };
}

impl AbstractMinecartTable for FurnaceMinecartEntity {
    const MINECART: AbstractMinecartProps<Self> = AbstractMinecartProps {
        is_furnace: |_| true,
        default_display_block_state: Self::default_display_block_state,
        max_speed: Self::minecart_max_speed,
        apply_natural_slowdown: Self::minecart_apply_natural_slowdown,
        ..AbstractMinecartProps::new()
    };
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use glam::DVec3;
    use simdnbt::owned::NbtCompound;

    use steel_registry::item_stack::ItemStack;
    use steel_registry::{init_vanilla_registry, vanilla_entities, vanilla_items};
    use steel_utils::ChunkPos;

    use super::*;
    use crate::entity::entities::objects::vehicles::abstract_minecart::Parts as _;
    use crate::entity::next_entity_id;
    use crate::test_support::{fresh_test_world, insert_ready_full_chunk, load_additional};

    #[test]
    fn adding_coal_fuels_cart_and_sets_horizontal_push_away_from_player() {
        init_vanilla_registry();
        let fixture = fresh_test_world("furnace_minecart_fuel");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));

        let cart = FurnaceMinecartEntity::new(
            &vanilla_entities::FURNACE_MINECART,
            next_entity_id(),
            DVec3::new(8.0, 65.0, 8.0),
            Arc::downgrade(world),
        );

        assert!(!cart.add_fuel(
            DVec3::new(6.0, 65.0, 8.0),
            &ItemStack::new(&vanilla_items::STICK)
        ));
        assert!(cart.add_fuel(
            DVec3::new(6.0, 64.0, 8.0),
            &ItemStack::new(&vanilla_items::COAL)
        ));
        assert_eq!(cart.fuel(), FUEL_TICKS_PER_ITEM);
        assert_eq!(cart.push(), DVec3::new(2.0, 0.0, 0.0));

        cart.tick();
        assert_eq!(cart.fuel(), FUEL_TICKS_PER_ITEM - 1);
        assert!(cart.has_fuel());
        assert!(
            cart.abstract_minecart()
                .default_display_block_state()
                .get_value(&BlockStateProperties::LIT)
        );
    }

    #[test]
    fn fuel_and_push_persist_through_nbt() {
        init_vanilla_registry();
        let fixture = fresh_test_world("furnace_minecart_nbt");
        let cart = FurnaceMinecartEntity::new(
            &vanilla_entities::FURNACE_MINECART,
            next_entity_id(),
            DVec3::new(8.0, 65.0, 8.0),
            Arc::downgrade(&fixture.world),
        );
        assert!(cart.add_fuel(
            DVec3::new(5.0, 65.0, 10.0),
            &ItemStack::new(&vanilla_items::CHARCOAL),
        ));

        let mut saved = NbtCompound::new();
        cart.save_additional(&mut saved);

        let loaded = FurnaceMinecartEntity::new(
            &vanilla_entities::FURNACE_MINECART,
            next_entity_id(),
            DVec3::ZERO,
            Arc::downgrade(&fixture.world),
        );
        load_additional(&*loaded, &saved);

        assert_eq!(loaded.fuel(), FUEL_TICKS_PER_ITEM);
        assert_eq!(loaded.push(), DVec3::new(3.0, 0.0, -2.0));
    }
}
