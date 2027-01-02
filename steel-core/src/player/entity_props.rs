//! `Player`'s overrides of the entity properties.

use steel_registry::blocks::shapes::OffsetVoxelShape;
use steel_registry::sound_event::SoundEventHolder;
use steel_registry::vanilla_blocks;
use steel_registry::vanilla_game_rules::PLAYERS_NETHER_PORTAL_DEFAULT_DELAY;
use steel_utils::TICKS_PER_SECOND;

use super::*;
use crate::behavior::BLOCK_BEHAVIORS;
use crate::entity::block_effects::for_each_block_intersected_between;
use crate::entity::collided_with_fluid;
use crate::entity::entity;
use crate::entity::prelude::*;
use crate::entity::{EntityTable, RiderMove};
use crate::player::Player;

const DIMENSION_CHANGE_COOLDOWN_TICKS: i32 = 10;
const MIN_TRACKED_FALL_DISTANCE: f64 = 2.0;
const SMASH_PARTICLES_PER_BLOCK_FALLEN: f64 = 50.0;
const MAX_SMASH_PARTICLES: f64 = 200.0;
const SMASH_PARTICLE_SPREAD: f32 = 0.3;
const SMASH_PARTICLE_SPEED: f32 = 0.15;

impl EntityTable for Player {
    type Layer = LivingLayer;
    const ENTITY: EntityProps<Self> = EntityProps {
        // `ServerPlayer.tick` never calls `super`: the player runs the living
        // tick's pieces itself, around the client-driven movement.
        tick: |player| player.tick_player(),
        hurt: Self::entity_hurt,
        ride_tick: Self::entity_ride_tick,
        remove_vehicle: Self::entity_remove_vehicle,
        check_client_controlled_fall_damage: Self::entity_check_client_controlled_fall_damage,
        check_fall_damage: Self::entity_check_fall_damage,
        on_inside_block: Self::entity_on_inside_block,
        cause_fall_damage: Self::entity_cause_fall_damage,
        block_speed_factor: Self::entity_block_speed_factor,
        // `Player.canFreeze`: spectators never freeze.
        can_freeze: |player| !player.is_spectator() && living_entity::can_freeze(player),
        do_water_splash_effect: Self::entity_do_water_splash_effect,
        update_swimming: Self::entity_update_swimming,
        make_stuck_in_block: Self::entity_make_stuck_in_block,
        dimension_changing_delay: |_| DIMENSION_CHANGE_COOLDOWN_TICKS,
        is_pushed_by_explosions: Self::entity_is_pushed_by_explosions,
        on_explosion_hit: Self::entity_on_explosion_hit,
        swim_splash_sound: |_| &sound_events::ENTITY_PLAYER_SPLASH,
        swim_high_speed_splash_sound: |_| &sound_events::ENTITY_PLAYER_SPLASH_HIGH_SPEED,
        scoreboard_name: |entity| entity.gameprofile.name().to_owned(),
        name: |entity| TextComponent::plain(entity.gameprofile.name().to_owned()),
        display_name: Self::entity_display_name,
        plain_text_name: |entity| entity.gameprofile.name().to_owned(),
        look_at: Self::entity_look_at,
        look_at_entity: Self::entity_look_at_entity,
        is_always_ticking: |_| true,
        teleport_to: Self::entity_teleport_to,
        start_riding: Self::entity_start_riding,
        broadcast_to_player: Self::entity_broadcast_to_player,
        fall_sounds: |_| {
            (
                &sound_events::ENTITY_PLAYER_SMALL_FALL,
                &sound_events::ENTITY_PLAYER_BIG_FALL,
            )
        },
        is_pickable: |entity| !entity.is_spectator() && !entity.is_removed(),
        is_pushable: Self::entity_is_pushable,
        uses_default_push: |_| false,
        on_climbable: Self::on_climbable,
        is_spectator: |entity| entity.game_mode() == GameType::Spectator,
        on_above_bubble_column: Self::entity_on_above_bubble_column,
        on_inside_bubble_column: Self::entity_on_inside_bubble_column,
        fire_immune_ticks: |_| TICKS_PER_SECOND,
        remaining_fire_ticks_cap: |entity| entity.abilities.lock().invulnerable.then_some(1),
        fire_ignite_extra_ticks: |_| rand::random_range(1..=2),
        uses_client_movement_packets: |_| true,
        can_simulate_movement: |_| true,
        is_effective_ai: |_| true,
        known_movement: Self::entity_known_movement,
        known_speed: Self::entity_known_speed,
        is_suppressing_bounce: |entity| entity.is_crouching(),
        backs_off_from_edge: |entity| entity.is_crouching() && !entity.is_flying(),
        is_pushed_by_fluid: |entity| !entity.is_flying(),
        is_crouching: Self::is_crouching,
        may_interact: |entity, world, pos| world.may_interact(entity, pos),
        is_swimming: Self::is_swimming,
        sound_source: |_| SoundSource::Players,
        play_sound_holder: Self::entity_play_sound_holder,
        swim_sound: |_| &sound_events::ENTITY_PLAYER_SWIM,
        play_step_sound: Self::entity_play_step_sound,
        movement_emission: Self::entity_movement_emission,
        killed_entity: Self::entity_killed_entity,
        award_kill_score: Self::entity_award_kill_score,
        with_weapon_item: Self::entity_with_weapon_item,
        ..living_entity::entity_props()
    };
}

