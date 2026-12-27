use std::sync::Arc;

use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;

use steel_registry::entity_type::EntityTypeRef;
use steel_registry::vanilla_entity_data::VanillaEntityData;
use steel_utils::locks::SyncMutex;
use steel_utils::nbt::NbtValueInput as _;
use steel_utils::types::Difficulty;
use steel_utils::{DowncastType, DowncastTypeKey};

use crate::entity::component::Component;
use crate::entity::prelude::*;
use crate::entity::registry::ENTITIES;
use crate::entity::{Ageable, Entity, Mob, RemovalReason, SharedEntity, start_riding_entities};
use crate::inventory::equipment::EquipmentSlot;
use crate::world::World;

/// Finalizes a freshly converted mob.
pub type AfterConversion<'a> = dyn Fn(&Mob<'_>) + 'a;

/// Controls which state a converted mob inherits.
/// Team membership is not transferred yet. Steel entities have no scoreboard team.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConversionParams {
    /// Whether to replace or split the source mob.
    pub conversion_type: ConversionType,
    /// Whether to copy equipped items and their drop chances.
    pub keep_equipment: bool,
    /// Whether to copy the source mob's loot-pickup setting.
    pub preserve_can_pick_up_loot: bool,
}

impl ConversionParams {
    /// Creates parameters for replacing the source mob.
    #[must_use]
    pub const fn single(keep_equipment: bool, preserve_can_pick_up_loot: bool) -> Self {
        Self {
            conversion_type: ConversionType::Single,
            keep_equipment,
            preserve_can_pick_up_loot,
        }
    }
}

/// How conversion handles the source mob.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConversionType {
    /// The converted mob replaces the original in place (`SINGLE`).
    Single,
    /// Spawns a separate mob and keeps the source, as with slime splits.
    SplitOnDeath,
}

impl ConversionType {
    /// Whether conversion discards the source mob.
    #[must_use]
    pub const fn should_discard_after_conversion(self) -> bool {
        matches!(self, Self::Single)
    }

    fn convert(self, from: &Mob<'_>, to: &SharedEntity, params: ConversionParams) {
        let Some(to_mob) = to.cast::<Mob<'_>>() else {
            log::error!(
                "cannot convert {} to {}: created entity is not a mob",
                from.entity_type().key,
                to.entity_type().key
            );
            return;
        };
        match self {
            Self::Single => convert_single(from, &to_mob, to, params),
            Self::SplitOnDeath => convert_split_on_death(from, &to_mob, params),
        }
    }
}

const INACTIVE_TIME: i32 = -1;
const DEFAULT_AFFLICTION_TIME: i32 = 0;

/// A synchronized conversion flag addressed through an entity data layer.
#[derive(Clone, Copy)]
pub struct ConversionId {
    get: fn(&dyn VanillaEntityData) -> bool,
    set: fn(&mut dyn VanillaEntityData, bool),
}

