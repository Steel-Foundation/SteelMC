//! Falling, jumping, gliding, climbing, impulses and pushing.

use glam::Vec3Swizzles;

use steel_registry::Tag;
use steel_registry::fluid::Fluid;

use super::*;
use crate::entity::block_effects;
use crate::entity::layer::PathfinderLayer;
use crate::player::Player;

impl Living<'_> {
    /// Returns the small or big fall sound based on `damage`.
    #[must_use]
    pub fn fall_damage_sound(&self, damage: i32) -> SoundEventRef {
        let (small, big) = self.fall_sounds();
        if damage > 4 { big } else { small }
    }

    /// Plays the sound of the block this entity is standing in/on after a fall.
    pub fn play_block_fall_sound(&self) {
        let Some(world) = self.level() else {
            return;
        };
        let position = self.position();
        let pos = BlockPos::new(
            position.x.floor() as i32,
            (position.y - f64::from(0.2_f32)).floor() as i32,
            position.z.floor() as i32,
        );
        let state = world.get_block_state(pos);
        if state.is_air() {
            return;
        }

        let sound_type = state.get_block().config.sound_type;
        self.play_sound(
            sound_type.fall_sound,
            sound_type.volume * 0.5,
            sound_type.pitch * 0.75,
        );
    }

    /// Sends the vanilla landing burst when the fall was powerful enough.
    fn send_landing_particles(&self, world: &World, on_state: BlockStateId, pos: BlockPos) {
        if on_state.is_air() {
            return;
        }

        let safe_fall_distance = self
            .attributes()
            .lock()
            .get_value(vanilla_attributes::SAFE_FALL_DISTANCE)
            .unwrap_or(vanilla_attributes::SAFE_FALL_DISTANCE.default_value);
        let Some(count) = landing_particle_count(self.fall_distance(), safe_fall_distance) else {
            return;
        };

        world.send_particles(
            ParticleData::new(
                &vanilla_particle_types::BLOCK,
                BlockParticleOption::new(on_state),
            ),
            landing_particle_position(self.position(), pos),
            count,
            DVec3::ZERO,
            f64::from(0.15_f32),
        );
    }

    /// Gets the gravity value from the attribute system.
    #[must_use]
    pub fn attribute_gravity(&self) -> f64 {
        self.attributes()
            .lock()
            .required_value(vanilla_attributes::GRAVITY)
    }

    /// Returns this entity's gravity, reduced while falling under Slow Falling.
    #[must_use]
    pub fn effective_gravity(&self) -> f64 {
        let gravity = self.gravity();
        if self.velocity().y <= 0.0 && self.has_mob_effect(vanilla_mob_effects::SLOW_FALLING) {
            gravity.min(0.01)
        } else {
            gravity
        }
    }

    /// Checks if the entity is fall flying (using elytra).
    #[must_use]
    pub fn is_fall_flying(&self) -> bool {
        self.living_base().is_fall_flying()
    }

    /// Sets whether this entity is fall flying.
    pub fn set_fall_flying(&self, fall_flying: bool) {
        self.set_shared_fall_flying(fall_flying);
        self.living_base().set_fall_flying(fall_flying);
    }

    /// Returns ticks this entity has been fall-flying.
    #[must_use]
    pub fn fall_flying_ticks(&self) -> i32 {
        self.living_base().fall_flying_ticks()
    }

    /// Returns whether the item in `slot` can be used for vanilla gliding.
    #[must_use]
    pub fn can_glide_using_equipment_slot(&self, slot: EquipmentSlot) -> bool {
        let mut can_glide = false;
        self.with_equipment_slot(slot, &mut |item_stack| {
            can_glide = self.can_glide_using(item_stack, slot);
        });
        can_glide
    }

    /// Damages a random equipped item slot that's currently enabling this
    /// entity to glide, breaking it if durability runs out.
    pub fn damage_random_glider(&self) {
        let mut slots_with_gliders = Vec::new();
        for slot in EquipmentSlot::ALL {
            if self.can_glide_using_equipment_slot(slot) {
                slots_with_gliders.push(slot);
            }
        }

        let slot_count = slots_with_gliders.len();
        if slot_count == 0 {
            return;
        }

        let slot_index = rand::random_range(0..slot_count);
        let slot_to_damage = slots_with_gliders[slot_index];
        let has_infinite_materials = self.has_infinite_materials();
        let mut item_broke = false;
        let mut item_ref = &*vanilla_items::AIR;
        self.with_equipment_slot_mut(slot_to_damage, &mut |item_stack| {
            item_ref = item_stack.item;
            item_broke = item_stack.hurt_and_break(1, has_infinite_materials);
        });
        if item_broke {
            self.on_equipped_item_broken(item_ref, slot_to_damage);
        }
    }

    /// Puts the entity into the fall-flying (elytra gliding) state.
    pub fn start_fall_flying(&self) {
        self.set_fall_flying(true);
    }

    /// Attempts to start fall flying if the entity isn't already gliding, can glide, and isn't in water.
    #[must_use]
    pub fn try_to_start_fall_flying(&self) -> bool {
        if !self.is_fall_flying() && self.can_glide() && !self.is_in_water() {
            self.start_fall_flying();
            return true;
        }

        false
    }

    /// Returns the last climbable block position this living entity touched.
    #[must_use]
    pub fn last_climbable_pos(&self) -> Option<BlockPos> {
        self.living_base().last_climbable_pos()
    }

    /// Records the last climbable block position this living entity touched.
    pub fn set_last_climbable_pos(&self, pos: Option<BlockPos>) {
        self.living_base().set_last_climbable_pos(pos);
    }

    /// Returns whether this entity is currently touching a climbable block;
    /// always false for spectators.
    #[must_use]
    pub fn default_living_on_climbable(&self) -> bool {
        if self.is_spectator() {
            return false;
        }

        let pos = self.block_position();
        let Some(world) = self.level() else {
            return false;
        };
        let state = world.get_block_state(pos);
        let block = state.get_block();

        if self.is_fall_flying() && block.has_tag(BlockTag::CAN_GLIDE_THROUGH) {
            return false;
        }

        let climbable = block.has_tag(BlockTag::CLIMBABLE)
            || block.has_tag(BlockTag::TRAPDOORS)
                && trapdoor_usable_as_ladder_state(state, world.get_block_state(pos.below()));

        if climbable {
            self.set_last_climbable_pos(Some(pos));
        }

        climbable
    }

    /// Returns whether vanilla living travel should skip friction damping.
    #[must_use]
    pub fn should_discard_friction(&self) -> bool {
        self.living_base().should_discard_friction()
    }

    /// Sets whether vanilla living travel should skip friction damping.
    pub fn set_discard_friction(&self, discard_friction: bool) {
        self.living_base().set_discard_friction(discard_friction);
    }

    /// Returns whether this living entity is currently applying jump input.
    #[must_use]
    pub fn is_jumping(&self) -> bool {
        self.living_base().is_jumping()
    }

    /// Sets whether this living entity is currently applying jump input.
    pub fn set_jumping(&self, jumping: bool) {
        self.living_base().set_jumping(jumping);
    }

    /// Returns vanilla living travel input.
    #[must_use]
    pub fn travel_input(&self) -> LivingTravelInput {
        self.living_base().travel_input()
    }

    /// Sets vanilla living travel input.
    pub fn set_travel_input(&self, input: LivingTravelInput) {
        self.living_base().set_travel_input(input);
    }

    /// Applies horizontal damping to the entity's stored travel input for this tick.
    pub fn apply_input(&self) {
        self.living_base().dampen_travel_input();
    }

    /// Returns vanilla jump cooldown ticks.
    #[must_use]
    pub fn no_jump_delay(&self) -> i32 {
        self.living_base().no_jump_delay()
    }

    /// Sets vanilla jump cooldown ticks.
    pub fn set_no_jump_delay(&self, ticks: i32) {
        self.living_base().set_no_jump_delay(ticks);
    }

    /// Decrements vanilla jump cooldown once per living AI step.
    pub fn tick_no_jump_delay(&self) {
        self.living_base().tick_no_jump_delay();
    }

    /// returns the remaining hurt animation ticks
    #[must_use]
    pub fn hurt_time(&self) -> i32 {
        self.living_base().hurt_time()
    }

    /// Zeroes out velocity components too small to matter, using a stricter
    /// horizontal threshold for players than other entities.
    pub fn apply_living_velocity_thresholds(&self) {
        let movement = self.velocity();
        let mut dx = movement.x;
        let mut dy = movement.y;
        let mut dz = movement.z;

        if self.entity_type() == &vanilla_entities::PLAYER {
            if movement.xz().length_squared() < 9.0E-6 {
                dx = 0.0;
                dz = 0.0;
            }
        } else {
            if movement.x.abs() < 0.003 {
                dx = 0.0;
            }
            if movement.z.abs() < 0.003 {
                dz = 0.0;
            }
        }

        if movement.y.abs() < 0.003 {
            dy = 0.0;
        }

        self.set_velocity(DVec3::new(dx, dy, dz));
    }

    /// Returns the jump-height bonus from the Jump Boost effect, scaling with amplifier.
    #[must_use]
    pub fn jump_boost_power(&self) -> f32 {
        self.mob_effect(vanilla_mob_effects::JUMP_BOOST)
            .map_or(0.0, |effect| 0.1 * (effect.amplifier() as f32 + 1.0))
    }

    /// Returns jump velocity from the jump-strength attribute, scaled by
    /// `multiplier`, the standing block's jump factor, and Jump Boost.
    #[must_use]
    pub fn jump_power_with_multiplier(&self, multiplier: f32) -> f32 {
        let jump_strength =
            self.attributes()
                .lock()
                .get_value(vanilla_attributes::JUMP_STRENGTH)
                .unwrap_or(vanilla_attributes::JUMP_STRENGTH.default_value) as f32;
        jump_strength * multiplier * self.block_jump_factor() + self.jump_boost_power()
    }

    /// Returns this entity's jump power at the default multiplier.
    #[must_use]
    pub fn jump_power(&self) -> f32 {
        self.jump_power_with_multiplier(1.0)
    }

    /// Applies downward velocity while submerged and not jumping out of a liquid.
    pub fn go_down_in_water(&self) {
        self.set_velocity(self.velocity() + DVec3::new(0.0, f64::from(-0.04_f32), 0.0));
    }

    /// Applies upward velocity to jump out of the given liquid.
    pub fn jump_in_liquid(&self, _fluid_tag: &Tag<Fluid>) {
        self.set_velocity(self.velocity() + DVec3::new(0.0, f64::from(0.04_f32), 0.0));
    }

    /// Handles jump input each AI step: jumps from the ground when clear of
    /// jump delay, or jumps within water/lava when only partially submerged.
    pub fn handle_living_jump(&self) {
        if !self.is_jumping() || !self.is_affected_by_fluids() {
            self.set_no_jump_delay(0);
            return;
        }

        let fluid_height = if self.is_in_lava() {
            self.fluid_contact().lava_height()
        } else {
            self.fluid_contact().water_height()
        };
        let in_water_and_has_fluid_height = self.is_in_water() && fluid_height > 0.0;
        let fluid_jump_threshold = self.fluid_jump_threshold();
        if !in_water_and_has_fluid_height
            || self.on_ground() && fluid_height <= fluid_jump_threshold
        {
            if !self.is_in_lava() || self.on_ground() && fluid_height <= fluid_jump_threshold {
                if (self.on_ground()
                    || in_water_and_has_fluid_height && fluid_height <= fluid_jump_threshold)
                    && self.no_jump_delay() == 0
                {
                    self.jump_from_ground();
                    self.set_no_jump_delay(10);
                }
            } else {
                self.jump_in_liquid(vanilla_fluid_tags::FluidTag::LAVA);
            }
        } else {
            self.jump_in_liquid(vanilla_fluid_tags::FluidTag::WATER);
        }
    }

    /// Handles movement while this entity is being ridden and steered by a controlling player.
    pub fn travel_ridden(&self, controller: &Player, self_input: DVec3) -> Option<MoveResult> {
        let ridden_input = self.ridden_input(controller, self_input);
        self.tick_ridden(controller, ridden_input);
        if self.can_simulate_movement() {
            self.set_speed(self.ridden_speed(controller));
            return self.travel(ridden_input);
        }

        self.set_velocity(DVec3::ZERO);
        None
    }

    /// Pushes against `entities` in the given order. The caller applies cramming damage first.
    pub fn push_entities_in_order(&self, entities: &[SharedEntity]) {
        EntityPush::push_entities_in_order(self.as_entity(), entities);
    }

    /// Applies vanilla max entity cramming damage from `LivingEntity.pushEntities()`.
    pub fn apply_entity_cramming_damage(&self, world: &World, pushable_entities: &[SharedEntity]) {
        let max_cramming = world.get_game_rule(&MAX_ENTITY_CRAMMING);

        if max_cramming <= 0 || pushable_entities.len() <= (max_cramming - 1) as usize {
            return;
        }

        let random_roll = rand::random_range(0..4);
        let non_passenger_count = pushable_entities
            .iter()
            .filter(|entity| !entity.is_passenger())
            .count();

        if should_apply_entity_cramming_damage(
            max_cramming,
            pushable_entities.len(),
            non_passenger_count,
            random_roll,
        ) {
            self.hurt(
                world,
                &DamageSource::environment(&vanilla_damage_types::CRAMMING),
                6.0,
            );
        }
    }

    /// Checks if the entity is sprinting.
    #[must_use]
    pub fn is_sprinting(&self) -> bool {
        self.living_base().is_sprinting()
    }

    /// Sets whether the entity is sprinting.
    pub fn set_sprinting(&self, sprinting: bool) {
        self.set_shared_sprinting(sprinting);
        self.living_base().set_sprinting(sprinting);
    }

    /// Gets the entity's cached movement speed.
    #[must_use]
    pub fn speed(&self) -> f32 {
        self.living_base().speed()
    }

    /// Sets the entity's cached movement speed.
    pub fn set_speed(&self, speed: f32) {
        self.living_base().set_speed(speed);
    }

    /// Applies vanilla post-impulse movement validation grace.
    pub fn apply_post_impulse_grace_time(&self, ticks: i32) {
        self.living_base().apply_post_impulse_grace_time(ticks);
    }

    /// Sets whether fall damage from the current knockback/impulse impact should be ignored.
    pub fn set_ignore_fall_damage_from_current_impulse(
        &self,
        ignore_fall_damage: bool,
        new_impulse_impact_pos: DVec3,
    ) {
        self.living_base()
            .set_ignore_fall_damage_from_current_impulse(
                ignore_fall_damage,
                new_impulse_impact_pos,
            );
    }

    /// Returns whether fall damage should currently be ignored due to a
    /// recent knockback/impulse impact.
    #[must_use]
    pub fn is_ignoring_fall_damage_from_current_impulse(&self) -> bool {
        self.living_base()
            .is_ignoring_fall_damage_from_current_impulse()
    }

    /// Returns the position of the most recent knockback/impulse impact, if still active.
    #[must_use]
    pub fn current_impulse_impact_pos(&self) -> Option<DVec3> {
        self.living_base().current_impulse_impact_pos()
    }

    /// Attempts to reset the current impulse context.
    pub fn try_reset_current_impulse_context(&self) {
        self.living_base().try_reset_current_impulse_context();
    }

    /// Resets the current impulse context.
    pub fn reset_current_impulse_context(&self) {
        self.living_base().reset_current_impulse_context();
    }

    /// Returns whether movement validation is inside post-impulse grace.
    #[must_use]
    pub fn is_in_post_impulse_grace_time(&self) -> bool {
        self.living_base().is_in_post_impulse_grace_time()
    }

    /// Decrements post-impulse grace once per living-entity tick.
    pub fn tick_post_impulse_grace_time(&self) {
        self.living_base().tick_post_impulse_grace_time();
    }

    /// Teleports to `(x, y, z)` after validating the landing position.
    pub fn random_teleport(
        &self,
        world: &Arc<World>,
        x: f64,
        y: f64,
        z: f64,
        broadcast: bool,
    ) -> bool {
        let never_invalid = |_| false;
        self.random_teleport_with_predicate(world, x, y, z, broadcast, &never_invalid)
    }

    /// Teleports to `(x, y, z)`, rejecting blocks matching `is_invalid_position`.
    pub fn random_teleport_with_predicate(
        &self,
        world: &Arc<World>,
        x: f64,
        y: f64,
        z: f64,
        broadcast: bool,
        is_invalid_position: &dyn Fn(BlockStateId) -> bool,
    ) -> bool {
        let clamped = world
            .world_border_snapshot()
            .clamp_vec3_to_bound(DVec3::new(x, y, z));
        let mut pos = BlockPos::containing(clamped.x, clamped.y, clamped.z);
        if !world.has_full_chunk(ChunkPos::from_block_pos(pos)) {
            return false;
        }

        let mut landing_y = y;
        while pos.y() > world.get_min_y() {
            pos = pos.below();
            let state = world.get_block_state(pos);
            if state
                .get_block()
                .has_tag(BlockTag::ENTITIES_CAN_TELEPORT_TO)
            {
                return self.check_position_and_teleport(
                    world,
                    clamped.x,
                    landing_y,
                    clamped.z,
                    broadcast,
                    is_invalid_position,
                    state,
                );
            }
            landing_y -= 1.0;
        }
        false
    }

    /// Validates and commits a teleport at `(x, y, z)`.
    #[expect(
        clippy::too_many_arguments,
        reason = "the predicate and broadcast flag are kept explicit for callers"
    )]
    pub fn check_position_and_teleport(
        &self,
        world: &Arc<World>,
        x: f64,
        y: f64,
        z: f64,
        broadcast: bool,
        is_invalid_position: &dyn Fn(BlockStateId) -> bool,
        state: BlockStateId,
    ) -> bool {
        if is_invalid_position(state) {
            return false;
        }

        let dimensions = self.base().dimensions();
        let aabb = WorldAabb::entity_box(
            x,
            y,
            z,
            f64::from(dimensions.half_width()),
            f64::from(dimensions.height),
        );
        let collision = WorldCollisionProvider::for_entity(world, self.as_entity());
        if collision.has_entity_collision(&aabb)
            || collision.has_block_collision_with_context(&aabb, BlockCollisionContext::empty())
            || world.contains_any_liquid(aabb)
        {
            return false;
        }

        // The visitor returns false on an invalid block; the helper stops there.
        let has_invalid_position = !block_effects::for_each_block_in_aabb(aabb, |pos| {
            !is_invalid_position(world.get_block_state(pos))
        });
        if has_invalid_position || !self.can_randomly_teleport_to(x, y, z) {
            return false;
        }

        if self.teleport_to(DVec3::new(x, y, z)).is_err() {
            return false;
        }
        if broadcast {
            self.broadcast_entity_event(EntityStatus::Teleport);
        }
        if let Some(pathfinder) = self.cast::<PathfinderLayer>() {
            pathfinder.mob_base().navigation().lock().stop();
        }
        true
    }
}

