//! The blocks an entity stands on and moves through, and their effects.

use super::*;

/// Default `Entity.getOnPos` offset; offsets at or below it resolve straight to
/// the supporting block.
pub const ON_POS_OFFSET: f32 = 1.0e-5;

/// Depth below the bounding box probed for a supporting block.
const SUPPORTING_BLOCK_PROBE_DEPTH: f64 = 1.0e-6;

/// The blocks an entity stands on and moves through, and their effects.
///
/// Implemented for every [`Entity`]; entity types change behavior through
/// [`EntityProps`], never by implementing this trait.
pub trait EntityBlockContact: Entity {
    /// Returns whether this entity's main supporting block is `pos`.
    fn is_supported_by(&self, pos: BlockPos) -> bool {
        self.base().supporting_block() == Some(pos)
    }

    /// Applies current block-contact effects to this entity.
    ///
    /// Mirrors the shared ownership boundary of vanilla `Entity.applyEffectsFromBlocks`.
    fn apply_effects_from_blocks(&self) {
        let entity = self.as_entity();
        let movements = self.base().take_movements_for_block_effects();
        apply_effects_from_block_movements(entity, &movements);
    }

    /// Applies block-contact effects for one explicit movement segment.
    ///
    /// Mirrors vanilla's `Entity.applyEffectsFromBlocks(Vec3, Vec3)` overload,
    /// which does not finalize or clear the entity's normal movement trace.
    fn apply_effects_from_blocks_between(&self, from: DVec3, to: DVec3) {
        let entity = self.as_entity();
        apply_effects_from_block_movements(entity, &[EntityMovement::new(from, to)]);
    }

    /// Replays the last finalized block-contact movement list.
    fn apply_effects_from_blocks_for_last_movements(&self) {
        let entity = self.as_entity();
        let movements = self.base().last_movements_for_block_effects();
        apply_effects_from_block_movements(entity, &movements);
    }

    /// Returns the block position this entity is standing on.
    fn on_pos(&self, offset: f32) -> Option<BlockPos> {
        let world = self.level()?;

        if let Some(supporting_block) = self.base().supporting_block() {
            if offset <= ON_POS_OFFSET {
                return Some(supporting_block);
            }

            let below_state = world.get_block_state(supporting_block);
            let below_block = below_state.get_block();
            if (offset <= 0.5 && below_block.has_tag(BlockTag::FENCES))
                || below_block.has_tag(BlockTag::WALLS)
                || below_block.has_tag(BlockTag::FENCE_GATES)
            {
                return Some(supporting_block);
            }

            return Some(BlockPos::new(
                supporting_block.x(),
                (self.position().y - f64::from(offset)).floor() as i32,
                supporting_block.z(),
            ));
        }

        let position = self.position();
        Some(BlockPos::new(
            position.x.floor() as i32,
            (position.y - f64::from(offset)).floor() as i32,
            position.z.floor() as i32,
        ))
    }

    /// Returns vanilla `getOnPosLegacy()`, used by fall/step block hooks.
    fn on_pos_legacy(&self) -> Option<BlockPos> {
        self.on_pos(0.2)
    }