impl ConversionId {
    /// Builds a conversion flag from a layer getter and setter.
    #[must_use]
    pub const fn new(
        get: fn(&dyn VanillaEntityData) -> bool,
        set: fn(&mut dyn VanillaEntityData, bool),
    ) -> Self {
        Self { get, set }
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct ConversionTimers {
    affliction_time: i32,
    conversion_time: i32,
}

/// Affliction and conversion timers for a mob that changes type.
pub struct ConversionTracker {
    conversion_id: ConversionId,
    converts_to: EntityTypeRef,
    conversion_sound: i32,
    is_afflicted: fn(&Mob<'_>) -> bool,
    affliction_time_tag: &'static str,
    total_affliction_time: i32,
    conversion_time_tag: &'static str,
    total_conversion_time: i32,
    post_conversion_step: Option<fn(&Mob<'_>, &Arc<World>)>,
    timers: SyncMutex<ConversionTimers>,
}

// SAFETY: The key is owned by Steel and uniquely identifies this component.
unsafe impl DowncastType for ConversionTracker {
    const TYPE_KEY: DowncastTypeKey =
        DowncastTypeKey::new("steel:entity_component/conversion_tracker");
}

impl ConversionTracker {
    /// Configures the affliction threshold, conversion duration and post-conversion action.
    #[must_use]
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors the vanilla ConversionTracker constructor"
    )]
    pub const fn new(
        conversion_id: ConversionId,
        converts_to: EntityTypeRef,
        conversion_sound: i32,
        is_afflicted: fn(&Mob<'_>) -> bool,
        affliction_time_tag: &'static str,
        total_affliction_time: i32,
        conversion_time_tag: &'static str,
        total_conversion_time: i32,
        post_conversion_step: Option<fn(&Mob<'_>, &Arc<World>)>,
    ) -> Self {
        Self {
            conversion_id,
            converts_to,
            conversion_sound,
            is_afflicted,
            affliction_time_tag,
            total_affliction_time,
            conversion_time_tag,
            total_conversion_time,
            post_conversion_step,
            timers: SyncMutex::new(ConversionTimers {
                affliction_time: 0,
                conversion_time: 0,
            }),
        }
    }

    /// Accumulates affliction until conversion begins and cancels it when affliction ends.
    pub fn tick(&self, mob: &Mob<'_>) {
        let Some(world) = mob.level() else {
            return;
        };
        if !mob.is_alive() || mob.is_no_ai() {
            return;
        }

        if (self.is_afflicted)(mob) {
            if self.is_converting(mob) {
                let conversion_time = {
                    let mut timers = self.timers.lock();
                    timers.conversion_time -= 1;
                    timers.conversion_time
                };
                if conversion_time < 0 {
                    self.do_conversion(mob, &world);
                }
            } else {
                let affliction_time = {
                    let mut timers = self.timers.lock();
                    timers.affliction_time += 1;
                    timers.affliction_time
                };
                if affliction_time >= self.total_affliction_time {
                    self.start_conversion(mob, self.total_conversion_time);
                }
            }
        } else {
            self.set_affliction_time(INACTIVE_TIME);
            self.set_converting(mob, false);
        }
    }

    /// Returns the synced conversion flag.
    #[must_use]
    pub fn is_converting(&self, mob: &Mob<'_>) -> bool {
        let Some(synced) = mob.synced_data() else {
            return false;
        };
        let data = synced.lock_data();
        (self.conversion_id.get)(&*data)
    }

    fn set_converting(&self, mob: &Mob<'_>, converting: bool) {
        let Some(synced) = mob.synced_data() else {
            return;
        };
        let mut data = synced.lock_data();
        (self.conversion_id.set)(&mut *data, converting);
    }

    fn do_conversion(&self, mob: &Mob<'_>, world: &Arc<World>) {
        let post_conversion_step = self.post_conversion_step;
        let conversion_sound = self.conversion_sound;
        let after_conversion = move |converted: &Mob<'_>| {
            if let Some(post_conversion_step) = post_conversion_step {
                post_conversion_step(converted, world);
            }
            if !converted.is_silent() {
                world.level_event(conversion_sound, converted.block_position(), 0, None);
            }
        };
        mob.convert_to(
            self.converts_to,
            ConversionParams::single(true, true),
            Some(&after_conversion),
        );
    }

    /// Starts the conversion countdown and sets the synced flag.
    pub fn start_conversion(&self, mob: &Mob<'_>, conversion_time: i32) {
        self.set_conversion_time(conversion_time);
        self.set_converting(mob, true);
    }

    /// Overrides accumulated affliction time without starting conversion.
    pub fn set_affliction_time(&self, affliction_time: i32) {
        self.timers.lock().affliction_time = affliction_time;
    }

    /// Overrides remaining conversion time without changing the synced flag.
    pub fn set_conversion_time(&self, conversion_time: i32) {
        self.timers.lock().conversion_time = conversion_time;
    }
}

impl Component for ConversionTracker {
    /// Inactive timers are written as `-1`.
    fn save(&self, owner: &dyn Entity, nbt: &mut NbtCompound) {
        let Some(mob) = owner.cast::<Mob<'_>>() else {
            debug_assert!(false, "entity with ConversionTracker must be a mob");
            return;
        };
        let timers = *self.timers.lock();
        nbt.insert(
            self.conversion_time_tag,
            if self.is_converting(&mob) {
                timers.conversion_time
            } else {
                INACTIVE_TIME
            },
        );
        nbt.insert(
            self.affliction_time_tag,
            if (self.is_afflicted)(&mob) {
                timers.affliction_time
            } else {
                INACTIVE_TIME
            },
        );
    }

    fn load(&self, owner: &dyn Entity, nbt: BorrowedNbtCompoundView<'_, '_>) {
        let Some(mob) = owner.cast::<Mob<'_>>() else {
            debug_assert!(false, "entity with ConversionTracker must be a mob");
            return;
        };
        self.set_affliction_time(
            nbt.int_value(self.affliction_time_tag)
                .unwrap_or(DEFAULT_AFFLICTION_TIME),
        );
        match nbt
            .int_value(self.conversion_time_tag)
            .unwrap_or(INACTIVE_TIME)
        {
            INACTIVE_TIME => self.set_converting(&mob, false),
            conversion_time => self.start_conversion(&mob, conversion_time),
        }
    }
}

/// Unlike vanilla, inserts the new mob before transferring state so
/// rejected insertions leave the source, passengers, and leash untouched.
pub(crate) fn convert_to(
    from: &Mob<'_>,
    entity_type: EntityTypeRef,
    params: ConversionParams,
    after_conversion: Option<&AfterConversion<'_>>,
) -> Option<SharedEntity> {
    if from.is_removed() {
        return None;
    }
    let world = from.level()?;
    // TODO: Check feature flags once supported cause currently only checks difficulty
    if !entity_type.allowed_in_peaceful && world.difficulty() == Difficulty::Peaceful {
        return None;
    }
    let Some(to) = ENTITIES.create(entity_type, from.position(), Arc::downgrade(&world)) else {
        log::warn!(
            "cannot convert {} to {}: no entity factory is registered",
            from.entity_type().key,
            entity_type.key
        );
        return None;
    };
    let Some(to_mob) = to.cast::<Mob<'_>>() else {
        log::error!(
            "cannot convert {} to {}: created entity is not a mob",
            from.entity_type().key,
            entity_type.key
        );
        return None;
    };