/// `LivingEntity`'s [`EntityProps::block_speed_factor`].
///
/// `LivingEntity.getBlockSpeedFactor`: Movement Efficiency moves the block
/// factor towards 1.
/// `LivingEntity.getBlockSpeedFactor` around `super`: movement
/// efficiency pulls the block's factor toward 1.
#[must_use]
pub fn block_speed_factor<E: Parts>(entity: &E) -> f32 {
    let living = &entity.living();
    let efficiency = living
        .attributes()
        .lock()
        .required_value(vanilla_attributes::MOVEMENT_EFFICIENCY) as f32;
    let block_factor = entity::block_speed_factor(entity);
    block_factor + efficiency * (1.0 - block_factor)
}

/// `LivingEntity`'s [`EntityProps::cause_fall_damage`].
///
/// Applies fall damage to a living entity, factoring in effects that reduce or negate it.
///
/// `Entity`'s step runs with the effective fall distance.
#[must_use]
pub fn cause_fall_damage<E: Parts>(
    entity: &E,
    fall_distance: f64,
    damage_modifier: f32,
    source: &DamageSource,
) -> bool {
    let living = &entity.living();
    let effective_fall_distance =
        if let Some(impact_pos) = living.living_base().current_impulse_impact_pos() {
            let effective_fall_distance = fall_distance.min(impact_pos.y - living.position().y);
            if effective_fall_distance <= 0.0 {
                living.reset_current_impulse_context();
            } else {
                living.try_reset_current_impulse_context();
            }
            effective_fall_distance
        } else {
            fall_distance
        };

    // Vanilla ignores `super`'s result.
    let _ = entity::cause_fall_damage(entity, effective_fall_distance, damage_modifier, source);

    let attributes = living.attributes().lock();
    let safe_fall_distance = attributes
        .get_value(vanilla_attributes::SAFE_FALL_DISTANCE)
        .unwrap_or(vanilla_attributes::SAFE_FALL_DISTANCE.default_value);
    let fall_damage_multiplier = attributes
        .get_value(vanilla_attributes::FALL_DAMAGE_MULTIPLIER)
        .unwrap_or(vanilla_attributes::FALL_DAMAGE_MULTIPLIER.default_value);
    drop(attributes);

    let damage = LivingEntityBase::calculate_fall_damage(
        effective_fall_distance,
        damage_modifier,
        safe_fall_distance,
        fall_damage_multiplier,
    );
    if damage <= 0 {
        return false;
    }

    living.reset_current_impulse_context();
    living.play_sound(living.fall_damage_sound(damage), 1.0, 1.0);
    living.play_block_fall_sound();
    if let Some(world) = living.level() {
        living.hurt(&world, source, damage as f32);
    }
    true
}