    /// Returns the jump-height multiplier from the block at this entity's
    /// position, falling back to the block below when the current one
    /// doesn't modify jumps.
    #[expect(
        clippy::float_cmp,
        reason = "intentional: vanilla checks static block jump factors against 1.0"
    )]
    fn block_jump_factor(&self) -> f32 {
        let Some(world) = self.level() else {
            return 1.0;
        };

        let jump_factor_here = world
            .get_block_state(self.block_position())
            .get_block()
            .config
            .jump_factor;
        if jump_factor_here != 1.0 {
            return jump_factor_here;
        }

        let Some(below_pos) = self.block_pos_below_that_affects_movement() else {
            return 1.0;
        };
        world
            .get_block_state(below_pos)
            .get_block()
            .config
            .jump_factor
    }

    /// Returns whether a block state is climbable for base movement effects.
    fn is_state_climbable(&self, state: BlockStateId) -> bool {
        let block = state.get_block();
        block.has_tag(BlockTag::CLIMBABLE) || block == &vanilla_blocks::POWDER_SNOW
    }

    /// Applies vanilla movement sounds and game events after a completed move.
    fn apply_movement_emission_and_play_sound(
        &self,
        emission: EntityMovementEmission,
        clipped_movement: DVec3,
        effect_pos: BlockPos,
        effect_state: BlockStateId,
    ) {
        let Some(world) = self.level() else {
            return;
        };
        let Some(supporting_pos) = self.on_pos(ON_POS_OFFSET) else {
            return;
        };

        let supporting_state = world.get_block_state(supporting_pos);
        let climbing = self.is_state_climbable(supporting_state);
        let progress = self
            .base()
            .record_movement_progress(clipped_movement, climbing);

        if progress.crossed_next_step() && supporting_state.get_block() != &vanilla_blocks::AIR {
            let only_effect_state_emissions = supporting_pos == effect_pos;
            let mut produced_side_effects = self.vibration_and_sound_effects_from_block(
                effect_pos,
                effect_state,
                emission.emits_sounds(),
                only_effect_state_emissions,
                clipped_movement,
            );
            if !only_effect_state_emissions {
                produced_side_effects |= self.vibration_and_sound_effects_from_block(
                    supporting_pos,
                    supporting_state,
                    false,
                    emission.emits_events(),
                    clipped_movement,
                );
            }

            if produced_side_effects {
                self.base().set_next_step(self.next_step());
            } else if self.is_in_water() {
                self.base().set_next_step(self.next_step());
                if emission.emits_sounds() {
                    self.water_swim_sound();
                }
                if emission.emits_events() {
                    self.game_event(&vanilla_game_events::SWIM);
                }
            }
        } else if supporting_state.get_block() == &vanilla_blocks::AIR {
            self.process_flapping_movement();
        }
    }

    /// Applies movement side effects after vanilla collision and landing updates.
    fn apply_movement_side_effects_after_move(&self, world: &World, actual_movement: DVec3) {
        let emission = self.movement_emission();
        if !emission.emits_anything() || self.is_passenger() {
            return;
        }

        let Some(effect_pos) = self.on_pos_legacy() else {
            return;
        };
        let effect_state = world.get_block_state(effect_pos);
        self.apply_movement_emission_and_play_sound(
            emission,
            actual_movement,
            effect_pos,
            effect_state,
        );
    }

    /// Emits step side effects from a candidate movement-effect block.
    fn vibration_and_sound_effects_from_block(
        &self,
        pos: BlockPos,
        block_state: BlockStateId,
        should_sound: bool,
        should_vibrate: bool,
        clipped_movement: DVec3,
    ) -> bool {
        if block_state.get_block() == &vanilla_blocks::AIR {
            return false;
        }

        let is_climbable = self.is_state_climbable(block_state);
        if !(self.on_ground()
            || is_climbable
            || self.is_crouching() && clipped_movement.y == 0.0
            || self.is_on_rails())
            || self.is_swimming()
        {
            return false;
        }

        if should_sound {
            self.walking_step_sound(pos, block_state);
        }
        if should_vibrate && let Some(world) = self.level() {
            world.game_event_at(
                &vanilla_game_events::STEP,
                self.position(),
                &GameEventContext::new(Some(self.as_entity()), Some(block_state)),
            );
        }

        true
    }

    /// Determines the supporting block state and position underneath the entity while grounded.
    fn check_supporting_block(
        &self,
        on_ground: bool,
        movement: Option<DVec3>,
        world: &Arc<World>,
    ) -> EntityGroundContact {
        if !on_ground {
            return EntityGroundContact::airborne();
        }

        let bounding_box = self.bounding_box();
        let test_area = WorldAabb::new(
            bounding_box.min_x(),
            bounding_box.min_y() - SUPPORTING_BLOCK_PROBE_DEPTH,
            bounding_box.min_z(),
            bounding_box.max_x(),
            bounding_box.min_y(),
            bounding_box.max_z(),
        );
        let collision_world = WorldCollisionProvider::for_entity(world, self.as_entity());
        let descending = self.is_descending();
        let mut supporting_block =
            collision_world.find_supporting_block(self.position(), &test_area, descending);

        if supporting_block.is_none()
            && !self.base().on_ground_no_blocks()
            && let Some(movement) = movement
        {
            let previous_test_area = test_area.translate(DVec3::new(-movement.x, 0.0, -movement.z));
            supporting_block = collision_world.find_supporting_block(
                self.position(),
                &previous_test_area,
                descending,
            );
        }

        EntityGroundContact::on_ground(supporting_block)
    }
}