    if let Err(error) = world.try_add_entity(Arc::clone(&to)) {
        log::error!(
            "failed to add converted {} for {}: {error}",
            to_mob.entity_type().key,
            from.entity_type().key
        );
        return None;
    }

    params.conversion_type.convert(from, &to, params);
    if let Some(after_conversion) = after_conversion {
        after_conversion(&to_mob);
    }

    if params.conversion_type.should_discard_after_conversion() {
        from.set_removed(RemovalReason::Discarded);
    }
    Some(to)
}

fn convert_single(from: &Mob<'_>, to: &Mob<'_>, to_arc: &SharedEntity, params: ConversionParams) {
    let root_passenger = from.first_passenger();

    copy_position(from.entity(), to.entity());
    to.set_velocity(from.velocity());

    if let Some(root_passenger) = root_passenger {
        root_passenger.stop_riding();
        root_passenger.base().set_boarding_cooldown(0);

        for passenger in to_arc.passengers() {
            passenger.stop_riding();
            passenger.set_removed(RemovalReason::Discarded);
        }

        start_riding_entities(&root_passenger, to_arc, false);
    }

    if let Some(vehicle) = from.vehicle() {
        from.stop_riding();
        start_riding_entities(to_arc, &vehicle, false);
    }

    if params.keep_equipment {
        for slot in EquipmentSlot::ALL {
            let stack = from.living_base().equipment().lock().take(slot);
            if !stack.is_empty() {
                to.living_base().equipment().lock().set(slot, stack);
                to.set_equipment_drop_chance(slot, from.equipment_drop_chance(slot));
            }
        }
    }

    to.set_fall_distance(from.fall_distance());
    to.set_fall_flying(from.is_fall_flying());

    // Vanilla copies only the timer, not the remembered player.
    to.set_last_hurt_by_player_memory_time(from.last_hurt_by_player_memory_time());
    // TODO: Copy vanilla `hurtTime` once Steel supports the hurt-flash counter.

    to.set_y_body_rot(from.y_body_rot());
    to.set_on_ground(from.on_ground());
    if let Some(bed_position) = from.sleeping_pos() {
        to.set_sleeping_pos(bed_position);
    }
    if let Some(leash_holder) = from.leashable().leash_holder() {
        to.leashable().set_leashed_to(&leash_holder);
    }

    convert_common(from, to, params);
}

fn convert_split_on_death(from: &Mob<'_>, to: &Mob<'_>, params: ConversionParams) {
    if let Some(root_passenger) = from.first_passenger() {
        root_passenger.stop_riding();
    }
    if from.leashable().leash_holder().is_some() {
        from.leashable().drop_leash();
    }

    convert_common(from, to, params);
}