impl Player {
    /// `Player.causeFallDamage` before `super`: players who may fly take no
    /// fall damage; others count the distance fallen.
    fn entity_cause_fall_damage(
        &self,
        fall_distance: f64,
        damage_modifier: f32,
        source: &DamageSource,
    ) -> bool {
        if self.abilities.lock().may_fly {
            return false;
        }
        if fall_distance >= MIN_TRACKED_FALL_DISTANCE {
            self.award_custom_stat_with_count(
                &vanilla_custom_stats::FALL_ONE_CM,
                round_f64(fall_distance * 100.0) as i32,
            );
        }
        living_entity::cause_fall_damage(self, fall_distance, damage_modifier, source)
    }

    /// `Player.getBlockSpeedFactor`: flying and gliding players keep full speed.
    fn entity_block_speed_factor(&self) -> f32 {
        if self.abilities.lock().flying || self.living().is_fall_flying() {
            return 1.0;
        }
        living_entity::block_speed_factor(self)
    }

    /// `Player.doWaterSplashEffect`: spectators make no splash.
    fn entity_do_water_splash_effect(&self) {
        if !self.is_spectator() {
            entity::do_water_splash_effect(self);
        }
    }

    /// `Player.updateSwimming`: flying players never swim.
    fn entity_update_swimming(&self) {
        if self.is_flying() {
            self.set_shared_swimming(false);
        } else {
            entity::update_swimming(self);
        }
    }

    /// `Player.makeStuckInBlock`: flying players do not get stuck.
    /// TODO: Reset current impulse context once vehicle/player impulse contexts exist.
    fn entity_make_stuck_in_block(&self, state: BlockStateId, speed_multiplier: DVec3) {
        if !self.is_flying() {
            entity::make_stuck_in_block(self, state, speed_multiplier);
        }
    }

    fn entity_is_pushed_by_explosions(&self) -> bool {
        let is_flying_in_creative =
            self.game_mode() == GameType::Creative && self.abilities.lock().flying;
        !self.is_spectator() && !is_flying_in_creative && entity::is_pushed_by_explosions(self)
    }

    fn entity_on_explosion_hit(&self, explosion_source: Option<&dyn Entity>) {
        let from_wind_charge = explosion_source
            .is_some_and(|source| source.entity_type() == &vanilla_entities::WIND_CHARGE);
        self.living()
            .set_ignore_fall_damage_from_current_impulse(from_wind_charge, self.position());
    }

