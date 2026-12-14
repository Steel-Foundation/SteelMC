//! Vanilla `FishingHook`: the bobber a fishing rod casts.
//!
//! The owning player keeps a weak reference to its hook, cleared when the
//! hook is removed.

use std::f32::consts::PI;
use std::sync::Arc;

use glam::DVec3;
use rand::{RngExt, rng};

use steel_macros::entity_behavior;
use steel_math::{DEG_TO_RAD, DEGREE_360, trig, vector};
use steel_registry::blocks::block_state_ext::BlockStateExt;
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::fluid::FluidStateExt;
use steel_registry::item_stack::ItemStack;
use steel_registry::particle_type::ParticleData;
use steel_registry::vanilla_entity_data::FishingBobberEntityData;
use steel_registry::vanilla_item_tags::ItemTag;
use steel_registry::vanilla_particle_types::{BUBBLE, FISHING, SPLASH};
use steel_registry::{
    sound_events, vanilla_blocks, vanilla_custom_stats, vanilla_entities, vanilla_items,
};
use steel_utils::BlockPos;
use steel_utils::entity_events::EntityStatus;
use steel_utils::locks::SyncMutex;
use steel_utils::random::Random;
use steel_utils::random::legacy_random::LegacyRandom;
use steel_utils::types::InteractionHand;

use crate::entity::EntityTable;
use crate::entity::entities::{ExperienceOrbEntity, ItemEntity};
use crate::entity::prelude::*;
use crate::entity::projectile::ProjectileTable;
use crate::entity::projectile::{self, ProjectileBase, ProjectileProps, triangle_random};
use crate::entity::{
    EntityBase, EntityMovementEmission, EntityProps, RemovalReason, SharedEntity, entity_loot_ref,
    next_entity_id,
};
use crate::fluid::get_height;
use crate::loot::{LootContext, vanilla_loot_tables};
use crate::physics::MoverType;
use crate::player::Player;
use crate::world::ClipHitResult;
use crate::world::{LevelReader, World};

/// Ticks a bobbing hook may spend out of water before it stops counting as
/// open water.
pub const MAX_OUT_OF_WATER_TIME: i32 = 10;
const MAX_DISTANCE_SQR: f64 = 32.0 * 32.0;

mod rod_damage {
    pub const DEFAULT: i32 = 5;
    pub const ITEM_ENTITY: i32 = 3;
    pub const ON_GROUND: i32 = 2;
    pub const CAUGHT: i32 = 1;
}

mod fishing {
    pub const RAINING_BONUS_CHANCE: f64 = 0.25;
    pub const SKY_OBSTRUCTION_PENALTY_CHANCE: f64 = 0.5;
    pub const BUBBLE_PARTICLE_CHANCE: f32 = 0.15;
    pub const MAX_LIFE_TICKS: i32 = 1200;
    pub const NIBBLE_MIN_TICKS: i32 = 20;
    pub const NIBBLE_MAX_TICKS: i32 = 40;
    pub const HOOKED_MIN_TICKS: i32 = 20;
    pub const HOOKED_MAX_TICKS: i32 = 80;
    pub const LURE_MIN_TICKS: i32 = 100;
    pub const LURE_MAX_TICKS: i32 = 600;
    /// Lure ticks left below which tease particles get the strongest boost.
    pub const TEASE_NEAR_TICKS: i32 = 20;
    pub const TEASE_MID_TICKS: i32 = 40;
    pub const TEASE_FAR_TICKS: i32 = 60;
    /// Nudge away from zero for a near-still bobbing force.
    pub const BOBBING_FORCE_NUDGE: f64 = 0.1;
    /// Downward pull applied to the hook when a fish starts biting.
    pub const BITE_PULL_DOWN: f32 = -0.4;
}

