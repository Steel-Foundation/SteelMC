use std::sync::Arc;

use glam::DVec3;

use steel_macros::item_behavior;
use steel_protocol::packets::game::SoundSource;
use steel_registry::item_stack::ItemStack;
use steel_registry::sound_event::SoundEventRef;
use steel_registry::sound_events;
use steel_registry::stat::vanilla_stat_types;
use steel_utils::types::InteractionHand;

use crate::behavior::item::{DEFAULT_USE_DURATION, ItemBehavior};
use crate::behavior::{InteractionResult, ItemUseAnimation, UseItemContext};
use crate::enchantment_helper;
use crate::entity::entities::ThrownTridentEntity;
use crate::entity::prelude::*;
use crate::entity::projectile::arrow::AbstractArrow as _;
use crate::entity::projectile::{ArrowPickup, spawn_projectile};
use crate::entity::{AsEntity as _, Living, LivingEntityRef, SharedEntity, next_entity_id};
use crate::physics::MoverType;
use crate::player::Player;
use crate::world::World;

const THROW_THRESHOLD_TIME: i32 = 10;

const PROJECTILE_SHOOT_POWER: f32 = 2.5;
const PROJECTILE_UNCERTAINTY: f32 = 1.0;

const SPIN_ATTACK_DURATION: i32 = 20;
const SPIN_ATTACK_DAMAGE: f32 = 8.0;
const SPIN_ATTACK_GROUND_LIFT: f32 = 1.199_999_9;

/// Trident item behavior.
// TODO: Implement the `ProjectileItem` dispenser dispatch.
#[item_behavior(class = "TridentItem")]
pub struct TridentItem;

impl ItemBehavior for TridentItem {
    fn use_item(&self, context: &mut UseItemContext) -> InteractionResult {
        let (will_break, spin_attack_strength) = context.inv.with_item(|item| {
            (
                item.next_damage_will_break(),
                enchantment_helper::get_trident_spin_attack_strength(item),
            )
        });
        if will_break {
            return InteractionResult::Fail;
        }

        if spin_attack_strength > 0.0 && !context.player.is_in_water_or_rain() {
            return InteractionResult::Fail;
        }

        context.player.start_using_item(context.hand);
        InteractionResult::Consume
    }

    fn get_use_animation(&self, _stack: &ItemStack) -> ItemUseAnimation {
        ItemUseAnimation::Trident
    }

    fn get_use_duration(&self, _stack: &ItemStack, _user: &Living<'_>) -> i32 {
        DEFAULT_USE_DURATION
    }

    fn release_using(
        &self,
        stack: &mut ItemStack,
        world: &Arc<World>,
        user: LivingEntityRef<'_>,
        time_left: i32,
    ) -> bool {
        let owner = user.entity();
        let Some(player) = owner.cast::<Player>() else {
            return false;
        };
        let time_held = self.get_use_duration(stack, &user.living()) - time_left;
        if time_held < THROW_THRESHOLD_TIME {
            return false;
        }

        let riptide_strength = enchantment_helper::get_trident_spin_attack_strength(stack);
        let can_riptide = player.is_in_water_or_rain() && !player.is_passenger();
        if riptide_strength > 0.0 && !can_riptide {
            return false;
        }

        if stack.next_damage_will_break() {
            return false;
        }

        let sound = enchantment_helper::get_trident_sound(stack)
            .unwrap_or(&sound_events::ITEM_TRIDENT_THROW);
        player.award_stat(&vanilla_stat_types::ITEM_USED, stack.item());
        stack.hurt_without_breaking(1, player.has_infinite_materials());

        if riptide_strength == 0.0 {
            spawn_thrown_trident(stack, world, player, owner, sound);
        } else if riptide_strength > 0.0 {
            let hand = player
                .active_item_use_hand()
                .unwrap_or(InteractionHand::MainHand);
            start_riptide(stack, world, player, hand, riptide_strength, sound);
        } else {
            return false;
        }

        true
    }
}

fn spawn_thrown_trident(
    stack: &mut ItemStack,
    world: &Arc<World>,
    player: &Player,
    owner: &SharedEntity,
    sound: SoundEventRef,
) {
    let has_infinite_materials = player.has_infinite_materials();
    let mut thrown_item = stack.consume_and_return(1, has_infinite_materials);
    let trident = ThrownTridentEntity::from_owner(
        next_entity_id(),
        Arc::downgrade(world),
        &mut thrown_item,
        owner,
    );
    let spawn_position = trident.position();
    if has_infinite_materials {
        trident.arrow_base().set_pickup(ArrowPickup::CreativeOnly);
    }

    let projectile: SharedEntity = trident;
    let _ = spawn_projectile(world, projectile, &mut thrown_item, |projectile| {
        let (yaw, pitch) = player.rotation();
        projectile.shoot_from_rotation(
            player.as_entity(),
            pitch,
            yaw,
            0.0,
            PROJECTILE_SHOOT_POWER,
            PROJECTILE_UNCERTAINTY,
        );
    });

    world.play_sound_at(sound, SoundSource::Players, spawn_position, 1.0, 1.0, None);
}

fn start_riptide(
    stack: &ItemStack,
    world: &Arc<World>,
    player: &Player,
    hand: InteractionHand,
    riptide_strength: f32,
    sound: SoundEventRef,
) {
    let look = player.look_angle().as_vec3();
    let push = look * (riptide_strength / look.length());
    player.push_impulse(push.as_dvec3());
    player
        .living()
        .start_auto_spin_attack(SPIN_ATTACK_DURATION, SPIN_ATTACK_DAMAGE, stack, hand);
    if player.on_ground() {
        let _ = player.move_entity(
            MoverType::SelfMovement,
            DVec3::new(0.0, f64::from(SPIN_ATTACK_GROUND_LIFT), 0.0),
        );
    }

    world.play_sound_at(
        sound,
        SoundSource::Players,
        player.position(),
        1.0,
        1.0,
        None,
    );
}