fn convert_common(from: &Mob<'_>, to: &Mob<'_>, params: ConversionParams) {
    to.set_absorption_amount(from.living_base().absorption_amount());

    for effect in from.active_mob_effects() {
        // Re-adding effects reruns `onEffectStarted`, granting fresh absorption
        // hearts after the amount copied above, as in vanilla.
        to.add_mob_effect(effect);
    }

    let to_ageable = Ageable::of(to.as_entity());
    if from.is_baby()
        && let Some(to_ageable) = to_ageable
    {
        to_ageable.set_baby(true);
    }

    if let (Some(old_ageable), Some(converted_ageable)) =
        (Ageable::of(from.as_entity()), to_ageable)
    {
        converted_ageable.set_age(old_ageable.age());
        converted_ageable.copy_forced_growth_from(&old_ageable);
    }

    // The vanilla `ANGRY_AT` memory copy awaits the Brain foundation.

    if params.preserve_can_pick_up_loot {
        to.set_can_pick_up_loot(from.can_pick_up_loot());
    }

    to.set_left_handed(from.is_left_handed());
    to.set_no_ai(from.is_no_ai());
    if from.is_persistence_required() {
        to.set_persistence_required();
    }

    to.set_custom_name_visible(from.is_custom_name_visible());
    if let Some(data) = to.synced_data() {
        data.set_base_on_fire_flag(from.is_on_fire() || to.has_visual_fire());
    }
    to.set_invulnerable(from.is_invulnerable());
    to.set_invulnerable_time(from.invulnerable_time());
    to.set_no_gravity(from.is_no_gravity());
    to.set_portal_cooldown(from.portal_cooldown());
    to.set_silent(from.is_silent());
    for tag in from.tags() {
        to.add_tag(tag);
    }

    to.set_custom_name(from.custom_name());
    to.set_custom_data(from.custom_data());

    // Zombie door-breaking state belongs in the concrete conversion callback.
}

