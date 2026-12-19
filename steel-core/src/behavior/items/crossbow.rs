use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use glam::DVec3;

use steel_macros::item_behavior;
use steel_math::DEGREE_90;
use steel_registry::data_components::ChargedProjectiles;
use steel_registry::data_components::vanilla_components::CHARGED_PROJECTILES;
use steel_registry::enchantment_effect::CrossbowChargingSounds;
use steel_registry::item_stack::ItemStack;
use steel_registry::item_stack_template::ItemStackTemplate;
use steel_registry::items::ItemRef;
use steel_registry::sound_event::SoundEventRef;
use steel_registry::stat::vanilla_stat_types;
use steel_registry::vanilla_item_tags::ItemTag;
use steel_registry::{sound_events, vanilla_entities, vanilla_items};
use steel_utils::types::InteractionHand;
use steel_utils::{Downcast as _, TICKS_PER_SECOND};

use crate::behavior::item::{DEFAULT_USE_DURATION, ItemBehavior, ProjectileWeaponItem};
use crate::behavior::{InteractionResult, ItemUseAnimation, UseItemContext};
use crate::enchantment_helper;
use crate::entity::entities::{ArrowEntity, FireworkRocketEntity, SpectralArrowEntity};
use crate::entity::prelude::*;
use crate::entity::projectile::Projectile;
use crate::entity::projectile::arrow::AbstractArrow;
use crate::entity::{Living, LivingEntityRef, SharedEntity, next_entity_id};
use crate::player::Player;
use crate::world::World;

const CHARGE_DURATION_SECONDS: f32 = 1.25;
const DEFAULT_RANGE: i32 = 8;
const START_SOUND_PROGRESS: f32 = 0.2;
const MID_SOUND_PROGRESS: f32 = 0.5;
const FULL_CHARGE_PROGRESS: f32 = 1.0;
const MAX_POWER: f32 = 1.0;
const ARROW_POWER: f32 = 3.15;
const FIREWORK_POWER: f32 = 1.6;
const DEFAULT_DURABILITY_USE: i32 = 1;
const FIREWORK_DURABILITY_USE: i32 = 3;
const PROJECTILE_UNCERTAINTY: f32 = 1.0;
const FIRST_SHOT_PITCH: f32 = 1.0;
const SHOT_PITCH_RANDOM_RANGE: f32 = 0.5;
const SHOT_PITCH_RANDOM_BASE: f32 = 1.8;
const SHOT_PITCH_ODD_OFFSET: f32 = 0.63;
const SHOT_PITCH_EVEN_OFFSET: f32 = 0.43;
const END_LOAD_PITCH_RANDOM_RANGE: f32 = 0.5;
const END_LOAD_PITCH_RANDOM_BASE: f32 = 1.0;
const END_LOAD_PITCH_OFFSET: f32 = 0.2;
const DEFAULT_SOUND_VOLUME: f32 = 1.0;
const LOADING_SOUND_VOLUME: f32 = 0.5;
const DEFAULT_SOUND_PITCH: f32 = 1.0;
const FIREWORK_EYE_OFFSET: f64 = 0.15_f32 as f64;

static DEFAULT_CHARGING_SOUNDS: CrossbowChargingSounds = CrossbowChargingSounds {
    start: Some(&sound_events::ITEM_CROSSBOW_LOADING_START),
    mid: Some(&sound_events::ITEM_CROSSBOW_LOADING_MIDDLE),
    end: Some(&sound_events::ITEM_CROSSBOW_LOADING_END),
};

/// Vanilla keeps these flags as mutable fields on the shared item instance.
#[item_behavior(class = "CrossbowItem")]
pub struct CrossbowItem {
    #[json_arg(value)]
    start_sound_played: AtomicBool,
    #[json_arg(value)]
    mid_load_sound_played: AtomicBool,
}