/// `LivingEntity`'s [`EntityProps::check_fall_damage`].
///
/// `LivingEntity.checkFallDamage`: refreshes fluid contact and sends the
/// landing burst before the entity fall-damage step.
pub fn check_fall_damage<E: Parts>(
    entity: &E,
    vertical_movement: f64,
    on_ground: bool,
    on_state: BlockStateId,
    pos: BlockPos,
    world: &Arc<World>,
) {
    let living = &entity.living();
    // Vanilla refreshes its fluid interaction when the cached state is not
    // already water. Steel refreshes contact during movement, so the last
    // interaction result is the vanilla check.
    if !living.base().was_touching_water() {
        living.update_fluid_interaction();
    }

    if on_ground && living.fall_distance() > 0.0 {
        living.send_landing_particles(world, on_state, pos);
    }

    entity::check_fall_damage(entity, vertical_movement, on_ground, on_state, pos, world);
    if on_ground {
        living.set_last_climbable_pos(None);
    }
}

/// `LivingEntity`'s [`LivingProps::can_glide_using`].
///
/// Returns whether the given item in the given slot allows elytra-style gliding.
#[must_use]
pub fn can_glide_using<E: Parts>(_entity: &E, item_stack: &ItemStack, slot: EquipmentSlot) -> bool {
    let Some(equippable) = item_stack.get_equippable() else {
        return false;
    };

    item_stack.has(GLIDER) && equippable.slot == slot && !item_stack.next_damage_will_break()
}