    fn entity_with_weapon_item(&self, visitor: &mut dyn FnMut(Option<&ItemStack>)) {
        if self.living().is_auto_spin_attack()
            && let Some(stack) = self.living_base.auto_spin_attack_item_stack()
        {
            visitor(Some(&stack));
            return;
        }
        living_entity::with_weapon_item(self, visitor);
    }
}

impl Player {
    /// Scans the blocks a client-side fall passed through for anything that breaks it,
    /// since the server does not simulate that movement.
    fn entity_check_client_controlled_fall_damage(
        &self,
        movement: DVec3,
        on_ground: bool,
        world: &Arc<World>,
    ) {
        if movement.y < 0.0 {
            self.reset_fall_distance_along(self.position() - movement, world);
        }
        entity::check_client_controlled_fall_damage(self, movement, on_ground, world);
    }

    fn reset_fall_distance_along(&self, from: DVec3, world: &Arc<World>) {
        let to = self.position();
        let inside_shape = |state: BlockStateId, pos| {
            let behavior = BLOCK_BEHAVIORS.get_behavior(state.get_block());
            OffsetVoxelShape::without_offset(behavior.get_entity_inside_collision_shape(
                state,
                world.as_ref(),
                pos,
                self,
            ))
        };
        for_each_block_intersected_between(from, to, self.bounding_box(), |pos, _| {
            let state = world.get_block_state(pos);
            if Self::is_fall_damage_resetting_portal(state, world)
                || state.get_block().has_tag(BlockTag::FALL_DAMAGE_RESETTING)
                    && World::clip_shape(pos, from, to, inside_shape(state, pos)).is_some()
            {
                self.reset_fall_distance();
            }

            let fluid_state = state.get_fluid_state();
            if collided_with_fluid(world, fluid_state, pos, from, to, self) {
                self.base()
                    .mark_fluid_touched_while_moving(fluid_state.fluid_id);
            }
            true
        });
    }

    fn is_fall_damage_resetting_portal(state: BlockStateId, world: &World) -> bool {
        let block = state.get_block();
        block == &vanilla_blocks::END_PORTAL
            || block == &vanilla_blocks::END_GATEWAY
            || block == &vanilla_blocks::NETHER_PORTAL
                && world.get_game_rule(&PLAYERS_NETHER_PORTAL_DEFAULT_DELAY) == 0
    }

    /// `ServerPlayer.onInsideBlock`: `super`, then portals that teleport at once break the fall.
    fn entity_on_inside_block(
        &self,
        state: BlockStateId,
        center_passed_through: &dyn Fn() -> bool,
    ) {
        entity::on_inside_block(self, state, center_passed_through);
        if Self::is_fall_damage_resetting_portal(state, &self.get_world()) {
            self.reset_fall_distance();
        }
    }

    /// `ServerPlayer.checkFallDamage`: the mace smash burst on landing, then
    /// `super`.
    fn entity_check_fall_damage(
        &self,
        on_ground: bool,
        on_state: BlockStateId,
        pos: BlockPos,
        world: &Arc<World>,
    ) {
        let fall_distance = self.fall_distance();
        if on_ground && fall_distance > 0.0 && self.spawn_extra_particles_on_fall() {
            let count = (SMASH_PARTICLES_PER_BLOCK_FALLEN * fall_distance)
                .clamp(0.0, MAX_SMASH_PARTICLES) as i32;
            world.send_particles(
                ParticleData::new(
                    &vanilla_particle_types::BLOCK,
                    BlockParticleOption::new(on_state),
                ),
                pos.get_center() + DVec3::Y * 0.5,
                count,
                DVec3::splat(f64::from(SMASH_PARTICLE_SPREAD)),
                f64::from(SMASH_PARTICLE_SPEED),
            );
            self.set_spawn_extra_particles_on_fall(false);
        }
        living_entity::check_fall_damage(self, on_ground, on_state, pos, world);
    }