impl CrossbowItem {
    /// Creates a crossbow item with the given loading sound flags.
    #[must_use]
    pub const fn new(start_sound_played: bool, mid_load_sound_played: bool) -> Self {
        Self {
            start_sound_played: AtomicBool::new(start_sound_played),
            mid_load_sound_played: AtomicBool::new(mid_load_sound_played),
        }
    }

    fn get_shooting_power(projectiles: &ChargedProjectiles) -> f32 {
        if projectiles
            .items()
            .iter()
            .any(|template| is_firework_rocket(template.item()))
        {
            FIREWORK_POWER
        } else {
            ARROW_POWER
        }
    }

    fn try_load_projectiles(&self, user: LivingEntityRef<'_>, stack: &mut ItemStack) -> bool {
        let Some(player) = user.entity().cast::<Player>() else {
            return false;
        };
        let Some((projectile, slot)) = player.get_ammo(stack) else {
            return false;
        };

        let drawn = self.draw(stack, &projectile, slot, player);
        if drawn.is_empty() {
            return false;
        }

        let mut templates = Vec::with_capacity(drawn.len().min(ChargedProjectiles::MAX_SIZE));
        for stack in &drawn {
            if templates.len() == ChargedProjectiles::MAX_SIZE {
                log::warn!("crossbow drew more projectiles than the charged-projectile limit");
                break;
            }
            match ItemStackTemplate::from_stack(stack) {
                Ok(template) => templates.push(template),
                Err(_) => log::warn!(
                    "crossbow dropped a projectile that cannot be persisted: {}",
                    stack.item().key
                ),
            }
        }
        let Ok(charged) = ChargedProjectiles::new(templates) else {
            return false;
        };

        stack.set(CHARGED_PROJECTILES, charged);
        true
    }

    fn perform_shooting(
        &self,
        world: &Arc<World>,
        player: &Arc<Player>,
        hand: InteractionHand,
        weapon: &mut ItemStack,
        power: f32,
    ) {
        let Some(charged) = weapon.get(CHARGED_PROJECTILES) else {
            return;
        };
        let projectiles: Vec<ItemStack> = charged
            .items()
            .iter()
            .map(ItemStackTemplate::create)
            .collect();
        weapon.set(CHARGED_PROJECTILES, ChargedProjectiles::empty());
        if projectiles.is_empty() {
            return;
        }

        let shooter: SharedEntity = Arc::<Player>::clone(player);
        self.shoot(
            world,
            player,
            &shooter,
            hand,
            weapon,
            &projectiles,
            power,
            PROJECTILE_UNCERTAINTY,
            true,
        );
        // TODO: Trigger SHOT_CROSSBOW once advancement criteria exist.
        // Read after shooting: a crossbow broken by this shot awards the stat to air.
        player.award_stat(&vanilla_stat_types::ITEM_USED, weapon.item());
    }

    fn get_shot_pitch(index: usize) -> f32 {
        if index == 0 {
            return FIRST_SHOT_PITCH;
        }

        let pitch_offset = if index % 2 == 1 {
            SHOT_PITCH_ODD_OFFSET
        } else {
            SHOT_PITCH_EVEN_OFFSET
        };
        random_pitch(
            SHOT_PITCH_RANDOM_RANGE,
            SHOT_PITCH_RANDOM_BASE,
            pitch_offset,
        )
    }

    fn reset_loading_sounds(&self) {
        self.start_sound_played.store(false, Ordering::Relaxed);
        self.mid_load_sound_played.store(false, Ordering::Relaxed);
    }
}

impl ItemBehavior for CrossbowItem {
    fn use_item(&self, context: &mut UseItemContext) -> InteractionResult {
        let mut weapon = context.inv.with_item(|item| item.clone());
        if let Some(power) = weapon
            .get(CHARGED_PROJECTILES)
            .filter(|charged| !charged.is_empty())
            .map(Self::get_shooting_power)
        {
            self.perform_shooting(
                context.world,
                context.player,
                context.hand,
                &mut weapon,
                power,
            );
            context.inv.with_item(|item| *item = weapon);
            return InteractionResult::Consume;
        }

        if context.player.get_ammo(&weapon).is_none() {
            return InteractionResult::Fail;
        }

        self.reset_loading_sounds();
        context.player.start_using_item(context.hand);
        InteractionResult::Consume
    }