impl<T: Entity + ?Sized> EntityBlockContact for T {}

/// `Entity`'s [`EntityProps::is_ignoring_block_triggers`].
pub const fn is_ignoring_block_triggers<E: Entity + ?Sized>(_entity: &E) -> bool {
    false
}

/// `Entity`'s [`EntityProps::apply_inside_block_effect`].
pub fn apply_inside_block_effect<E: Entity + ?Sized>(
    entity: &E,
    effect_type: InsideBlockEffectType,
) {
    let fire_ignite_extra_ticks = if matches!(effect_type, InsideBlockEffectType::FireIgnite) {
        entity.fire_ignite_extra_ticks()
    } else {
        0
    };
    let ignite_ticks = effect_type
        .ignite_ticks()
        .map_or(0, |ticks| entity.scaled_ignite_ticks(ticks));
    entity.base().apply_inside_block_effect(
        effect_type,
        entity.can_freeze(),
        entity.fire_immune(),
        ignite_ticks,
        fire_ignite_extra_ticks,
        entity.ticks_required_to_freeze(),
        entity.remaining_fire_ticks_cap(),
    );
    entity.sync_base_fire_freeze_entity_data();
}

/// `Entity`'s [`EntityProps::on_inside_block`].
pub fn on_inside_block<E: Entity + ?Sized>(
    entity: &E,
    state: BlockStateId,
    center_passed_through: &dyn Fn() -> bool,
) {
    if state.get_block().has_tag(BlockTag::FALL_DAMAGE_RESETTING) && center_passed_through() {
        entity.reset_fall_distance();
    }
}

/// `Entity`'s [`EntityProps::is_stepping_carefully`].
pub fn is_stepping_carefully<E: Entity + ?Sized>(entity: &E) -> bool {
    entity.is_suppressing_bounce()
}

/// `Entity`'s [`EntityProps::on_climbable`].
pub const fn on_climbable<E: Entity + ?Sized>(_entity: &E) -> bool {
    false
}

/// `Entity`'s [`EntityProps::make_stuck_in_block`].
pub fn make_stuck_in_block<E: Entity + ?Sized>(
    entity: &E,
    _state: BlockStateId,
    speed_multiplier: DVec3,
) {
    entity.base().make_stuck_in_block(speed_multiplier);
}

/// `Entity`'s [`EntityProps::block_pos_below_that_affects_movement`].
pub fn block_pos_below_that_affects_movement<E: Entity + ?Sized>(entity: &E) -> Option<BlockPos> {
    entity.on_pos(0.500_001)
}

/// `Entity`'s [`EntityProps::block_speed_factor`].
#[expect(
    clippy::float_cmp,
    reason = "intentional: vanilla checks static block speed factors against 1.0"
)]
pub fn block_speed_factor<E: Entity + ?Sized>(entity: &E) -> f32 {
    let Some(world) = entity.level() else {
        return 1.0;
    };

    let position = entity.position();
    let current_state = world.get_block_state(BlockPos::new(
        position.x.floor() as i32,
        position.y.floor() as i32,
        position.z.floor() as i32,
    ));
    let current_block = current_state.get_block();
    let speed_factor_here = current_block.config.speed_factor;
    if current_block == &vanilla_blocks::WATER || current_block == &vanilla_blocks::BUBBLE_COLUMN {
        return speed_factor_here;
    }

    if speed_factor_here != 1.0 {
        return speed_factor_here;
    }

    let Some(below_pos) = entity.block_pos_below_that_affects_movement() else {
        return 1.0;
    };
    world
        .get_block_state(below_pos)
        .get_block()
        .config
        .speed_factor
}

/// `Entity`'s [`EntityProps::is_on_rails`].
pub const fn is_on_rails<E: Entity + ?Sized>(_entity: &E) -> bool {
    false
}

/// `Entity`'s [`EntityProps::movement_emission`].
pub const fn movement_emission<E: Entity + ?Sized>(_entity: &E) -> EntityMovementEmission {
    EntityMovementEmission::All
}