/// `LivingEntity`'s [`LivingProps::can_glide`].
///
/// Returns whether this entity meets the base conditions to glide: not
/// grounded, not a passenger, not levitating, and wearing something that
/// allows gliding.
#[must_use]
pub fn can_glide<E: Parts>(entity: &E) -> bool {
    let living = &entity.living();
    !living.on_ground()
        && !living.is_passenger()
        && !living.has_mob_effect(vanilla_mob_effects::LEVITATION)
        && EquipmentSlot::ALL
            .iter()
            .any(|&slot| living.can_glide_using_equipment_slot(slot))
}

/// `LivingEntity`'s [`LivingProps::is_immobile`].
///
/// Returns vanilla `LivingEntity.isImmobile()`.
/// Returns whether this entity is immobile because it's dead or dying.
#[must_use]
pub fn is_immobile<E: Parts>(entity: &E) -> bool {
    let living = &entity.living();
    living.is_dead_or_dying()
}

/// `LivingEntity`'s [`LivingProps::server_ai_step`].
///
/// Server AI step called from vanilla `LivingEntity.aiStep()`.
pub const fn server_ai_step<E: Parts>(_entity: &E) {}

/// `LivingEntity`'s [`LivingProps::jump_from_ground`].
///
/// Applies this entity's jump velocity, unless jump power is negligible.
pub fn jump_from_ground<E: Parts>(entity: &E) {
    let living = &entity.living();
    let jump_power = living.jump_power();
    if jump_power <= 1.0E-5 {
        return;
    }

    let movement = living.velocity();
    living.set_velocity(DVec3::new(
        movement.x,
        movement.y.max(f64::from(jump_power)),
        movement.z,
    ));
    if living.is_sprinting() {
        let angle = living.rotation().0.to_radians();
        living.set_velocity(
            living.velocity()
                + DVec3::new(
                    -f64::from(trig::sin(angle)) * 0.2,
                    0.0,
                    f64::from(trig::cos(angle)) * 0.2,
                ),
        );
    }

    living.mark_velocity_sync();
}

