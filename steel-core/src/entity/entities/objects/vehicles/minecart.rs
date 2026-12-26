//! Vanilla `Minecart`: the rideable minecart.

use steel_macros::entity_behavior;
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::item_stack::ItemStack;
use steel_registry::items::ItemRef;
use steel_registry::vanilla_entity_data::MinecartEntityData;
use steel_registry::vanilla_items;
use steel_utils::BlockPos;
use steel_utils::locks::SyncMutex;

use super::abstract_minecart::{self, AbstractMinecartBase, AbstractMinecartProps};
use super::vehicle_entity::{HURT_DURATION, VehicleEntity};
use crate::behavior::InteractionResult;
use crate::entity::EntityTable;
use crate::entity::entities::objects::vehicles::abstract_minecart::AbstractMinecartTable;
use crate::entity::prelude::*;
use crate::entity::{EntityBase, EntityProps};
use crate::player::Player;
use crate::world::World;

/// The damage an activator rail deals, enough to rock the cart without
/// breaking it.
const ACTIVATOR_RAIL_DAMAGE: f32 = 50.0;

/// A rideable minecart.
#[entity_behavior(class = "Minecart")]
#[derive(Entity)]
pub struct MinecartEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    entity_data: SyncMutex<MinecartEntityData>,
    #[entity(component)]
    minecart: AbstractMinecartBase,
}

impl FromEntityBase for MinecartEntity {
    fn from_base(base: EntityBase, entity_type: EntityTypeRef) -> Self {
        Self {
            base,
            entity_type,
            entity_data: SyncMutex::new(MinecartEntityData::new()),
            minecart: AbstractMinecartBase::new(),
        }
    }
}

impl VehicleEntity for MinecartEntity {
    fn drop_item(&self) -> ItemRef {
        &vanilla_items::MINECART
    }
}

impl EntityTable for MinecartEntity {
    type Layer = AbstractMinecartLayer;
    const ENTITY: EntityProps<Self> = EntityProps {
        // `Minecart.interact` replaces `Entity`'s.
        interact: |minecart, player, _, _| minecart.interact_minecart(player),
        get_pick_result: |_| Some(ItemStack::new(&vanilla_items::MINECART)),
        ..abstract_minecart::entity_props()
    };
}

impl MinecartEntity {
    fn interact_minecart(&self, player: &Player) -> InteractionResult {
        if player.is_secondary_use_active() || self.is_vehicle() {
            return InteractionResult::Pass;
        }
        let Some(world) = self.level() else {
            return InteractionResult::Pass;
        };
        let Some(minecart) = world.get_entity_by_id(self.id()) else {
            return InteractionResult::Pass;
        };
        if player.start_riding(&minecart, false) {
            InteractionResult::SuccessServer
        } else {
            InteractionResult::Consume
        }
    }

    /// A powered activator rail ejects the passengers and rocks the cart.
    fn activate_minecart(&self, _world: &World, _pos: BlockPos, powered: bool) {
        if !powered {
            return;
        }
        if self.is_vehicle() {
            self.eject_passengers();
        }
        let vehicle = self.vehicle_entity();
        if vehicle.hurt_time() == 0 {
            vehicle.set_hurt_dir(-vehicle.hurt_dir());
            vehicle.set_hurt_time(HURT_DURATION);
            vehicle.set_damage(ACTIVATOR_RAIL_DAMAGE);
            self.mark_hurt();
        }
    }
}

impl AbstractMinecartTable for MinecartEntity {
    const MINECART: AbstractMinecartProps<Self> = AbstractMinecartProps {
        is_rideable: |_| true,
        activate_minecart: Self::activate_minecart,
        ..AbstractMinecartProps::new()
    };
}

#[cfg(test)]
#[path = "tests/minecart.rs"]
mod tests;