    /// Whether the next landing sends the mace smash burst.
    #[must_use]
    pub fn spawn_extra_particles_on_fall(&self) -> bool {
        self.spawn_extra_particles_on_fall.load(Ordering::Relaxed)
    }

    /// Sets whether the next landing sends the mace smash burst.
    pub fn set_spawn_extra_particles_on_fall(&self, spawn: bool) {
        self.spawn_extra_particles_on_fall
            .store(spawn, Ordering::Relaxed);
    }

    fn entity_display_name(&self) -> TextComponent {
        self.name()
            .click_event(ClickEvent::suggest_command(format!(
                "/tell {} ",
                self.gameprofile.name()
            )))
            .hover_event(HoverEvent::show_entity(
                "minecraft:player",
                self.uuid(),
                Some(self.name()),
            ))
            .insertion(self.gameprofile.name().to_owned())
    }

    fn entity_look_at(&self, from_anchor: EntityAnchor, target: DVec3) {
        apply_entity_look_at(self, from_anchor, target);
        self.send_packet(CPlayerLookAt::position(
            protocol_look_at_anchor(from_anchor),
            target,
        ));
    }

    fn entity_look_at_entity(
        &self,
        from_anchor: EntityAnchor,
        target: &dyn Entity,
        target_anchor: EntityAnchor,
    ) {
        let target_position = target_anchor.position(target);
        apply_entity_look_at(self, from_anchor, target_position);
        self.send_packet(CPlayerLookAt::entity(
            protocol_look_at_anchor(from_anchor),
            target_position,
            target.id(),
            protocol_look_at_anchor(target_anchor),
        ));
    }

    /// `Player.onAboveBubbleColumn`: a flying player is not pushed.
    fn entity_on_above_bubble_column(&self, drag_down: bool, pos: BlockPos) {
        if !self.is_flying() {
            entity::on_above_bubble_column(self, drag_down, pos);
        }
    }

    /// `Player.onInsideBubbleColumn`: a flying player is not pushed.
    fn entity_on_inside_bubble_column(&self, drag_down: bool) {
        if !self.is_flying() {
            entity::on_inside_bubble_column(self, drag_down);
        }
    }

    /// `ServerPlayer.rideTick` around `super`: a player wanting off dismounts
    /// instead, and riding statistics count the distance.
    fn entity_ride_tick(&self) {
        let pre = self.position();
        if self.wants_to_stop_riding() && self.is_passenger() {
            self.stop_riding();
        } else {
            living_entity::ride_tick(self);
        }
        self.check_riding_statistics(self.position() - pre);
    }

    /// `Player.removeVehicle` and `ServerPlayer.removeVehicle`: after
    /// `Entity`'s, clears the boarding cooldown, the vehicle's effects and
    /// tells the client the vehicle lost its passenger.
    fn entity_remove_vehicle(&self) {
        let old_vehicle = self.vehicle();
        entity::remove_vehicle(self);
        self.base.set_boarding_cooldown(0);
        let Some(old_vehicle) = old_vehicle else {
            return;
        };

        self.remove_active_effects_for_vehicle(old_vehicle.as_ref());
        self.send_packet(CSetPassengers::new(
            old_vehicle.id(),
            Self::passenger_ids_for_packet(old_vehicle.as_ref()),
        ));
    }

    fn entity_teleport_to(&self, pos: DVec3) -> Result<(), EntityMoveError> {
        self.teleport_with_velocity_packet(
            pos,
            self.velocity(),
            self.rotation(),
            pos,
            DVec3::ZERO,
            (0.0, 0.0),
            RelativeMovement::DELTA.union(RelativeMovement::ROTATION),
        )
    }