fn copy_position(from: &dyn Entity, to: &dyn Entity) {
    if let Err(error) = to.try_set_position(from.position()) {
        log::warn!(
            "failed to copy conversion position {} to {}: {error}",
            from.entity_type().key,
            to.entity_type().key
        );
    }
    to.set_rotation(from.rotation());
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::io::Cursor;
    use std::sync::Arc;

    use glam::DVec3;
    use simdnbt::borrow::read_compound;
    use simdnbt::owned::NbtCompound;
    use text_components::TextComponent;

    use steel_registry::item_stack::ItemStack;
    use steel_registry::{
        init_vanilla_registry, level_events, vanilla_attributes, vanilla_entities, vanilla_items,
        vanilla_mob_effects,
    };
    use steel_utils::Downcast as _;
    use steel_utils::Identifier;
    use steel_utils::types::Difficulty;

    use super::{ConversionId, ConversionParams, ConversionTracker, ConversionType, INACTIVE_TIME};
    use crate::behavior::init_behaviors;
    use crate::entity::attribute::{AttributeModifier, AttributeModifierOperation};
    use crate::entity::component::Component as _;
    use crate::entity::entities::PigEntity;
    use crate::entity::mob_effect::ABSORPTION_PER_LEVEL;
    use crate::entity::prelude::*;
    use crate::entity::{
        Ageable, Mob, MobEffectInstance, SharedEntity, init_entities, next_entity_id,
    };
    use crate::inventory::equipment::EquipmentSlot;
    use crate::test_support::{TestWorld, fresh_loaded_test_world};
    use crate::world::World;

    fn conversion_world() -> TestWorld {
        fresh_loaded_test_world("conversion")
    }

    fn add_pig(world: &Arc<World>) -> SharedEntity {
        let pig: SharedEntity = PigEntity::new(
            &vanilla_entities::PIG,
            next_entity_id(),
            DVec3::new(1.0, 64.0, 1.0),
            Arc::downgrade(world),
        );
        world
            .try_add_entity(Arc::clone(&pig))
            .expect("test pig should attach to the loaded chunk");
        pig
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one fixture asserts every field SINGLE conversion transfers"
    )]
    fn single_conversion_transfers_shared_state_and_discards_source() {
        init_vanilla_registry();
        init_entities();
        init_behaviors();
        let world_fixture = conversion_world();
        let pig = add_pig(&world_fixture.world);
        let pig_mob = pig.cast::<Mob<'_>>().expect("pig is a mob");

        pig_mob.set_rotation((45.0, -10.0));
        pig_mob.set_velocity(DVec3::new(0.5, 0.0, -0.25));
        pig_mob.set_fall_distance(2.25);
        pig_mob.set_on_ground(true);
        pig_mob.set_left_handed(true);
        pig_mob.set_no_ai(true);
        pig_mob.set_persistence_required();
        pig_mob.set_custom_name(Some(TextComponent::plain("converted")));
        pig_mob.set_custom_name_visible(true);
        pig_mob.set_invulnerable(true);
        pig_mob.set_invulnerable_time(13);
        pig_mob.set_no_gravity(true);
        pig_mob.set_portal_cooldown(7);
        pig_mob.set_silent(true);
        pig_mob.add_tag("audit_tag".to_owned());
        pig_mob.set_can_pick_up_loot(true);
        pig_mob.set_last_hurt_by_player(uuid::Uuid::from_u128(1), 60);
        pig_mob.attributes().lock().add_modifier(
            vanilla_attributes::MAX_ABSORPTION,
            AttributeModifier {
                id: Identifier::vanilla_static("conversion_test_absorption"),
                amount: 10.0,
                operation: AttributeModifierOperation::AddValue,
            },
            true,
        );
        pig_mob.add_mob_effect(MobEffectInstance::new(vanilla_mob_effects::SPEED, 1));
        pig_mob.add_mob_effect(MobEffectInstance::new(vanilla_mob_effects::ABSORPTION, 1));
        pig_mob.set_absorption_amount(3.5);
        assert_eq!(
            pig_mob.living_base().absorption_amount(),
            3.5,
            "the source pig should hold its absorption before conversion"
        );
        pig_mob.set_equipment_drop_chance(EquipmentSlot::Head, 0.5);
        pig_mob.living_base().equipment().lock().set(
            EquipmentSlot::Head,
            ItemStack::new(&vanilla_items::IRON_HELMET),
        );
        let pig_ageable = Ageable::of(pig.as_ref()).expect("pig is ageable");
        // Feeding a baby credits forced growth: one second is 20 ticks.
        pig_ageable.set_age(-24_020);
        pig_ageable.age_up(1, true);
        pig_ageable.set_age(-24_000);

        let cow = pig
            .downcast_ref::<PigEntity>()
            .expect("pig is concrete")
            .mob()
            .convert_to(
                &vanilla_entities::COW,
                ConversionParams::single(true, true),
                None,
            )
            .expect("pig should convert to cow");

        assert_eq!(cow.entity_type(), &vanilla_entities::COW);
        assert!(pig.is_removed(), "single conversion discards the source");
        assert!(
            world_fixture.world.get_entity_by_id(cow.id()).is_some(),
            "the converted mob joins the world"
        );
        assert_eq!(cow.position(), DVec3::new(1.0, 64.0, 1.0));
        assert_eq!(cow.rotation(), (45.0, -10.0));
        assert_eq!(cow.velocity(), DVec3::new(0.5, 0.0, -0.25));
        assert_eq!(cow.fall_distance(), 2.25);
        assert!(cow.on_ground());

        let cow_mob = cow.cast::<Mob<'_>>().expect("cow is a mob");
        assert!(cow_mob.is_left_handed());
        assert!(cow_mob.is_no_ai());
        assert!(cow_mob.is_persistence_required());
        assert_eq!(
            cow_mob.custom_name(),
            Some(TextComponent::plain("converted"))
        );
        assert!(cow_mob.is_custom_name_visible());
        assert!(cow_mob.is_invulnerable());
        assert_eq!(cow_mob.invulnerable_time(), 13);
        assert!(cow_mob.is_no_gravity());
        assert_eq!(cow_mob.portal_cooldown(), 7);
        assert!(cow_mob.is_silent());
        assert!(cow_mob.tags().contains(&"audit_tag".to_owned()));
        assert!(cow_mob.can_pick_up_loot());
        assert_eq!(cow_mob.last_hurt_by_player_memory_time(), 60);
        assert_eq!(
            cow_mob.last_hurt_by_player_uuid(),
            None,
            "vanilla copies the memory timer but not the player"
        );
        assert_eq!(
            cow_mob.living_base().absorption_amount(),
            ABSORPTION_PER_LEVEL * 2.0,
            "the re-added absorption effect must grant its onEffectStarted hearts"
        );
        let effects = cow_mob.active_mob_effects();
        assert!(effects.contains(&MobEffectInstance::new(vanilla_mob_effects::SPEED, 1)));
        assert!(effects.contains(&MobEffectInstance::new(vanilla_mob_effects::ABSORPTION, 1)));
        assert_eq!(cow_mob.equipment_drop_chance(EquipmentSlot::Head), 0.5);
        assert_eq!(
            cow_mob.equipment_in_slot(EquipmentSlot::Head).item().key,
            vanilla_items::IRON_HELMET.key
        );

        let cow_ageable = Ageable::of(cow.as_ref()).expect("cow is ageable");
        assert!(cow_ageable.is_baby());
        assert_eq!(cow_ageable.age(), -24_000);
        assert_eq!(cow_ageable.forced_age(), 20);
        assert_eq!(cow_ageable.forced_age_timer(), 40);
    }

    #[test]
    fn single_conversion_reboards_the_root_passenger() {
        init_vanilla_registry();
        init_entities();
        let world_fixture = conversion_world();
        let world = &world_fixture.world;
        let pig = add_pig(world);
        let passenger = add_pig(world);
        assert!(
            passenger.start_riding(&pig, false),
            "passenger should ride the pig"
        );
        assert_eq!(pig.first_passenger().map(|p| p.id()), Some(passenger.id()));

        let cow = pig
            .downcast_ref::<PigEntity>()
            .expect("pig is concrete")
            .mob()
            .convert_to(
                &vanilla_entities::COW,
                ConversionParams::single(false, false),
                None,
            )
            .expect("pig should convert to cow");

        assert_eq!(
            cow.first_passenger().map(|p| p.id()),
            Some(passenger.id()),
            "the root passenger reboards the converted mob"
        );
        assert!(!passenger.is_removed(), "the passenger survives conversion");
        assert!(pig.is_removed());
    }

    #[test]
    fn single_conversion_moves_equipment_before_the_callback() {
        init_vanilla_registry();
        init_entities();
        let world_fixture = conversion_world();
        let pig = add_pig(&world_fixture.world);
        let pig_mob = pig.cast::<Mob<'_>>().expect("pig is a mob");
        pig_mob.living_base().equipment().lock().set(
            EquipmentSlot::Head,
            ItemStack::new(&vanilla_items::IRON_HELMET),
        );
        let after_conversion = |converted: &Mob<'_>| {
            assert!(pig_mob.equipment_in_slot(EquipmentSlot::Head).is_empty());
            assert_eq!(
                converted.equipment_in_slot(EquipmentSlot::Head).item().key,
                vanilla_items::IRON_HELMET.key,
            );
        };

        let converted = pig
            .downcast_ref::<PigEntity>()
            .expect("pig is concrete")
            .mob()
            .convert_to(
                &vanilla_entities::COW,
                ConversionParams::single(true, false),
                Some(&after_conversion),
            );
        assert!(converted.is_some());
    }

    #[test]
    fn split_on_death_conversion_keeps_the_source_living() {
        init_vanilla_registry();
        init_entities();
        let world_fixture = conversion_world();
        let world = &world_fixture.world;
        let pig = add_pig(world);

        let cow = pig
            .downcast_ref::<PigEntity>()
            .expect("pig is concrete")
            .mob()
            .convert_to(
                &vanilla_entities::COW,
                ConversionParams {
                    conversion_type: ConversionType::SplitOnDeath,
                    keep_equipment: false,
                    preserve_can_pick_up_loot: false,
                },
                None,
            )
            .expect("split conversion should create the cow");

        assert_eq!(cow.entity_type(), &vanilla_entities::COW);
        assert!(world.get_entity_by_id(cow.id()).is_some());
        assert!(!pig.is_removed(), "split-on-death keeps the source living");
    }

    #[test]
    fn convert_to_fails_without_a_registered_factory() {
        init_vanilla_registry();
        init_entities();
        let world_fixture = conversion_world();
        let world = &world_fixture.world;
        let pig = add_pig(world);

        let converted = pig
            .downcast_ref::<PigEntity>()
            .expect("pig is concrete")
            .mob()
            .convert_to(
                &vanilla_entities::AXOLOTL,
                ConversionParams::single(true, true),
                None,
            );

        assert!(
            converted.is_none(),
            "no axolotl factory is registered, so conversion cannot happen"
        );
        assert!(
            !pig.is_removed(),
            "failed conversions leave the source untouched"
        );
    }

    #[test]
    fn refused_conversion_keeps_the_source_passenger_mounted() {
        init_vanilla_registry();
        init_entities();
        let world_fixture = conversion_world();
        let world = &world_fixture.world;
        let source = add_pig(world);
        let passenger = add_pig(world);
        assert!(
            passenger.start_riding(&source, false),
            "the passenger should ride the source"
        );

        let converted = source
            .downcast_ref::<PigEntity>()
            .expect("pig is concrete")
            .mob()
            .convert_to(
                &vanilla_entities::AXOLOTL,
                ConversionParams::single(true, true),
                None,
            );

        assert!(converted.is_none());
        assert!(
            !source.is_removed(),
            "refused conversions leave the source alive"
        );
        assert_eq!(
            source.first_passenger().map(|entity| entity.id()),
            Some(passenger.id()),
            "a refused conversion must not dismount the source's passenger"
        );
    }

    #[test]
    fn refused_conversion_keeps_the_source_on_its_vehicle() {
        init_vanilla_registry();
        init_entities();
        let world_fixture = conversion_world();
        let world = &world_fixture.world;
        let source = add_pig(world);
        let vehicle = add_pig(world);
        assert!(
            source.start_riding(&vehicle, false),
            "the source should ride its vehicle"
        );

        let converted = source
            .downcast_ref::<PigEntity>()
            .expect("pig is concrete")
            .mob()
            .convert_to(
                &vanilla_entities::AXOLOTL,
                ConversionParams::single(true, true),
                None,
            );

        assert!(converted.is_none());
        assert!(
            !source.is_removed(),
            "refused conversions leave the source alive"
        );
        assert_eq!(
            source.vehicle().map(|entity| entity.id()),
            Some(vehicle.id()),
            "a refused conversion must not dismount the source from its vehicle"
        );
    }

    #[test]
    fn refused_conversion_keeps_the_source_leash() {
        init_vanilla_registry();
        init_entities();
        let world_fixture = conversion_world();
        let world = &world_fixture.world;
        let source = add_pig(world);
        let holder = add_pig(world);
        let source_mob = source.cast::<Mob<'_>>().expect("pig is a mob");
        assert!(
            source_mob.leashable().set_leashed_to(&holder),
            "the test pig should leash to the holder"
        );

        let converted = source
            .downcast_ref::<PigEntity>()
            .expect("pig is concrete")
            .mob()
            .convert_to(
                &vanilla_entities::AXOLOTL,
                ConversionParams::single(true, true),
                None,
            );

        assert!(converted.is_none());
        assert!(
            !source.is_removed(),
            "refused conversions leave the source alive"
        );
        assert_eq!(
            source_mob
                .leashable()
                .leash_holder()
                .map(|entity| entity.id()),
            Some(holder.id()),
            "a refused conversion must not steal the source's leash"
        );
    }

    #[test]
    fn conversion_skips_equipment_when_not_requested() {
        init_vanilla_registry();
        init_entities();
        let world_fixture = conversion_world();
        let world = &world_fixture.world;
        let pig = add_pig(world);
        let pig_mob = pig.cast::<Mob<'_>>().expect("pig is a mob");
        pig_mob.living_base().equipment().lock().set(
            EquipmentSlot::Head,
            ItemStack::new(&vanilla_items::IRON_HELMET),
        );

        let cow = pig
            .downcast_ref::<PigEntity>()
            .expect("pig is concrete")
            .mob()
            .convert_to(
                &vanilla_entities::COW,
                ConversionParams::single(false, true),
                None,
            )
            .expect("pig should convert to cow");
        let cow_mob = cow.cast::<Mob<'_>>().expect("cow is a mob");

        assert!(
            cow_mob.equipment_in_slot(EquipmentSlot::Head).is_empty(),
            "equipment is only copied when keep_equipment is set"
        );
    }

    #[test]
    fn after_conversion_callback_receives_the_new_mob() {
        init_vanilla_registry();
        init_entities();
        let world_fixture = conversion_world();
        let world = &world_fixture.world;
        let pig = add_pig(world);
        let finalized = Cell::new(false);
        let after_conversion = |mob: &Mob<'_>| {
            assert_eq!(mob.entity_type(), &vanilla_entities::COW);
            finalized.set(true);
        };

        let cow = pig
            .downcast_ref::<PigEntity>()
            .expect("pig is concrete")
            .mob()
            .convert_to(
                &vanilla_entities::COW,
                ConversionParams::single(false, false),
                Some(&after_conversion),
            )
            .expect("pig should convert to cow");

        assert!(
            finalized.get(),
            "the after-conversion callback runs on the new mob"
        );
        assert_eq!(cow.entity_type(), &vanilla_entities::COW);
    }

    #[test]
    fn convert_to_refuses_hostile_types_on_peaceful_difficulty() {
        init_vanilla_registry();
        init_entities();
        let world_fixture = conversion_world();
        let world = &world_fixture.world;

        world.set_difficulty(Difficulty::Peaceful);
        let pig = add_pig(world);
        let pig_mob = pig.cast::<Mob<'_>>().expect("pig is a mob");
        assert!(
            pig.downcast_ref::<PigEntity>()
                .expect("pig is concrete")
                .mob()
                .convert_to(
                    &vanilla_entities::ENDERMITE,
                    ConversionParams::single(true, true),
                    None,
                )
                .is_none(),
            "hostile conversions are refused on peaceful"
        );
        assert!(
            !pig_mob.is_removed(),
            "refused conversions leave the source untouched"
        );

        world.set_difficulty(Difficulty::Normal);
        let other_pig = add_pig(world);
        assert!(
            other_pig
                .downcast_ref::<PigEntity>()
                .expect("pig is concrete")
                .mob()
                .convert_to(
                    &vanilla_entities::ENDERMITE,
                    ConversionParams::single(true, true),
                    None,
                )
                .is_some(),
            "hostile conversions are allowed on non-peaceful difficulties"
        );
    }

    const AFFLICTION_TAG: &str = "InWaterTime";
    const CONVERSION_TAG: &str = "DrownedConversionTime";
    const TEST_AFFLICTION_TICKS: i32 = 2;
    const TEST_CONVERSION_TICKS: i32 = 1;

    /// Tracks a pig turning into a cow, with the silent flag standing in for
    /// a mob's synced conversion flag.
    fn pig_tracker() -> ConversionTracker {
        ConversionTracker::new(
            ConversionId::new(
                |data| *data.base().silent.get(),
                |data, converting| data.base_mut().silent.set(converting),
            ),
            &vanilla_entities::COW,
            level_events::SOUND_ZOMBIE_TO_DROWNED,
            |_| true,
            AFFLICTION_TAG,
            TEST_AFFLICTION_TICKS,
            CONVERSION_TAG,
            TEST_CONVERSION_TICKS,
            None,
        )
    }

    fn load_tracker(tracker: &ConversionTracker, owner: &SharedEntity, nbt: &NbtCompound) {
        let mut bytes = Vec::new();
        nbt.write(&mut bytes);
        let borrowed =
            read_compound(&mut Cursor::new(bytes.as_slice())).expect("test NBT should parse");
        tracker.load(owner.as_ref(), (&borrowed).into());
    }

    fn save_tracker(tracker: &ConversionTracker, owner: &SharedEntity) -> NbtCompound {
        let mut nbt = NbtCompound::new();
        tracker.save(owner.as_ref(), &mut nbt);
        nbt
    }

    #[test]
    fn conversion_tracker_reload_replaces_timers_and_synced_flag() {
        init_vanilla_registry();
        init_entities();
        let world_fixture = conversion_world();
        let pig = add_pig(&world_fixture.world);
        let pig_mob = pig.cast::<Mob<'_>>().expect("pig is a mob");

        let tracker = pig_tracker();
        tracker.set_affliction_time(5);
        tracker.start_conversion(&pig_mob, 40);
        let saved = save_tracker(&tracker, &pig);
        assert_eq!(saved.int(AFFLICTION_TAG), Some(5));
        assert_eq!(saved.int(CONVERSION_TAG), Some(40));

        let reloaded = pig_tracker();
        load_tracker(&reloaded, &pig, &saved);
        assert!(reloaded.is_converting(&pig_mob));
        assert_eq!(save_tracker(&reloaded, &pig), saved);

        load_tracker(&reloaded, &pig, &NbtCompound::new());
        assert!(!reloaded.is_converting(&pig_mob));
        let reset = save_tracker(&reloaded, &pig);
        assert_eq!(reset.int(AFFLICTION_TAG), Some(0));
        assert_eq!(reset.int(CONVERSION_TAG), Some(INACTIVE_TIME));
    }

    #[test]
    fn conversion_tracker_converts_after_both_timers_elapse() {
        init_vanilla_registry();
        init_entities();
        init_behaviors();
        let world_fixture = conversion_world();
        let pig = add_pig(&world_fixture.world);
        let pig_mob = pig.cast::<Mob<'_>>().expect("pig is a mob");
        let tracker = pig_tracker();

        for _ in 0..TEST_AFFLICTION_TICKS {
            assert!(!tracker.is_converting(&pig_mob));
            tracker.tick(&pig_mob);
        }
        assert!(tracker.is_converting(&pig_mob));

        for _ in 0..TEST_CONVERSION_TICKS {
            tracker.tick(&pig_mob);
            assert!(!pig_mob.is_removed());
        }
        tracker.tick(&pig_mob);
        assert!(pig_mob.is_removed());
    }
}
