//! Vanilla `AbstractCow`: what cows and mooshrooms share on top of `Animal`.

use steel_registry::cow_sound_variant::CowSoundVariant;
use steel_registry::item_stack::ItemStack;
use steel_registry::sound_event::SoundEventRef;
use steel_registry::vanilla_item_tags::ItemTag;
use steel_registry::{
    REGISTRY, TaggedRegistryExt, sound_events, vanilla_cow_sound_variants, vanilla_items,
};
use steel_utils::BlockPos;
use steel_utils::BlockStateId;
use steel_utils::types::InteractionHand;

use crate::behavior::{ITEM_BEHAVIORS, InteractionResult};
use crate::entity::DamageSource;
use crate::entity::ageable::AgeableProps;
use crate::entity::ai::goal::{
    BreedGoal, FloatGoal, FollowParentGoal, LookAtPlayerGoal, PanicGoal, RandomLookAroundGoal,
    TemptGoal, WaterAvoidingRandomStrollGoal,
};
use crate::entity::animal::AnimalProps;
use crate::entity::animal::{self, Parts};
use crate::entity::prelude::*;
use crate::entity::{EntityProps, LivingProps, MobBase, MobProps};
use crate::player::Player;
use crate::player::player_inventory::Prediction;

/// `AbstractCow`'s constructor chain: `Mob`'s constructor registers the cow
/// goals before `Animal`'s sets its malus.
pub fn construct(mob_base: &MobBase) {
    register_goals(mob_base);
    animal::construct(mob_base);
}

/// `AbstractCow.getSoundSet`: the classic cow sounds, unless a type picks others.
const CLASSIC_SOUNDS: &CowSoundVariant = &vanilla_cow_sound_variants::CLASSIC;
const STEP_SOUND_VOLUME: f32 = 0.15;

/// `AbstractCow`'s [`LivingProps::sound_volume`].
pub const fn sound_volume<E: Parts>(_: &E) -> f32 {
    0.4
}

/// `AbstractCow`'s [`LivingProps::hurt_sound`].
#[expect(
    clippy::unnecessary_wraps,
    reason = "the table entry fixes the signature"
)]
pub const fn hurt_sound<E: Parts>(_: &E, _: &DamageSource) -> Option<SoundEventRef> {
    Some(CLASSIC_SOUNDS.hurt_sound)
}

/// `AbstractCow`'s [`LivingProps::death_sound`].
#[expect(
    clippy::unnecessary_wraps,
    reason = "the table entry fixes the signature"
)]
pub const fn death_sound<E: Parts>(_: &E) -> Option<SoundEventRef> {
    Some(CLASSIC_SOUNDS.death_sound)
}

/// `AbstractCow`'s changes to the animal living defaults.
#[must_use]
pub const fn living_props<E: Parts>() -> LivingProps<E, AbstractCowLayer> {
    LivingProps {
        sound_volume: sound_volume::<E>,
        hurt_sound: hurt_sound::<E>,
        death_sound: death_sound::<E>,
        ..animal::living_props().inherited()
    }
}

/// `AbstractCow`'s [`MobProps::ambient_sound`].
#[expect(
    clippy::unnecessary_wraps,
    reason = "the table entry fixes the signature"
)]
pub const fn ambient_sound<E: Parts>(_: &E) -> Option<SoundEventRef> {
    Some(CLASSIC_SOUNDS.ambient_sound)
}

/// `AbstractCow`'s [`MobProps::mob_interact`].
pub fn mob_interact<E: Parts>(
    cow: &E,
    player: &Player,
    hand: InteractionHand,
) -> InteractionResult {
    if let Some(result) = milk(cow, player, hand) {
        return result;
    }
    animal::mob_interact(cow, player, hand)
}

/// `AbstractCow`'s changes to the animal mob defaults.
#[must_use]
pub const fn mob_props<E: Parts>() -> MobProps<E, AbstractCowLayer> {
    MobProps {
        ambient_sound: ambient_sound::<E>,
        mob_interact: mob_interact::<E>,
        ..animal::mob_props().inherited()
    }
}

/// `AbstractCow`'s [`EntityProps::play_step_sound`].
pub fn play_step_sound<E: Parts>(cow: &E, _: BlockPos, _: BlockStateId) {
    cow.play_sound(CLASSIC_SOUNDS.step_sound, STEP_SOUND_VOLUME, 1.0);
}

/// `AbstractCow`'s changes to the mob entity properties.
#[must_use]
pub const fn entity_props<E: Parts>() -> EntityProps<E, AbstractCowLayer> {
    EntityProps {
        play_step_sound: play_step_sound::<E>,
        ..animal::entity_props().inherited()
    }
}

/// `AbstractCow` overrides no ageable property.
#[must_use]
pub const fn ageable_props<E: Parts>() -> AgeableProps<E, AbstractCowLayer> {
    animal::ageable_props().inherited()
}

/// `AbstractCow` overrides no animal property.
#[must_use]
pub const fn animal_props<E: Parts>() -> AnimalProps<E, AbstractCowLayer> {
    AnimalProps::new().inherited()
}

/// `AbstractCow.isFood`.
#[must_use]
pub fn is_food(item_stack: &ItemStack) -> bool {
    REGISTRY
        .items
        .is_in_tag(item_stack.item(), ItemTag::COW_FOOD)
}

/// `AbstractCow.registerGoals`.
fn register_goals(mob_base: &MobBase) {
    let goal_selector = mob_base.goal_selector();
    goal_selector.add_goal(0, FloatGoal::new(mob_base));
    goal_selector.add_goal(1, PanicGoal::new(2.0));
    goal_selector.add_goal(2, BreedGoal::new(1.0));
    goal_selector.add_goal(3, TemptGoal::new(1.25, is_food, false));
    goal_selector.add_goal(4, FollowParentGoal::new(1.25));
    goal_selector.add_goal(5, WaterAvoidingRandomStrollGoal::new(1.0));
    goal_selector.add_goal(6, LookAtPlayerGoal::new(6.0));
    goal_selector.add_goal(7, RandomLookAroundGoal::new());
}

/// `AbstractCow.mobInteract` before `super`: an adult fills a bucket with milk.
fn milk<E: Parts>(cow: &E, player: &Player, hand: InteractionHand) -> Option<InteractionResult> {
    let holds_bucket = player
        .inventory
        .lock()
        .get_item_in_hand(hand)
        .is(&vanilla_items::BUCKET);
    if !holds_bucket || cow.animal().is_baby() {
        return None;
    }

    player.play_sound(&sound_events::ENTITY_COW_MILK, 1.0, 1.0);
    let has_infinite_materials = player.living().has_infinite_materials();
    let overflow = player.inventory.lock().apply_filled_result(
        hand,
        ITEM_BEHAVIORS.default_instance(&vanilla_items::MILK_BUCKET),
        has_infinite_materials,
        true,
    );
    if !overflow.is_empty() {
        let _ = player.drop_item(overflow, false, Prediction::Predicted);
    }
    Some(InteractionResult::Success)
}