/// A fishing hook.
#[entity_behavior(class = "FishingHook")]
#[derive(Entity)]
#[entity(no_save_data)]
pub struct FishingHookEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    #[entity(component)]
    projectile: ProjectileBase,
    hook_state: SyncMutex<FishingHookState>,
    synchronized_random: SyncMutex<LegacyRandom>,
    entity_data: SyncMutex<FishingBobberEntityData>,
}

impl FromEntityBase for FishingHookEntity {
    fn from_base(base: EntityBase, entity_type: EntityTypeRef) -> Self {
        Self {
            base,
            entity_type,
            projectile: ProjectileBase::new(),
            hook_state: SyncMutex::new(FishingHookState::new(0, 0)),
            synchronized_random: SyncMutex::new(LegacyRandom::from_seed(0)),
            entity_data: SyncMutex::new(FishingBobberEntityData::new()),
        }
    }
}

/// The fishing state of one hook.
pub struct FishingHookState {
    out_of_water_time: i32,
    life: i32,
    nibble: i32,
    time_until_lured: i32,
    time_until_hooked: i32,
    fish_angle: f32,
    open_water: bool,
    /// Vanilla `currentState`.
    bobber_state: BobberState,
    hooked_entity: Option<SharedEntity>,
    luck: i32,
    lure_speed: i32,
}

impl FishingHookState {
    /// A flying hook with the rod's `lure_speed` and `luck` bonuses.
    #[must_use]
    pub fn new(lure_speed: i32, luck: i32) -> Self {
        Self {
            out_of_water_time: 0,
            life: 0,
            nibble: 0,
            time_until_lured: 0,
            time_until_hooked: 0,
            fish_angle: 0.0,
            open_water: true,
            bobber_state: BobberState::Flying,
            hooked_entity: None,
            luck: luck.max(0),
            lure_speed: lure_speed.max(0),
        }
    }
}

impl EntityTable for FishingHookEntity {
    type Layer = ProjectileLayer;
    const ENTITY: EntityProps<Self> = EntityProps {
        tick: Self::entity_tick,
        on_removal: Self::entity_on_removal,
        movement_emission: |_| EntityMovementEmission::None,
        can_use_portal: |_, _| false,
        default_gravity: |_| f64::from(0.03_f32),
        // The client needs the owner to draw the line; an ownerless hook
        // sends its own id.
        spawn_data: |hook| {
            hook.projectile()
                .owner()
                .map_or(hook.id(), |owner| owner.id())
        },
        ..projectile::entity_props()
    };
}

impl FishingHookEntity {
    /// Vanilla `FishingHook.remove`: the player stops fishing with it.
    fn entity_on_removal(&self, _: RemovalReason) {
        if let Some(owner) = self.projectile().owner()
            && let Some(player) = owner.cast::<Player>()
        {
            player.clear_fishing_hook(self);
        }
    }

    /// Vanilla `FishingHook(Player, Level, int, int)`: casts the hook from
    /// `player`'s eyes along their look.
    pub fn shoot_from_player(self: &Arc<Self>, player: &Arc<Player>, luck: i32, lure_speed: i32) {
        const MAGIC_OFFSET: f64 = 0.010_336_5;

        {
            let mut state = self.hook_state.lock();
            state.luck = luck.max(0);
            state.lure_speed = lure_speed.max(0);
        }

        let (yaw, pitch) = player.rotation();
        let owner: SharedEntity = Arc::<Player>::clone(player);
        self.set_owner(&owner);

        let y_cos = trig::cos(-yaw * DEG_TO_RAD - PI);
        let y_sin = trig::sin(-yaw * DEG_TO_RAD - PI);
        let x_cos = -trig::cos(-pitch * DEG_TO_RAD);
        let x_sin = trig::sin(-pitch * DEG_TO_RAD);

        let x = player.position().x - f64::from(y_sin) * 0.3;
        let y = player.eye_y();
        let z = player.position().z - f64::from(y_cos) * 0.3;
        self.snap_to(DVec3::new(x, y, z), yaw, pitch);

        let clamped_y = f64::from((-(x_sin / x_cos)).clamp(-5.0, 5.0));
        let mut movement = DVec3::new(-f64::from(y_sin), clamped_y, -f64::from(y_cos));
        let distance = movement.length();
        movement *= DVec3::new(
            0.6 / distance + triangle_random(0.5, MAGIC_OFFSET),
            0.6 / distance + triangle_random(0.5, MAGIC_OFFSET),
            0.6 / distance + triangle_random(0.5, MAGIC_OFFSET),
        );
        self.set_velocity(movement);

        let horizontal_distance = (movement.x * movement.x + movement.z * movement.z).sqrt();
        self.set_rotation((
            trig::atan2_degrees(movement.x, movement.z),
            trig::atan2_degrees(movement.y, horizontal_distance),
        ));

        self.base().set_old_rotation_to_current();
    }

