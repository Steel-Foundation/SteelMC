//! Water, lava, rain, bubble columns, swimming and air supply.

use steel_registry::vanilla_fluid_tags::FluidTag;

use super::*;
use crate::entity::Living;

const SPLASH_HORIZONTAL_SPEED_WEIGHT: f64 = 0.2_f32 as f64;
const SPLASH_VOLUME_SCALE: f32 = 0.2;
const RIDDEN_SPLASH_VOLUME_SCALE: f32 = 0.9;
const HIGH_SPEED_SPLASH_THRESHOLD: f32 = 0.25;
const SPLASH_PITCH_VARIATION: f32 = 0.4;
const FLUID_JUMP_THRESHOLD: f64 = 0.4;

/// Water, lava, rain, bubble columns, swimming and air supply.
///
/// Implemented for every [`Entity`]; entity types change behavior through
/// [`EntityProps`], never by implementing this trait.
pub trait EntityFluids: Entity {
    /// Sets the vanilla swimming shared flag.
    fn set_shared_swimming(&self, swimming: bool) {
        if let Some(synced_data) = self.synced_data() {
            synced_data.set_swimming(swimming);
        }
    }

    /// Fluid depth above which the entity swims upward to jump.
    fn fluid_jump_threshold(&self) -> f64 {
        if self.eye_height() < FLUID_JUMP_THRESHOLD {
            0.0
        } else {
            FLUID_JUMP_THRESHOLD
        }
    }

    /// Returns true if this entity is currently touching water.
    fn is_in_water(&self) -> bool {
        self.fluid_contact().water_height() > 0.0
    }

    /// Returns true if rain falls at this entity's feet or at the top of its bounding box.
    fn is_in_rain(&self) -> bool {
        let Some(world) = self.level() else {
            return false;
        };

        let pos = self.block_position();
        world.is_raining_at(pos)
            || world.is_raining_at(BlockPos::new(
                pos.x(),
                self.bounding_box().max_y().floor() as i32,
                pos.z(),
            ))
    }

    /// Returns true if this entity is touching water or standing in rain.
    fn is_in_water_or_rain(&self) -> bool {
        self.is_in_water() || self.is_in_rain()
    }

    /// Returns true if this entity is currently touching lava.
    fn is_in_lava(&self) -> bool {
        self.fluid_contact().lava_height() > 0.0
    }

    /// Returns true if this entity's eyes are currently inside water.
    fn is_eye_in_water(&self) -> bool {
        self.fluid_contact().eye_in_water()
    }

    /// Returns true if this entity's eyes are currently inside lava.
    fn is_eye_in_lava(&self) -> bool {
        self.fluid_contact().eye_in_lava()
    }

    /// Returns cached fluid contact from the last entity fluid refresh.
    fn fluid_contact(&self) -> EntityFluidContact {
        self.base().fluid_contact()
    }

    /// Refreshes cached fluid contact from this entity's current bounding box.
    fn refresh_fluid_contact(&self) -> EntityFluidContact {
        self.scan_and_store_fluid_contact(false)
    }

    /// Runs vanilla `Entity.updateFluidInteraction`: refreshes cached contact,
    /// emits the water-entry splash on transition, and applies fluid currents.
    ///
    /// Returns whether any fluid touches the entity.
    fn update_fluid_interaction(&self) -> bool {
        let was_touching_water = self.base().was_touching_water();
        let contact = self.scan_and_store_fluid_contact(true);
        if contact.water_height() > 0.0 && !was_touching_water && !self.is_first_tick() {
            self.do_water_splash_effect();
        }
        if let Some(world) = self.level() {
            self.apply_fluid_currents(&world, contact);
        }

        contact.any_fluid()
    }

    /// Scans current fluid contact and stores it on the entity base.
    ///
    /// `is_interaction_update` also scans currents and records whether the entity
    /// was in water, as vanilla's `updateFluidInteraction` does.
    fn scan_and_store_fluid_contact(&self, is_interaction_update: bool) -> EntityFluidContact {
        let Some(world) = self.level() else {
            let contact = EntityFluidContact::default();
            if is_interaction_update {
                self.base().set_fluid_interaction(contact);
            } else {
                self.base().set_fluid_contact(contact);
            }
            return contact;
        };

        let contact = if is_interaction_update {
            EntityFluidContact::scan_with_currents(
                &world,
                self.position(),
                self.eye_y(),
                self.bounding_box(),
                self.is_pushed_by_fluid(),
            )
        } else {
            EntityFluidContact::scan(&world, self.position(), self.eye_y(), self.bounding_box())
        };
        if is_interaction_update {
            self.base().set_fluid_interaction(contact);
        } else {
            self.base().set_fluid_contact(contact);
        }
        contact
    }

    /// Pushes this entity along the currents of the fluids it touches.
    fn apply_fluid_currents(&self, world: &Arc<World>, contact: EntityFluidContact) {
        if !self.is_pushed_by_fluid() {
            return;
        }

        let is_player = self.entity_type() == &vanilla_entities::PLAYER;
        let impulse = contact.current_impulse(is_player, self.velocity(), |fluid| {
            FLUID_BEHAVIORS.get_behavior(fluid).entity_flow_scale(world)
        });
        if impulse.length_squared() > 0.0 {
            self.set_velocity(self.velocity() + impulse);
        }
    }