    fn entity_start_riding(&self, entity_to_ride: &SharedEntity, force: bool) -> bool {
        let Some(world) = self.level() else {
            return false;
        };
        let Some(passenger) = world.get_entity_by_id(self.id()) else {
            return false;
        };
        if !start_riding_entities(&passenger, entity_to_ride, force) {
            return false;
        }

        entity_to_ride.position_rider(self.as_entity(), RiderMove::SetPosition);
        let position = self.position();
        let (yaw, pitch) = self.rotation();
        if let Err(error) = self.teleport(position, yaw, pitch) {
            panic!(
                "failed to synchronize player {} mounted position: {error}",
                self.id()
            );
        }
        self.send_active_effects_for_vehicle(entity_to_ride.as_ref());
        self.send_packet(CSetPassengers::new(
            entity_to_ride.id(),
            Self::passenger_ids_for_packet(entity_to_ride.as_ref()),
        ));
        true
    }

    fn entity_broadcast_to_player(&self, player: &Player) -> bool {
        if player.is_spectator() {
            true
        } else {
            !self.is_spectator()
        }
    }

    fn entity_is_pushable(&self) -> bool {
        self.living().health() > 0.0 && !self.is_spectator() && !self.on_climbable()
    }

    fn entity_known_movement(&self) -> DVec3 {
        if let Some(vehicle) = self.vehicle()
            && vehicle
                .controlling_passenger()
                .is_none_or(|controller| controller.id() != self.id())
        {
            return vehicle.known_movement();
        }

        self.movement.lock().last_known_client_movement()
    }

    fn entity_known_speed(&self) -> DVec3 {
        if let Some(vehicle) = self.vehicle()
            && vehicle
                .controlling_passenger()
                .is_none_or(|controller| controller.id() != self.id())
        {
            return vehicle.known_speed();
        }

        self.movement.lock().last_known_client_movement()
    }

    /// Matches vanilla `Player.playSound`, which excludes the source player.
    fn entity_play_sound_holder(&self, sound: &SoundEventHolder, volume: f32, pitch: f32) {
        if let Some(world) = self.level() {
            world.play_sound_holder_at(
                sound,
                self.sound_source(),
                self.position(),
                volume,
                pitch,
                Some(self.id()),
            );
        }
    }

    fn entity_play_step_sound(&self, on_pos: BlockPos, on_state: BlockStateId) {
        if self.is_in_water() {
            self.water_swim_sound();
            self.play_muffled_step_sound(on_state);
            return;
        }

        let primary_step_sound_pos = self.primary_step_sound_block_pos(on_pos);
        if primary_step_sound_pos == on_pos {
            self.play_block_step_sound(on_state);
        } else {
            let primary_state = self.get_world().get_block_state(primary_step_sound_pos);
            if primary_state
                .get_block()
                .has_tag(BlockTag::COMBINATION_STEP_SOUND_BLOCKS)
            {
                self.play_combination_step_sounds(primary_state, on_state);
            } else {
                self.play_block_step_sound(primary_state);
            }
        }
    }

    fn entity_movement_emission(&self) -> EntityMovementEmission {
        if self.is_flying() || self.on_ground() && self.is_discrete() {
            EntityMovementEmission::None
        } else {
            EntityMovementEmission::All
        }
    }

    fn entity_killed_entity(
        &self,
        _world: &World,
        entity: &Living<'_>,
        _source: &DamageSource,
    ) -> bool {
        log::debug!("1");
        self.award_stat(&vanilla_stat_types::ENTITY_KILLED, entity.entity_type());
        true
    }

    fn entity_award_kill_score(&self, victim: &dyn Entity, _killing_blow: &DamageSource) {
        if self.id() != victim.id() {
            // TODO: Trigger advancement criteria.
            // TODO: Increment the score of some objectives of this player.
            self.award_custom_stat(if victim.is_type::<Player>() {
                &vanilla_custom_stats::PLAYER_KILLS
            } else {
                &vanilla_custom_stats::MOB_KILLS
            });
            // TODO: Handle team kill
        }
    }
}

const fn protocol_look_at_anchor(anchor: EntityAnchor) -> LookAtAnchor {
    match anchor {
        EntityAnchor::Feet => LookAtAnchor::Feet,
        EntityAnchor::Eyes => LookAtAnchor::Eyes,
    }
}