    /// `FishingHook.setOwner`: a player owner fishes with this hook.
    pub fn set_owner(self: &Arc<Self>, owner: &SharedEntity) {
        self.projectile().set_owner(Some(owner));
        if let Some(player) = owner.cast::<Player>() {
            player.set_fishing_hook(self);
        }
    }

    /// The owner, when it is a player.
    fn player_owner(&self) -> Option<SharedEntity> {
        self.projectile()
            .owner()
            .filter(|owner| owner.is_type::<Player>())
    }

    /// `FishingHook.shouldStopFishing`: discards the hook unless its player
    /// can act, holds a rod and is within 32 blocks.
    fn should_stop_fishing(&self, owner: &Player) -> bool {
        let holds_rod = {
            let inventory = owner.inventory.lock();
            inventory
                .get_item_in_hand(InteractionHand::MainHand)
                .is(&vanilla_items::FISHING_ROD)
                || inventory.get_offhand_item().is(&vanilla_items::FISHING_ROD)
        };
        if owner.can_interact_with_level()
            && holds_rod
            && self.distance_to_sqr(owner.position()) <= MAX_DISTANCE_SQR
        {
            return false;
        }
        self.set_removed(RemovalReason::Discarded);
        true
    }

    /// Stores the hooked entity, synced as its id plus one (zero for none).
    /// Sets `DATA_BITING`; like vanilla `onSyncedDataUpdated`, a new bite
    /// yanks the hook down.
    fn set_biting(&self, biting: bool) {
        let changed = {
            let mut data = self.entity_data.lock();
            let changed = *data.fishing_hook.biting.get() != biting;
            data.fishing_hook.biting.set(biting);
            changed
        };
        if changed && biting {
            // `Mth.nextFloat` on the synchronized random, between 0.6 and 1.0.
            let roll = self.synchronized_random.lock().next_f32() * (1.0 - 0.6) + 0.6;
            let velocity = self.velocity();
            self.set_velocity(DVec3::new(
                velocity.x,
                f64::from(fishing::BITE_PULL_DOWN * roll),
                velocity.z,
            ));
        }
    }

    fn set_hooked_entity(&self, hooked: Option<SharedEntity>) {
        let hooked_entity_id = hooked.as_ref().map_or(0, |entity| entity.id() + 1);
        self.hook_state.lock().hooked_entity = hooked;
        self.entity_data
            .lock()
            .fishing_hook
            .hooked_entity
            .set(hooked_entity_id);
    }