    fn get_use_animation(&self, _stack: &ItemStack) -> ItemUseAnimation {
        ItemUseAnimation::Crossbow
    }

    fn get_use_duration(&self, _stack: &ItemStack, _user: &Living<'_>) -> i32 {
        DEFAULT_USE_DURATION
    }

    fn on_use_tick(
        &self,
        world: &Arc<World>,
        user: LivingEntityRef<'_>,
        stack: &mut ItemStack,
        ticks_remaining: i32,
    ) {
        let entity = user.entity();
        let charging_sounds = enchantment_helper::get_crossbow_charging_sounds(stack)
            .unwrap_or(&DEFAULT_CHARGING_SOUNDS);
        let charge_duration = get_charge_duration(stack);
        let progress = (self.get_use_duration(stack, &user.living()) - ticks_remaining) as f32
            / charge_duration as f32;

        // Separate comparisons: a zero charge duration yields NaN progress, which
        // must fail every check.
        if progress < START_SOUND_PROGRESS {
            self.reset_loading_sounds();
        }
        if progress >= START_SOUND_PROGRESS {
            play_loading_sound_once(
                &self.start_sound_played,
                world,
                entity,
                charging_sounds.start,
            );
        }
        if progress >= MID_SOUND_PROGRESS {
            play_loading_sound_once(
                &self.mid_load_sound_played,
                world,
                entity,
                charging_sounds.mid,
            );
        }

        if progress >= FULL_CHARGE_PROGRESS
            && !is_charged(stack)
            && self.try_load_projectiles(user, stack)
        {
            play_crossbow_sound(
                world,
                entity,
                charging_sounds.end,
                DEFAULT_SOUND_VOLUME,
                random_pitch(
                    END_LOAD_PITCH_RANDOM_RANGE,
                    END_LOAD_PITCH_RANDOM_BASE,
                    END_LOAD_PITCH_OFFSET,
                ),
            );
        }
    }

    fn release_using(
        &self,
        stack: &mut ItemStack,
        _world: &Arc<World>,
        user: LivingEntityRef<'_>,
        time_left: i32,
    ) -> bool {
        let time_held = self.get_use_duration(stack, &user.living()) - time_left;
        get_power_for_time(time_held, stack) >= MAX_POWER && is_charged(stack)
    }

    fn use_on_release(&self, stack: &ItemStack) -> bool {
        stack.is(&vanilla_items::CROSSBOW)
    }

    fn as_projectile_weapon(&self) -> Option<&dyn ProjectileWeaponItem> {
        Some(self)
    }
}

impl ProjectileWeaponItem for CrossbowItem {
    fn is_supported_held_ammo(&self, stack: &ItemStack) -> bool {
        stack.item().has_tag(ItemTag::ARROWS) || is_firework_rocket(stack.item())
    }

    fn get_default_projectile_range(&self) -> i32 {
        DEFAULT_RANGE
    }

    fn get_durability_use(&self, projectile: &ItemStack) -> i32 {
        if is_firework_rocket(projectile.item()) {
            FIREWORK_DURABILITY_USE
        } else {
            DEFAULT_DURABILITY_USE
        }
    }

    fn shoot_projectile(
        &self,
        shooter: &Player,
        projectile: &Projectile<'_>,
        index: usize,
        power: f32,
        uncertainty: f32,
        angle: f32,
    ) {
        projectile.shoot(get_shot_direction(shooter, angle), power, uncertainty);
        shooter.get_world().play_sound_at(
            &sound_events::ITEM_CROSSBOW_SHOOT,
            shooter.sound_source(),
            shooter.position(),
            DEFAULT_SOUND_VOLUME,
            Self::get_shot_pitch(index),
            None,
        );
    }