/// `LivingEntity`'s [`LivingProps::ridden_input`].
///
/// Transforms the rider's raw input into this entity's movement input while ridden.
pub const fn ridden_input<E: Parts>(_entity: &E, _controller: &Player, self_input: DVec3) -> DVec3 {
    self_input
}

/// `LivingEntity`'s [`LivingProps::ridden_speed`]: the current speed.
pub fn ridden_speed<E: Parts>(entity: &E, _controller: &Player) -> f32 {
    let living = &entity.living();
    living.speed()
}

/// `LivingEntity`'s [`LivingProps::ai_step`].
///
/// Default vanilla-shaped `LivingEntity.aiStep()` movement foundation for overrides.
///
/// This covers the shared travel state Steel currently has; mob AI and
/// equipment ticking are still separate follow-up work.
#[must_use]
pub fn ai_step<E: Parts>(entity: &E) -> Option<MoveResult> {
    let living = &entity.living();
    living.tick_no_jump_delay();
    if !living.can_simulate_movement() {
        living.set_velocity(living.velocity() * 0.98);
    }

    living.tick_equipment();
    living.apply_living_velocity_thresholds();
    living.apply_input();
    if living.is_immobile() {
        living.set_jumping(false);
        let input = living.travel_input();
        living.set_travel_input(LivingTravelInput::new(0.0, input.vertical(), 0.0));
    } else if living.is_effective_ai() {
        living.server_ai_step();
    }

    living.handle_living_jump();

    if living.is_fall_flying() {
        living.update_fall_flying();
    }

    if living.has_mob_effect(vanilla_mob_effects::SLOW_FALLING)
        || living.has_mob_effect(vanilla_mob_effects::LEVITATION)
    {
        living.reset_fall_distance();
    }

    let input = living.travel_input();
    let input = DVec3::new(
        f64::from(input.sideways()),
        f64::from(input.vertical()),
        f64::from(input.forward()),
    );
    let before_travel_box = living.bounding_box();
    let result = if living.is_alive()
        && let Some(controller_entity) = living.controlling_passenger()
        && let Some(controller) = controller_entity.cast::<Player>()
    {
        living.travel_ridden(controller, input)
    } else if living.can_simulate_movement() && living.is_effective_ai() {
        living.travel(input)
    } else {
        None
    };

    living.apply_effects_from_blocks();
    living.tick_freezing();
    living.tick_auto_spin_attack(before_travel_box);
    living.push_entities();
    if living.entity_type().flags.is_sensitive_to_water
        && living.is_in_water_or_rain()
        && let Some(world) = living.level()
    {
        living.hurt(
            &world,
            &DamageSource::environment(&vanilla_damage_types::DROWN),
            1.0,
        );
    }
    result
}

/// `LivingEntity`'s [`LivingProps::push_entities`].
pub fn push_entities<E: Parts>(entity: &E) {
    let living = &entity.living();
    EntityPush::push_entities(living);
}

/// Only players deal the hit.
pub const fn do_auto_attack_on_touch<E: Parts>(_entity: &E, _target: &SharedEntity) {}

/// `LivingEntity`'s [`LivingProps::can_randomly_teleport_to`].
pub const fn can_randomly_teleport_to<E: Parts>(_: &E, _x: f64, _y: f64, _z: f64) -> bool {
    true
}