    /// Runs catching fish logic
    #[expect(
        clippy::too_many_lines,
        clippy::similar_names,
        reason = "Logic that belongs together is being kept together + X and Z movement components intentionally have similar names"
    )]
    fn catching_fish(&self, pos: BlockPos, state: &mut FishingHookState) {
        let mut fishing_speed = 1;
        let above = pos.above();

        let Some(world) = self.level() else {
            return;
        };

        if rng().random::<f64>() < fishing::RAINING_BONUS_CHANCE && world.is_raining_at(above) {
            fishing_speed += 1;
        }

        if rng().random::<f64>() < fishing::SKY_OBSTRUCTION_PENALTY_CHANCE
            && !world.can_see_sky(above)
        {
            fishing_speed -= 1;
        }

        if state.nibble > 0 {
            state.nibble -= 1;

            if state.nibble <= 0 {
                state.time_until_lured = 0;
                state.time_until_hooked = 0;
                self.set_biting(false);
            }
        } else if state.time_until_hooked > 0 {
            state.time_until_hooked -= fishing_speed;

            if state.time_until_hooked > 0 {
                state.fish_angle += triangle_random(0.0, 9.188) as f32;

                let angle = state.fish_angle * DEG_TO_RAD;
                let angle_sin = trig::sin(angle);
                let angle_cos = trig::cos(angle);

                let fish_x = self.position().x
                    + f64::from(angle_sin) * f64::from(state.time_until_hooked) * 0.1;
                let fish_y = self.position().y.floor() + 1.0;
                let fish_z = self.position().z
                    + f64::from(angle_cos) * f64::from(state.time_until_hooked) * 0.1;

                let Some(world) = self.level() else {
                    return;
                };

                let splash_block_state =
                    world.get_block_state(BlockPos::containing(fish_x, fish_y - 1.0, fish_z));

                if splash_block_state.get_block() == &vanilla_blocks::WATER {
                    if rng().random::<f32>() < fishing::BUBBLE_PARTICLE_CHANCE {
                        world.send_particles(
                            ParticleData::simple(&BUBBLE),
                            DVec3::new(fish_x, fish_y - 0.1, fish_z),
                            1,
                            DVec3::new(angle_sin.into(), 0.1, angle_cos.into()),
                            0.0,
                        );
                    }

                    let particle_x_mov = angle_sin * 0.04;
                    let particle_z_mov = angle_cos * 0.04;

                    // Yes, according to the src, x and z are swapped in the second `DVec3`
                    world.send_particles(
                        ParticleData::simple(&FISHING),
                        DVec3::new(fish_x, fish_y, fish_z),
                        0,
                        DVec3::new(particle_z_mov.into(), 0.01, -f64::from(particle_x_mov)),
                        1.0,
                    );
                    world.send_particles(
                        ParticleData::simple(&FISHING),
                        DVec3::new(fish_x, fish_y, fish_z),
                        0,
                        DVec3::new(-f64::from(particle_z_mov), 0.01, particle_x_mov.into()),
                        1.0,
                    );
                }
            } else {
                let Some(world) = self.level() else {
                    return;
                };

                self.play_sound(
                    &sound_events::ENTITY_FISHING_BOBBER_SPLASH,
                    0.25,
                    1.0 + (rng().random::<f32>() - rng().random::<f32>()) * 0.4,
                );

                let bb_width = self.bounding_box().width();
                let y = self.position().y + 0.5;
                let particle_pos = DVec3::new(self.position().x, y, self.position().z);
                let particle_count = (1.0 + bb_width * 20.0) as i32;
                let particle_spread = DVec3::new(bb_width, 0.0, bb_width);

                world.send_particles(
                    ParticleData::simple(&BUBBLE),
                    particle_pos,
                    particle_count,
                    particle_spread,
                    0.2,
                );
                world.send_particles(
                    ParticleData::simple(&FISHING),
                    particle_pos,
                    particle_count,
                    particle_spread,
                    0.2,
                );

                state.nibble =
                    rng().random_range(fishing::NIBBLE_MIN_TICKS..=fishing::NIBBLE_MAX_TICKS);
                self.set_biting(true);
            }
        } else if state.time_until_lured > 0 {
            state.time_until_lured -= fishing_speed;
            let mut tease_chance: f32 = 0.15;

            if state.time_until_lured < fishing::TEASE_NEAR_TICKS {
                tease_chance += (fishing::TEASE_NEAR_TICKS - state.time_until_lured) as f32 * 0.05;
            } else if state.time_until_lured < fishing::TEASE_MID_TICKS {
                tease_chance += (fishing::TEASE_MID_TICKS - state.time_until_lured) as f32 * 0.02;
            } else if state.time_until_lured < fishing::TEASE_FAR_TICKS {
                tease_chance += (fishing::TEASE_FAR_TICKS - state.time_until_lured) as f32 * 0.01;
            }

            if rng().random::<f32>() < tease_chance {
                let Some(world) = self.level() else {
                    return;
                };

                let angle = rng().random_range(0.0..=DEGREE_360) * DEG_TO_RAD;
                let dist = rng().random_range(25.0..=60.0);

                let fish_x = self.position().x + f64::from(trig::sin(angle)) * dist * 0.1;
                let fish_y = self.position().y.floor() + 1.0;
                let fish_z = self.position().z + f64::from(trig::cos(angle)) * dist * 0.1;

                let splash_block_state =
                    world.get_block_state(BlockPos::containing(fish_x, fish_y - 1.0, fish_z));

                if splash_block_state.get_block() == &vanilla_blocks::WATER {
                    world.send_particles(
                        ParticleData::simple(&SPLASH),
                        DVec3::new(fish_x, fish_y, fish_z),
                        2 + rng().random_range(0..2),
                        DVec3::new(0.1, 0.0, 0.1),
                        0.0,
                    );
                }
            }

            if state.time_until_lured <= 0 {
                state.fish_angle = rng().random_range(0.0..=DEGREE_360);
                state.time_until_hooked =
                    rng().random_range(fishing::HOOKED_MIN_TICKS..=fishing::HOOKED_MAX_TICKS);
            }
        } else {
            state.time_until_lured =
                rng().random_range(fishing::LURE_MIN_TICKS..=fishing::LURE_MAX_TICKS);
            state.time_until_lured -= state.lure_speed;
        }
    }

    /// Whether the hook has stayed in open water since it was cast.
    pub(crate) fn is_open_water_fishing(&self) -> bool {
        self.hook_state.lock().open_water
    }

    /// Calculates if the area the player is currently fishing in is open water.
    fn calculate_open_water(&self, pos: BlockPos) -> bool {
        let mut prev_layer = OpenWaterType::Invalid;

        for y in -1..=2 {
            let offset_from = BlockPos::new(pos.x() - 2, pos.y() + y, pos.z() - 2);
            let offset_to = BlockPos::new(pos.x() + 2, pos.y() + y, pos.z() + 2);

            let layer = self.get_open_water_type_for_area(offset_from, offset_to);

            match layer {
                OpenWaterType::AboveWater => {
                    if prev_layer == OpenWaterType::Invalid {
                        return false;
                    }
                }
                OpenWaterType::InsideWater => {
                    if prev_layer == OpenWaterType::AboveWater {
                        return false;
                    }
                }

                OpenWaterType::Invalid => {
                    return false;
                }
            }
            prev_layer = layer;
        }

        true
    }

    /// Returns an `OpenWaterType` for a given area.
    fn get_open_water_type_for_area(&self, from: BlockPos, to: BlockPos) -> OpenWaterType {
        let mut iter =
            BlockPos::between_closed(from, to).map(|pos| self.get_open_water_type_for_block(pos));

        let Some(first) = iter.next() else {
            return OpenWaterType::Invalid;
        };

        if iter.all(|value| value == first) {
            first
        } else {
            OpenWaterType::Invalid
        }
    }

    /// Returns an `OpenWaterType` for a given block.
    fn get_open_water_type_for_block(&self, pos: BlockPos) -> OpenWaterType {
        let Some(world) = self.level() else {
            return OpenWaterType::Invalid;
        };

        let block_state = world.get_block_state(pos);
        let collision_shape = block_state.get_collision_shape_at(pos);

        if !block_state.is_air() && !(block_state.get_block() == &vanilla_blocks::LILY_PAD) {
            let fluid_state = block_state.get_fluid_state();
            if fluid_state.is_water() && fluid_state.is_source() && collision_shape.is_empty() {
                OpenWaterType::InsideWater
            } else {
                OpenWaterType::Invalid
            }
        } else {
            OpenWaterType::AboveWater
        }
    }

    /// `FishingHook.retrieve`: reels the hook in, pulling a hooked entity or
    /// landing a catch, and returns the damage the rod takes.
    pub fn retrieve(&self, rod: &ItemStack) -> i32 {
        let Some(owner) = self.player_owner() else {
            return 0;
        };
        let Some(player) = owner.cast::<Player>() else {
            return 0;
        };
        if self.should_stop_fishing(player) {
            return 0;
        }

        let mut damage = 0;
        let hooked = self.hook_state.lock().hooked_entity.clone();
        if let Some(hooked) = hooked {
            self.pull_entity(&hooked);
            // TODO: trigger FISHING_ROD_HOOKED once advancement criteria exist.
            self.broadcast_entity_event(EntityStatus::FishingRodReelIn);
            damage = if hooked.is_type::<ItemEntity>() {
                rod_damage::ITEM_ENTITY
            } else {
                rod_damage::DEFAULT
            };
        } else {
            let luck = {
                let state = self.hook_state.lock();
                (state.nibble > 0).then_some(state.luck)
            };
            if let Some(luck) = luck
                && let Some(world) = self.level()
            {
                let position = self.position();
                let table = &vanilla_loot_tables::GAMEPLAY_FISHING;
                let items = world.with_loot_random(Some(table), 0, |random| {
                    let mut context = LootContext::new(random)
                        .with_world(&world)
                        .with_origin(position)
                        .with_tool(rod)
                        .with_this_entity(entity_loot_ref(self, None))
                        .with_luck(luck as f32 + player.living().luck());
                    table.get_random_items(&mut context)
                });
                let items = match items {
                    Ok(items) => items,
                    Err(error) => {
                        log::error!("Failed to generate fishing loot: {error}");
                        return damage;
                    }
                };
                // TODO: trigger FISHING_ROD_HOOKED once advancement criteria exist.
                self.spawn_catch(items, &world, player);
                damage = rod_damage::CAUGHT;
            }
        }

        if self.on_ground() {
            damage = rod_damage::ON_GROUND;
        }
        self.set_removed(RemovalReason::Discarded);
        damage
    }

    /// `FishingHook.pullEntity`: pulls `entity` a tenth of the way to the owner.
    fn pull_entity(&self, entity: &SharedEntity) {
        if let Some(owner) = self.projectile().owner()
            && entity.can_simulate_movement()
        {
            let delta = (owner.position() - self.position()) * 0.1;
            entity.set_velocity(entity.velocity() + delta);
        }
    }

    /// Throws each caught item toward `player` with an experience orb, and
    /// counts caught fish.
    fn spawn_catch(&self, items: Vec<ItemStack>, world: &Arc<World>, player: &Player) {
        const SPEED: f64 = 0.1;
        const ARC: f64 = 0.08;
        for item_stack in items {
            let delta = player.position() - self.position();
            let velocity = DVec3::new(
                delta.x * SPEED,
                delta.y * SPEED + delta.length().sqrt() * ARC,
                delta.z * SPEED,
            );
            let is_fish = item_stack.item().has_tag(ItemTag::FISHES);
            world.spawn_item_with_velocity(self.position(), item_stack, velocity);
            let orb: SharedEntity = ExperienceOrbEntity::with_value(
                &vanilla_entities::EXPERIENCE_ORB,
                next_entity_id(),
                player.position() + DVec3::new(0.0, 0.5, 0.5),
                rand::random_range(1..=6),
                Arc::downgrade(world),
            );
            if let Err(error) = world.try_add_entity(orb) {
                log::error!("Failed to spawn experience orb: {error}");
            }
            if is_fish {
                player.award_custom_stat(&vanilla_custom_stats::FISH_CAUGHT);
            }
        }
    }

    /// Whether a flying hook has landed and should stop.
    fn should_stop(&self) -> bool {
        self.hook_state.lock().bobber_state == BobberState::Flying
            && (self.on_ground() || self.horizontal_collision())
    }

    /// Runs the bobber state machine; returns `false` when the tick ends here.
    fn tick_bobber(
        &self,
        world: &World,
        is_in_water: bool,
        pos: BlockPos,
        liquid_height: f32,
    ) -> bool {
        let bobber_state = self.hook_state.lock().bobber_state;
        match bobber_state {
            BobberState::Flying => {
                {
                    let mut state = self.hook_state.lock();
                    if state.hooked_entity.is_some() {
                        self.set_velocity(DVec3::ZERO);
                        state.bobber_state = BobberState::HookedInEntity;
                        return false;
                    }
                    if is_in_water {
                        self.set_velocity(self.velocity() * DVec3::new(0.3, 0.2, 0.3));
                        state.bobber_state = BobberState::Bobbing;
                        return false;
                    }
                }
                if !self.on_ground() {
                    let projectile = self.projectile();
                    if let Some(hit) = projectile.hit_result_on_move_vector() {
                        projectile.hit_target_or_deflect_self(&hit);
                    }
                }
                true
            }
            BobberState::HookedInEntity => {
                let hooked = self.hook_state.lock().hooked_entity.clone();
                let Some(hooked) = hooked else {
                    self.hook_state.lock().bobber_state = BobberState::Flying;
                    return false;
                };
                let same_world = hooked
                    .level()
                    .is_some_and(|hooked_world| world.key == hooked_world.key);
                if !hooked.is_removed() && hooked.can_interact_with_level() && same_world {
                    let position = hooked.position()
                        + DVec3::new(0.0, hooked.bounding_box().height() * 0.8, 0.0);
                    if let Err(error) = self.try_set_position(position) {
                        self.set_removed(RemovalReason::Discarded);
                        log::error!("Failed to set position of fishing hook: {error}");
                    }
                } else {
                    self.set_hooked_entity(None);
                    self.hook_state.lock().bobber_state = BobberState::Flying;
                }
                false
            }
            BobberState::Bobbing => {
                let mut state = self.hook_state.lock();
                let velocity = self.velocity();
                let mut force =
                    self.position().y + velocity.y - f64::from(pos.y()) - f64::from(liquid_height);
                // `Math.signum(0)` is 0, unlike Rust's.
                if force.abs() < 0.01 && force != 0.0 {
                    force += force.signum() * fishing::BOBBING_FORCE_NUDGE;
                }
                self.set_velocity(DVec3::new(
                    velocity.x * 0.9,
                    velocity.y - force * rng().random_range(0.0..0.2),
                    velocity.z * 0.9,
                ));

                if state.nibble <= 0 && state.time_until_hooked <= 0 {
                    state.open_water = true;
                } else {
                    state.open_water = state.open_water
                        && state.out_of_water_time < MAX_OUT_OF_WATER_TIME
                        && self.calculate_open_water(pos);
                }

                if is_in_water {
                    state.out_of_water_time = (state.out_of_water_time - 1).max(0);
                    if *self.entity_data.lock().fishing_hook.biting.get() {
                        let mut random = self.synchronized_random.lock();
                        let pull =
                            -0.1 * f64::from(random.next_f32()) * f64::from(random.next_f32());
                        self.set_velocity(self.velocity() + DVec3::new(0.0, pull, 0.0));
                    }
                    self.catching_fish(pos, &mut state);
                } else {
                    state.out_of_water_time =
                        (state.out_of_water_time + 1).min(MAX_OUT_OF_WATER_TIME);
                }
                true
            }
        }
    }

    /// A hook lying on the ground for a minute disappears; returns whether it did.
    fn tick_life(&self) -> bool {
        if !self.on_ground() {
            self.hook_state.lock().life = 0;
            return false;
        }
        let expired = {
            let mut state = self.hook_state.lock();
            state.life += 1;
            state.life >= fishing::MAX_LIFE_TICKS
        };
        if expired {
            self.set_removed(RemovalReason::Discarded);
        }
        expired
    }

    /// `FishingHook.tick` before `super.tick()`: reseeds the random the
    /// client mirrors.
    fn seed_synchronized_random(&self) {
        if let Some(world) = self.level() {
            let seed = self.uuid().as_u64_pair().1 as i64 ^ world.game_time();
            self.synchronized_random.lock().set_seed(seed);
        }
    }

    /// `FishingHook.tick`: seeds the synchronized random, runs `super`, then
    /// the hook's own state machine.
    fn entity_tick(&self) {
        self.seed_synchronized_random();
        projectile::tick(self);
        let Some(owner) = self.player_owner() else {
            self.set_removed(RemovalReason::Discarded);
            return;
        };
        let Some(player) = owner.cast::<Player>() else {
            return;
        };
        if self.should_stop_fishing(player) || self.tick_life() {
            return;
        }

        let Some(world) = self.level() else {
            return;
        };
        let pos = BlockPos::from(self.position());
        let fluid_state = world.get_block_state(pos).get_fluid_state();
        let liquid_height = if fluid_state.is_water() {
            get_height(&world, pos, fluid_state)
        } else {
            0.0
        };
        if !self.tick_bobber(&world, liquid_height > 0.0, pos, liquid_height) {
            return;
        }

        if !fluid_state.is_water()
            && !self.on_ground()
            && self.hook_state.lock().hooked_entity.is_none()
        {
            self.set_velocity(self.velocity() + DVec3::new(0.0, -self.default_gravity(), 0.0));
        }
        self.move_entity(MoverType::SelfMovement, self.velocity());
        self.apply_effects_from_blocks();
        self.projectile().update_rotation();
        if self.should_stop() {
            self.set_velocity(DVec3::ZERO);
        }
        self.set_velocity(self.velocity() * 0.92);
        self.set_old_position_to_current();
    }

    fn projectile_on_hit_entity(&self, target: &SharedEntity, location: DVec3) {
        projectile::on_hit_entity(self, target, location);
        self.set_hooked_entity(Some(Arc::clone(target)));
    }

    fn projectile_on_hit_block(&self, hit: &ClipHitResult) {
        projectile::on_hit_block(self, hit);
        // Vanilla scales by `HitResult.distanceTo`, which is the squared
        // distance.
        let distance_sqr = hit.location.distance_squared(self.position());
        self.set_velocity(vector::normalize(self.velocity()) * distance_sqr);
    }
}

impl ProjectileTable for FishingHookEntity {
    const PROJECTILE: ProjectileProps<Self> = ProjectileProps {
        can_hit_entity: |hook, target| {
            projectile::can_hit_entity(hook, target)
                || (target.is_alive() && target.is_type::<ItemEntity>())
        },
        on_hit_entity: Self::projectile_on_hit_entity,
        on_hit_block: Self::projectile_on_hit_block,
        should_bounce_on_world_border: |_| true,
        ..ProjectileProps::new()
    };
}

/// Collection of possible states the fishing bobber of the `FishingHookEntity` can take on.
/// Equivalent to Java's `FishingHook.FishHookState` (we renamed for clarity)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BobberState {
    Flying,
    HookedInEntity,
    Bobbing,
}

/// Collection of possible types associated with open water.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OpenWaterType {
    AboveWater,
    InsideWater,
    Invalid,
}

#[cfg(test)]
mod tests;