    /// Returns this entity's current air supply in ticks, synced to clients.
    fn air_supply(&self) -> i32 {
        self.base().air_supply()
    }

    /// Sets this entity's air supply in ticks, syncing the change to clients.
    fn set_air_supply(&self, air_supply: i32) {
        self.base().set_air_supply(air_supply);
        if let Some(synced_data) = self.synced_data() {
            synced_data.set_air_supply(air_supply);
        }
    }

    /// Returns this entity's maximum vanilla air supply.
    fn max_air_supply(&self) -> i32 {
        DEFAULT_MAX_AIR_SUPPLY
    }
}

impl<T: Entity + ?Sized> EntityFluids for T {}

/// `Entity`'s [`EntityProps::is_pushed_by_fluid`].
pub fn is_pushed_by_fluid<E: Entity + ?Sized>(entity: &E) -> bool {
    entity.entity_type().flags.is_pushed_by_fluid
}

/// `Entity`'s [`EntityProps::on_above_bubble_column`].
pub fn on_above_bubble_column<E: Entity + ?Sized>(entity: &E, drag_down: bool, pos: BlockPos) {
    let velocity = entity.velocity();
    let y = if drag_down {
        (velocity.y - BUBBLE_COLUMN_DOWN_ACCELERATION).max(BUBBLE_COLUMN_ABOVE_DOWN_MIN_SPEED)
    } else {
        (velocity.y + BUBBLE_COLUMN_ABOVE_UP_ACCELERATION).min(BUBBLE_COLUMN_ABOVE_UP_MAX_SPEED)
    };
    entity.set_velocity(DVec3::new(velocity.x, y, velocity.z));

    if let Some(world) = entity.level() {
        world.send_bubble_column_particles(pos);
    }
}

/// `Entity`'s [`EntityProps::on_inside_bubble_column`].
pub fn on_inside_bubble_column<E: Entity + ?Sized>(entity: &E, drag_down: bool) {
    let velocity = entity.velocity();
    let y = if drag_down {
        (velocity.y - BUBBLE_COLUMN_DOWN_ACCELERATION).max(BUBBLE_COLUMN_INSIDE_DOWN_MIN_SPEED)
    } else {
        (velocity.y + BUBBLE_COLUMN_INSIDE_UP_ACCELERATION).min(BUBBLE_COLUMN_INSIDE_UP_MAX_SPEED)
    };
    entity.set_velocity(DVec3::new(velocity.x, y, velocity.z));
    entity.reset_fall_distance();
}

/// `Entity`'s [`EntityProps::update_swimming`].
pub fn update_swimming<E: Entity + ?Sized>(entity: &E) {
    let Some(world) = entity.level() else {
        return;
    };

    let contact = entity.fluid_contact();
    let block_fluid = get_fluid_state(&world, entity.block_position());
    let swimming = select_swimming_state(
        entity.is_swimming(),
        SwimmingEnvironment {
            sprinting: entity
                .cast::<Living<'_>>()
                .is_some_and(|living| living.is_sprinting()),
            passenger: entity.is_passenger(),
            in_swimmable_fluid: contact.is_in_fluid(FluidTag::SWIMMABLE),
            eye_in_swimmable_fluid: contact.is_eye_in_fluid(FluidTag::SWIMMABLE),
            block_fluid_is_swimmable: block_fluid.fluid_id.has_tag(FluidTag::SWIMMABLE),
        },
    );
    entity.set_shared_swimming(swimming);
}

/// `Entity`'s [`EntityProps::is_swimming`].
pub fn is_swimming<E: Entity + ?Sized>(entity: &E) -> bool {
    entity
        .synced_data()
        .is_some_and(EntitySyncedData::is_swimming)
}

/// `Entity`'s [`EntityProps::do_water_splash_effect`].
pub fn do_water_splash_effect<E: Entity + ?Sized>(entity: &E) {
    let (movement, volume_modifier) = if let Some(passenger) = entity.controlling_passenger() {
        (passenger.velocity(), RIDDEN_SPLASH_VOLUME_SCALE)
    } else {
        (entity.velocity(), SPLASH_VOLUME_SCALE)
    };

    let speed = ((movement.x * movement.x * SPLASH_HORIZONTAL_SPEED_WEIGHT
        + movement.y * movement.y
        + movement.z * movement.z * SPLASH_HORIZONTAL_SPEED_WEIGHT)
        .sqrt() as f32
        * volume_modifier)
        .min(1.0);

    let pitch = 1.0 + (rand::random::<f32>() - rand::random::<f32>()) * SPLASH_PITCH_VARIATION;
    let sound = if speed < HIGH_SPEED_SPLASH_THRESHOLD {
        entity.swim_splash_sound()
    } else {
        entity.swim_high_speed_splash_sound()
    };
    entity.play_sound(sound, speed, pitch);

    entity.game_event(&vanilla_game_events::SPLASH);
}