    fn create_projectile(
        &self,
        world: &Arc<World>,
        shooter: LivingEntityRef<'_>,
        weapon: &ItemStack,
        projectile: &mut ItemStack,
        is_crit: bool,
    ) -> Option<SharedEntity> {
        if is_firework_rocket(projectile.item()) {
            let shooter_entity = shooter.entity();
            let position = shooter_entity
                .position()
                .with_y(shooter_entity.eye_y() - FIREWORK_EYE_OFFSET);
            let rocket = FireworkRocketEntity::launched(
                &vanilla_entities::FIREWORK_ROCKET,
                next_entity_id(),
                position,
                Arc::downgrade(world),
                projectile.clone(),
            );
            rocket.projectile().set_owner(Some(shooter_entity));
            rocket.set_shot_at_angle(true);
            return Some(rocket);
        }

        let entity = self.create_arrow_projectile(world, shooter, weapon, projectile, is_crit)?;
        if let Some(arrow) = entity.downcast_ref::<ArrowEntity>() {
            set_crossbow_hit_sound(arrow);
        } else if let Some(arrow) = entity.downcast_ref::<SpectralArrowEntity>() {
            set_crossbow_hit_sound(arrow);
        }
        Some(entity)
    }
}

fn is_firework_rocket(item: ItemRef) -> bool {
    item.key == vanilla_items::FIREWORK_ROCKET.key
}

fn get_charge_duration(crossbow: &ItemStack) -> i32 {
    let duration =
        enchantment_helper::modify_crossbow_charging_time(crossbow, CHARGE_DURATION_SECONDS);
    (duration * TICKS_PER_SECOND as f32).floor() as i32
}

fn random_pitch(range: f32, base: f32, offset: f32) -> f32 {
    (rand::random::<f32>() * range + base).recip() + offset
}

fn get_power_for_time(time_held: i32, crossbow: &ItemStack) -> f32 {
    let power = time_held as f32 / get_charge_duration(crossbow) as f32;
    // Not `f32::min`: NaN (zero charge duration) must stay NaN.
    if power > MAX_POWER { MAX_POWER } else { power }
}

fn is_charged(stack: &ItemStack) -> bool {
    stack
        .get(CHARGED_PROJECTILES)
        .is_some_and(|projectiles| !projectiles.is_empty())
}

fn get_shot_direction(shooter: &Player, angle: f32) -> DVec3 {
    let (_, pitch) = shooter.rotation();
    let head_yaw = shooter.living().y_head_rot();
    let view = shooter.calculate_view_vector(pitch, head_yaw);
    let up = shooter.calculate_view_vector(pitch - DEGREE_90, head_yaw);
    let radians = f64::from(angle.to_radians());
    let (sin, cos) = radians.sin_cos();

    view * cos + up.cross(view) * sin + up * up.dot(view) * (1.0 - cos)
}

fn play_crossbow_sound(
    world: &Arc<World>,
    entity: &SharedEntity,
    sound: Option<SoundEventRef>,
    volume: f32,
    pitch: f32,
) {
    if let Some(sound) = sound {
        world.play_sound_at(
            sound,
            entity.sound_source(),
            entity.position(),
            volume,
            pitch,
            None,
        );
    }
}

fn set_crossbow_hit_sound(arrow: &impl AbstractArrow) {
    arrow
        .arrow_base()
        .set_sound_event(&sound_events::ITEM_CROSSBOW_HIT);
}

fn play_loading_sound_once(
    played: &AtomicBool,
    world: &Arc<World>,
    entity: &SharedEntity,
    sound: Option<SoundEventRef>,
) {
    if !played.swap(true, Ordering::Relaxed) {
        play_crossbow_sound(
            world,
            entity,
            sound,
            LOADING_SOUND_VOLUME,
            DEFAULT_SOUND_PITCH,
        );
    }
}
