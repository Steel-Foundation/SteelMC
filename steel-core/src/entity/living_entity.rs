use std::f32::consts::PI;

use text_components::TextComponent;

use steel_math::vector::{NORMALIZE_EPSILON as VEC3_NORMALIZE_EPSILON, normalize};
use steel_math::{DEGREE_90, RAD_TO_DEG_F64, round_f32, trig};
use steel_registry::data_components::vanilla_components::{
    BLOCKS_ATTACKS, DEATH_PROTECTION, USE_EFFECTS,
};
use steel_registry::entity_variant::MooshroomVariant;
use steel_registry::fluid::Fluid;
use steel_registry::stat::vanilla_stat_types;
use steel_registry::vanilla_damage_type_tags::DamageTypeTag;
use steel_registry::{DyeColor, Tag, vanilla_custom_stats};
use steel_utils::TICKS_PER_SECOND;
use steel_utils::nbt::NbtValueInput as _;

use super::entity::compute_modified_friction;
use super::*;
use crate::behavior::{
    BLOCK_BEHAVIORS, BlockCollisionContext, ITEM_BEHAVIORS, InventoryTickContext,
    MOB_EFFECT_BEHAVIORS,
};
use crate::entity::blocks_attacks;
use crate::entity::consume_effect::apply_consume_effect;
use crate::entity::damage::{FallLocation, RecentDamageSource, death_message};
use crate::entity::pushing::EntityPush;
use crate::loot::{LOOT_TABLES, OperationResult};

const BED_SLEEP_POSITION_OFFSET: f64 = 0.125;
/// Vanilla `LivingEntity.aiStep` water damage for water-sensitive entities.
const WATER_SENSITIVE_DAMAGE: f32 = 1.0;

/// A trait for living entities that can take damage, heal, and die.
///
/// This trait provides the core functionality for entities that have health,
/// can be damaged, and can die. It's based on Minecraft's `LivingEntity` class.
///
/// **Note:** All methods take `&self` (not `&mut self`) because living entities
/// are shared via `Arc` and use interior mutability (`SyncMutex`, etc.).
pub trait LivingEntity: Entity {
    /// Returns a reference to the shared [`LivingEntityBase`] that holds
    /// living runtime state such as attributes, cached movement speed,
    /// damage cooldown, and death animation counters.
    fn living_base(&self) -> &LivingEntityBase;

    /// Returns vanilla living body/head rotation state.
    fn living_rotation_state(&self) -> LivingRotationState {
        self.living_base().rotation_state()
    }

    /// Returns the entity's body yaw, used for turning smoothing separate from head yaw.
    fn y_body_rot(&self) -> f32 {
        self.living_base().y_body_rot()
    }

    /// Sets the entity's body yaw.
    fn set_y_body_rot(&self, y_body_rot: f32) {
        self.living_base().set_y_body_rot(y_body_rot);
    }

    /// Returns the entity's head yaw.
    fn y_head_rot(&self) -> f32 {
        self.living_base().y_head_rot()
    }

    /// Sets the entity's head yaw.
    fn set_y_head_rot(&self, y_head_rot: f32) {
        self.living_base().set_y_head_rot(y_head_rot);
    }

    /// Copies current living body/head rotations to vanilla old-rotation state.
    fn advance_living_rotation_for_base_tick(&self) {
        self.living_base().advance_rotation_for_base_tick();
    }

    /// Runs the shared per-tick living-entity behavior: rotation/animation
    /// snapshots, base entity tick, environmental damage, the hurt timer, and
    /// combat memory expiry. Memory must expire before mob effects tick, so a
    /// lethal effect tick sees the same kill credit as vanilla.
    fn base_tick_living_entity(&self) {
        self.advance_living_rotation_for_base_tick();
        self.living_base().tick_swing_state();
        self.entity_base_tick();
        self.tick_living_environmental_damage();
        self.living_base().decrement_hurt_time();
        self.living_base().tick_last_hurt_by_player_memory();
        self.living_base()
            .tick_living_combat_memory(self.level().as_deref(), self.tick_count());
    }

    /// Returns vanilla arm-swing animation state.
    fn living_swing_state(&self) -> LivingSwingState {
        self.living_base().swing_state()
    }

    /// Returns the animation duration adjusted by Haste or Mining Fatigue.
    fn modified_swing_duration(&self, animation: SwingAnimation) -> i32 {
        let swing_duration = animation.duration;
        if let Some(haste) = self.mob_effect(vanilla_mob_effects::HASTE) {
            swing_duration - (1 + haste.amplifier())
        } else if let Some(mining_fatigue) = self.mob_effect(vanilla_mob_effects::MINING_FATIGUE) {
            swing_duration + (1 + mining_fatigue.amplifier()) * 2
        } else {
            swing_duration
        }
    }

    /// Returns the held item's attack animation.
    fn attack_animation(&self, hand: InteractionHand) -> SwingAnimation {
        self.held_swing_animation(hand, ATTACK_ANIMATION)
    }

    /// Returns the held item's interaction animation.
    fn interact_animation(&self, hand: InteractionHand) -> SwingAnimation {
        self.held_swing_animation(hand, INTERACT_ANIMATION)
    }

    /// Reads a swing animation component off the item held in `hand`, falling
    /// back to the vanilla default when the item does not carry one.
    fn held_swing_animation(
        &self,
        hand: InteractionHand,
        component: DataComponentType<SwingAnimation>,
    ) -> SwingAnimation {
        let slot = match hand {
            InteractionHand::MainHand => EquipmentSlot::MainHand,
            InteractionHand::OffHand => EquipmentSlot::OffHand,
        };
        let mut animation = SwingAnimation::DEFAULT;
        self.with_equipment_slot(slot, &mut |item_stack| {
            animation = item_stack
                .get(component.clone())
                .copied()
                .unwrap_or(SwingAnimation::DEFAULT);
        });
        animation
    }

    /// Sends the animation to tracking players and returns whether a swing started
    fn swing(&self, hand: InteractionHand, animation: SwingAnimation, update_self: bool) -> bool {
        if !self
            .living_base()
            .start_swing(hand, animation, self.modified_swing_duration(animation))
        {
            return false;
        }

        let Some(world) = self.level() else {
            return true;
        };

        let packet = CSwingAnimation::new(self.id(), hand, animation);
        let exclude = if update_self { None } else { Some(self.id()) };
        world.broadcast_to_entity_trackers(self.id(), packet.clone(), exclude);
        if update_self && let Some(player) = self.as_player() {
            player.send_packet(packet);
        }

        true
    }

    /// Swings with the held item's attack animation.
    fn swing_for_attack(&self, hand: InteractionHand) {
        self.swing(hand, self.attack_animation(hand), false);
    }

    /// Returns a reference to this entity's attribute map.
    fn attributes(&self) -> &SyncMutex<AttributeMap> {
        self.living_base().attributes()
    }

    /// Vanilla `LivingEntity.getLuck` - non-players contribute no luck to loot.
    fn get_luck(&self) -> f32 {
        0.0
    }

    /// Packs syncable attributes for initial spawn pairing.
    ///
    /// Mirrors vanilla `ServerEntity.sendPairingData`, which sends all syncable
    /// living attributes after the add-entity and metadata packets.
    fn pack_syncable_attributes(&self) -> Vec<AttributeSnapshot> {
        self.attributes().lock().syncable_snapshots()
    }

    /// Drains syncable dirty attributes for per-tick tracking updates.
    ///
    /// Mirrors vanilla `ServerEntity.sendDirtyEntityData`, which sends dirty
    /// living attributes after dirty entity data.
    fn drain_dirty_syncable_attributes(&self) -> Vec<AttributeSnapshot> {
        self.attributes().lock().drain_dirty_sync()
    }

    /// Drains dirty mob-effect packet changes for vanilla recipients.
    fn drain_dirty_mob_effects(&self) -> Vec<MobEffectSyncChange> {
        self.living_base().drain_dirty_mob_effects()
    }

    /// Packs non-empty equipment slots for initial spawn pairing.
    fn pack_all_equipment(&self) -> Vec<EquipmentSlotItem> {
        self.pack_living_equipment()
    }

    /// Drains equipment slots that changed since the last tracker sync.
    fn drain_dirty_equipment(&self) -> Vec<EquipmentSlotItem> {
        self.drain_dirty_living_equipment()
    }

    /// Saves equipment slots to NBT.
    fn save_equipment(&self, nbt: &mut NbtCompound) {
        let mut equipment = NbtCompound::new();
        for slot in EquipmentSlot::ALL {
            self.with_equipment_slot(slot, &mut |item| {
                if !item.is_empty() {
                    equipment.insert(slot.name(), item.to_nbt_tag_ref());
                }
            });
        }
        if !equipment.is_empty() {
            nbt.insert("equipment", NbtTag::Compound(equipment));
        }
    }

    /// Loads equipment slots from NBT.
    fn load_equipment(&self, nbt: BorrowedNbtCompoundView<'_, '_>) {
        if let Some(equipment_tag) = nbt.compound("equipment") {
            let mut equipment = self.living_base().equipment().lock();
            for slot in EquipmentSlot::ALL {
                let item = equipment_tag
                    .get(slot.name())
                    .and_then(|tag| tag.compound())
                    .and_then(|comp| ItemStack::from_borrowed_compound(&comp))
                    .unwrap_or_else(ItemStack::empty);
                equipment.set(slot, item);
            }
        }
        for slot in EquipmentSlot::ALL {
            self.refresh_equipment_attribute_modifiers(slot);
        }
    }

    /// appends persisted health damage state attributes and effects
    fn save_persistent_living_data(&self, nbt: &mut NbtCompound) {
        self.save_living_state(nbt);
        nbt.insert("attributes", self.attributes().lock().to_persistent_nbt());
    }

    /// appends the living fields shared by disk saves and command snapshots
    fn save_living_state(&self, nbt: &mut NbtCompound) {
        nbt.insert("Health", self.get_health());
        nbt.insert("AbsorptionAmount", self.get_absorption_amount());
        self.living_base().save_damage_state(nbt, self.tick_count());
        self.living_base().save_impulse_state(nbt);

        nbt.insert("FallFlying", nbt_bool(self.is_fall_flying()));
        if let Some(pos) = self.sleeping_pos() {
            nbt.insert(
                "sleeping_pos",
                NbtTag::IntArray(vec![pos.x(), pos.y(), pos.z()]),
            );
        }

        if self.as_mob().is_none() {
            self.save_equipment(nbt);
        }

        let mut effects = self.living_base().active_mob_effects();
        effects.sort_by_key(|effect| effect.effect().try_id().unwrap_or(usize::MAX));
        if !effects.is_empty() {
            nbt.insert(
                "active_effects",
                NbtList::Compound(
                    effects
                        .iter()
                        .map(ActiveMobEffect::to_vanilla_nbt)
                        .collect(),
                ),
            );
        }
    }

    /// loads persisted living state written by [`Self::save_persistent_living_data`]
    fn load_persistent_living_data(&self, nbt: BorrowedNbtCompoundView<'_, '_>) {
        self.living_base().load_damage_state(nbt, self.tick_count());
        self.attributes().lock().load_vanilla_nbt(nbt);
        self.living_base().load_mob_effects(nbt);
        self.set_health(
            nbt.float_value("Health")
                .unwrap_or_else(|| self.get_max_health()),
        );
        self.living_base().load_impulse_state(nbt);
        self.set_fall_flying(nbt.byte_value("FallFlying").is_some_and(|value| value != 0));
        match nbt.int_array("sleeping_pos").filter(|pos| pos.len() == 3) {
            Some(pos) => {
                self.set_sleeping_pos(BlockPos::new(pos[0], pos[1], pos[2]));
                self.set_pose(EntityPose::Sleeping);
            }
            None => self.clear_sleeping_pos(),
        }
        if self.as_mob().is_none() {
            self.load_equipment(nbt);
        }
    }

    /// appends mc shaped living state used by command NBT predicates
    fn save_command_nbt(&self, nbt: &mut NbtCompound) {
        self.save_living_state(nbt);
        nbt.insert("attributes", self.attributes().lock().to_vanilla_nbt());
    }

    /// Gets the current health of the entity.
    fn get_health(&self) -> f32;

    /// Sets the health of the entity, clamped between 0 and max health.
    fn set_health(&self, health: f32);

    /// Gets the maximum health from the attribute system.
    fn get_max_health(&self) -> f32 {
        self.attributes()
            .lock()
            .required_value(vanilla_attributes::MAX_HEALTH) as f32
    }

    /// Returns ticks this entity has gone without taking a noteworthy action.
    fn no_action_time(&self) -> i32 {
        self.living_base().no_action_time()
    }

    /// Sets ticks this entity has gone without taking a noteworthy action.
    fn set_no_action_time(&self, no_action_time: i32) {
        self.living_base().set_no_action_time(no_action_time);
    }

    /// Increments the no-action-time counter by one tick.
    fn increment_no_action_time(&self) {
        self.living_base().increment_no_action_time();
    }

    /// Heals the entity by the specified amount.
    fn heal(&self, amount: f32) {
        let current_health = self.get_health();
        if current_health > 0.0 {
            self.set_health(current_health + amount);
        }
    }

    /// Returns true if the entity is dead or dying (health <= 0).
    fn is_dead_or_dying(&self) -> bool {
        self.get_health() <= 0.0
    }

    /// Returns whether this entity is currently a baby.
    fn is_baby(&self) -> bool {
        self.as_ageable_mob().is_some_and(AgeableMob::is_baby)
    }

    /// Returns the vanilla sheep loot predicate state (`minecraft:components.sheep/color`
    /// together with `minecraft:type_specific/sheep.sheared`), when this entity is a sheep.
    ///
    /// Mirrors `Sheep.get(DataComponents.SHEEP_COLOR)` + `Sheep.isSheared()` for the
    /// entity loot context.
    fn sheep_loot_state(&self) -> Option<(DyeColor, bool)> {
        None
    }

    /// Returns this entity's `minecraft:components.chicken/variant` key for the
    /// entity loot context, when it is a chicken.
    ///
    /// Mirrors `Chicken.get(DataComponents.CHICKEN_VARIANT)` for the loot predicate.
    fn chicken_loot_variant(&self) -> Option<&Identifier> {
        None
    }

    /// Returns the mooshroom variant component for entity loot predicates.
    fn mooshroom_loot_variant(&self) -> Option<MooshroomVariant> {
        None
    }

    /// Returns the volume used for this entity's sounds.
    fn sound_volume(&self) -> f32 {
        1.0
    }

    /// Returns the pitch used for this entity's sounds; babies get a randomized higher pitch.
    fn voice_pitch(&self) -> f32 {
        self.default_voice_pitch()
    }

    /// Returns the base voice pitch before entity-specific adjustments.
    fn default_voice_pitch(&self) -> f32 {
        if self.is_baby() {
            (rand::random::<f32>() - rand::random::<f32>()) * 0.2 + 1.5
        } else {
            (rand::random::<f32>() - rand::random::<f32>()) * 0.2 + 1.0
        }
    }

    /// Returns the sound played when this entity is hurt.
    fn hurt_sound(&self, _source: &DamageSource) -> Option<SoundEventRef> {
        Some(&sound_events::ENTITY_GENERIC_HURT)
    }

    /// Returns the sound played when this entity dies.
    fn death_sound(&self) -> Option<SoundEventRef> {
        Some(&sound_events::ENTITY_GENERIC_DEATH)
    }

    /// Plays `sound` at this entity's current volume and pitch, if any.
    fn make_sound(&self, sound: Option<SoundEventRef>) {
        if let Some(sound) = sound {
            self.play_sound(sound, self.sound_volume(), self.voice_pitch());
        }
    }

    /// Plays this entity's hurt sound and resets its ambient-sound timer if it's a mob.
    fn play_hurt_sound(&self, source: &DamageSource) {
        if let Some(mob) = self.as_mob() {
            mob.reset_ambient_sound_time();
        }
        self.make_sound(self.hurt_sound(source));
    }

    /// Plays vanilla's death sound for this living entity.
    fn play_death_sound(&self) {
        self.make_sound(self.death_sound());
    }

    /// Returns the render scale from age: 0.5 for babies, 1.0 for adults.
    fn get_age_scale(&self) -> f32 {
        if self.is_baby() { 0.5 } else { 1.0 }
    }

    /// Returns this entity's overall render scale, from the scale attribute.
    fn get_scale(&self) -> f32 {
        self.attributes()
            .lock()
            .get_value(vanilla_attributes::SCALE)
            .unwrap_or(1.0) as f32
    }

    /// Returns true if the entity is alive (health > 0).
    fn is_alive(&self) -> bool {
        !self.is_dead_or_dying()
    }

    /// Returns the fraction of armor slots that currently have equipment,
    /// used for armor-tint rendering.
    fn get_armor_cover_percentage(&self) -> f32 {
        let mut covered_slots = 0;
        for slot in EquipmentSlot::ARMOR_SLOTS {
            self.with_equipment_slot(slot, &mut |item_stack| {
                if !item_stack.is_empty() {
                    covered_slots += 1;
                }
            });
        }

        covered_slots as f32 / EquipmentSlot::ARMOR_SLOTS.len() as f32
    }

    /// Returns how visible this entity is, from 0.0 to 1.0: reduced while
    /// sneaking, invisible, or disguised with a matching mob head.
    fn get_visibility_percent(&self, targeting_entity: Option<&dyn Entity>) -> f64 {
        let mut visibility_percent = 1.0;
        if self.is_discrete() {
            visibility_percent *= 0.8;
        }

        if self.is_invisible() {
            visibility_percent *= 0.7 * f64::from(self.get_armor_cover_percentage().max(0.1));
        }

        if self.disguise_head_matches_targeting_entity(targeting_entity) {
            visibility_percent *= 0.5;
        }

        visibility_percent
    }

    /// Returns whether the equipped head item reduces visibility to `targeting_entity`.
    fn disguise_head_matches_targeting_entity(
        &self,
        targeting_entity: Option<&dyn Entity>,
    ) -> bool {
        let Some(targeting_entity) = targeting_entity else {
            return false;
        };

        let mut matches_target = false;
        self.with_equipment_slot(EquipmentSlot::Head, &mut |item_stack| {
            let target_type = targeting_entity.entity_type();
            matches_target = target_type == &vanilla_entities::SKELETON
                && item_stack.is(&vanilla_items::SKELETON_SKULL)
                || target_type == &vanilla_entities::ZOMBIE
                    && item_stack.is(&vanilla_items::ZOMBIE_HEAD)
                || target_type == &vanilla_entities::PIGLIN
                    && item_stack.is(&vanilla_items::PIGLIN_HEAD)
                || target_type == &vanilla_entities::PIGLIN_BRUTE
                    && item_stack.is(&vanilla_items::PIGLIN_HEAD)
                || target_type == &vanilla_entities::CREEPER
                    && item_stack.is(&vanilla_items::CREEPER_HEAD);
        });
        matches_target
    }

    /// Returns whether this entity is currently visible to anything: alive and not a spectator.
    fn can_be_seen_by_anyone(&self) -> bool {
        !self.is_spectator() && Entity::is_alive(self)
    }

    /// Returns whether this entity can be targeted as an enemy: visible and not invulnerable.
    fn can_be_seen_as_enemy(&self) -> bool {
        !self.is_invulnerable() && self.can_be_seen_by_anyone()
    }

    /// Returns whether this entity may attack `target`: never a player on
    /// peaceful difficulty, and only visible, non-invulnerable targets otherwise.
    fn can_attack(&self, target: &dyn LivingEntity) -> bool {
        if target.entity_type() == &vanilla_entities::PLAYER
            && self
                .level()
                .is_some_and(|world| world.difficulty() == Difficulty::Peaceful)
        {
            return false;
        }

        target.can_be_seen_as_enemy()
    }

    /// Returns the last damage source, unless it's older than the timeout window, with
    /// [`RecentDamageSource`] retention semantics.
    fn last_damage_source(&self) -> Option<RecentDamageSource> {
        self.base().damage_history().last_damage_source()
    }

    /// Records a successful hit using the victim's own level clock.
    fn record_last_damage_source(&self, source: &DamageSource) {
        let Some(world) = self.level() else {
            panic!("recording living damage requires the victim's level");
        };
        let Some(history) = world.damage_history.upgrade() else {
            panic!("recording living damage requires a live server damage history");
        };
        history.record(self.base(), source, &world.game_time);
    }

    /// Records the player that last hurt this entity.
    fn set_last_hurt_by_player(&self, player_uuid: Uuid, time_to_remember: i32) {
        self.living_base()
            .set_last_hurt_by_player(player_uuid, time_to_remember);
    }

    /// Returns the remaining hurt-cooldown ticks (vanilla `Entity.invulnerableTime`).
    fn invulnerable_time(&self) -> i32 {
        self.living_base().invulnerable_time()
    }

    /// Sets the remaining hurt-cooldown ticks.
    fn set_invulnerable_time(&self, invulnerable_time: i32) {
        self.living_base().set_invulnerable_time(invulnerable_time);
    }

    /// Sets the remaining memory time without touching the remembered player.
    fn set_last_hurt_by_player_memory_time(&self, time_to_remember: i32) {
        self.living_base()
            .set_last_hurt_by_player_memory_time(time_to_remember);
    }

    /// Returns ticks remaining that this entity will remember the player who last hurt it.
    fn last_hurt_by_player_memory_time(&self) -> i32 {
        self.living_base().last_hurt_by_player_memory_time()
    }

    /// Returns vanilla `LivingEntity.lastHurtByPlayer`, if still remembered.
    fn last_hurt_by_player_uuid(&self) -> Option<Uuid> {
        self.living_base().last_hurt_by_player_uuid()
    }

    /// Returns the mob that last hurt this entity, if still resolvable.
    fn last_hurt_by_mob(&self) -> Option<SharedEntity> {
        self.living_base().last_hurt_by_mob(self.level().as_deref())
    }

    /// Returns the tick timestamp this entity was last hurt by a mob.
    fn last_hurt_by_mob_timestamp(&self) -> i32 {
        self.living_base().last_hurt_by_mob_timestamp()
    }

    /// Records the mob that last hurt this entity.
    fn set_last_hurt_by_mob(&self, target: Option<&SharedEntity>) {
        self.living_base()
            .set_last_hurt_by_mob(target, self.tick_count());
    }

    /// Returns the mob this entity last hurt, if still resolvable.
    fn last_hurt_mob(&self) -> Option<SharedEntity> {
        self.living_base().last_hurt_mob()
    }

    /// Returns the tick timestamp this entity last hurt a mob.
    fn last_hurt_mob_timestamp(&self) -> i32 {
        self.living_base().last_hurt_mob_timestamp()
    }

    /// Records the mob this entity last hurt.
    fn set_last_hurt_mob(&self, target: Option<&SharedEntity>) {
        self.living_base()
            .set_last_hurt_mob(target, self.tick_count());
    }

    /// Records the causing entity as this entity's last-hurt-by mob, skipping
    /// damage types that shouldn't provoke anger (e.g. `no_anger`, or wind
    /// charges when this mob is immune to their anger).
    fn resolve_mob_responsible_for_damage(&self, source: &DamageSource) {
        if source.is(vanilla_damage_type_tags::DamageTypeTag::NO_ANGER) {
            return;
        }
        if source.damage_type == &vanilla_damage_types::WIND_CHARGE
            && REGISTRY
                .entity_types
                .is_in_tag(self.entity_type(), EntityTypeTag::NO_ANGER_FROM_WIND_CHARGE)
        {
            return;
        }

        let Some(entity) = source.causing_entity() else {
            return;
        };
        if entity.is_living_entity() {
            self.set_last_hurt_by_mob(Some(entity));
        }
    }

    /// Records the causing entity as this entity's last-hurt-by player, if
    /// the causing entity is a player.
    fn resolve_player_responsible_for_damage(&self, source: &DamageSource) {
        let Some(entity) = source.causing_entity() else {
            return;
        };
        if entity.as_player().is_some() {
            self.living_base()
                .set_last_hurt_by_player_entity(entity, 100);
        }
    }

    /// Returns whether this entity has an unobstructed line of sight to target's eyes.
    fn has_line_of_sight(&self, target: &dyn Entity) -> bool {
        self.has_line_of_sight_with(
            target,
            ClipBlockShape::Collider,
            ClipFluid::None,
            target.get_eye_y(),
        )
    }

    /// Returns vanilla line-of-sight with explicit clip options.
    fn has_line_of_sight_with(
        &self,
        target: &dyn Entity,
        block_shape: ClipBlockShape,
        fluid: ClipFluid,
        target_eye_y: f64,
    ) -> bool {
        let Some(world) = self.level() else {
            return false;
        };
        let Some(target_world) = target.level() else {
            return false;
        };
        if !Arc::ptr_eq(&world, &target_world) {
            return false;
        }

        let position = self.position();
        let target_position = target.position();
        let start = DVec3::new(position.x, self.get_eye_y(), position.z);
        let end = DVec3::new(target_position.x, target_eye_y, target_position.z);
        if start.distance_squared(end) > 128.0 * 128.0 {
            return false;
        }

        world
            .clip(
                start,
                end,
                block_shape,
                fluid,
                BlockCollisionContext::entity(self.position().y, self.is_descending()),
            )
            .is_miss()
    }

    /// Returns whether `target` is looking at this entity at any gaze height.
    fn is_looking_at_me(
        &self,
        target: &dyn LivingEntity,
        cone_size: f64,
        adjust_for_distance: bool,
        see_through_transparent_blocks: bool,
        gaze_heights: &[f64],
    ) -> bool {
        let look = normalize(target.look_angle());
        let self_position = self.position();
        let target_position = target.position();
        let target_eye_y = target.get_eye_y();

        for &gaze_height in gaze_heights {
            let mut direction = DVec3::new(
                self_position.x - target_position.x,
                gaze_height - target_eye_y,
                self_position.z - target_position.z,
            );
            let distance = direction.length();
            direction = normalize(direction);
            let dot = look.dot(direction);
            let cone = cone_size / if adjust_for_distance { distance } else { 1.0 };
            if dot > 1.0 - cone
                && target.has_line_of_sight_with(
                    self.as_entity_event_source(),
                    if see_through_transparent_blocks {
                        ClipBlockShape::Visual
                    } else {
                        ClipBlockShape::Collider
                    },
                    ClipFluid::None,
                    gaze_height,
                )
            {
                return true;
            }
        }

        false
    }

    /// Returns whether a player is wearing a gaze-disguise helmet.
    fn is_wearing_gaze_disguise(&self) -> bool {
        if self.as_player().is_none() {
            return false;
        }

        let mut wearing = false;
        self.with_equipment_slot(EquipmentSlot::Head, &mut |stack| {
            wearing = stack.item().has_tag(ItemTag::GAZE_DISGUISE_EQUIPMENT);
        });
        wearing
    }

    /// Returns vanilla base living-entity invulnerability.
    fn default_is_invulnerable_to(&self, source: &DamageSource) -> bool {
        self.is_invulnerable_to_base(source)
    }

    /// Returns whether this living entity ignores a damage source.
    fn is_invulnerable_to(&self, _world: &World, source: &DamageSource) -> bool {
        self.default_is_invulnerable_to(source)
            || enchantment_helper::is_immune_to_damage(self, source)
    }

    /// Main vanilla living-entity damage entry point.
    ///
    /// `world` is the `ServerLevel` supplied by the vanilla caller. It may
    /// intentionally differ from the entity's attached world.
    fn hurt_server(&self, world: &World, source: &DamageSource, amount: f32) -> bool {
        self.default_hurt_server(world, source, amount)
    }

    /// Runs the base `LivingEntity.hurtServer` body.
    ///
    /// Overrides of [`Self::hurt_server`] call this where vanilla calls
    /// `super.hurtServer`; the Ender Dragon routes its per-part damage scaling
    /// through here.
    #[expect(
        clippy::too_many_lines,
        reason = "parity only; splitting would hurt readability"
    )]
    fn default_hurt_server(&self, world: &World, source: &DamageSource, amount: f32) -> bool {
        if self.is_invulnerable_to(world, source) {
            return false;
        }
        if self.is_dead_or_dying() {
            return false;
        }
        if source.is(vanilla_damage_type_tags::DamageTypeTag::IS_FIRE)
            && self.has_mob_effect(vanilla_mob_effects::FIRE_RESISTANCE)
        {
            return false;
        }
        if self.is_sleeping() {
            self.stop_sleeping();
        }

        self.set_no_action_time(0);

        let mut damage = amount;
        if damage < 0.0 {
            damage = 0.0;
        }

        let item_in_use = self
            .living_base()
            .active_item_use()
            .filter(|_| self.is_using_item());
        let damage_blocked = self.apply_item_blocking(world, source, damage);
        damage -= damage_blocked;
        let blocked = damage_blocked > 0.0;
        if source.is(vanilla_damage_type_tags::DamageTypeTag::IS_FREEZING)
            && REGISTRY
                .entity_types
                .is_in_tag(self.entity_type(), EntityTypeTag::FREEZE_HURTS_EXTRA_TYPES)
        {
            damage *= 5.0;
        }
        if source.is(DamageTypeTag::DAMAGES_HELMET) && self.has_item_in_slot(EquipmentSlot::Head) {
            self.hurt_helmet(source, damage);
            damage *= 0.75;
        }
        if !damage.is_finite() {
            damage = f32::MAX;
        }

        let Some((took_full_damage, effective_amount)) = self
            .living_base()
            .apply_damage_cooldown(damage, source.bypasses_cooldown())
        else {
            return false;
        };

        self.before_actually_hurt(source, effective_amount);
        self.actually_hurt(world, source, effective_amount);
        if took_full_damage {
            self.living_base().begin_hurt_animation();
        }
        self.resolve_mob_responsible_for_damage(source);
        self.resolve_player_responsible_for_damage(source);

        if took_full_damage {
            // A shield broken by this block no longer runs `on_blocked`.
            let mut blocks_attacks = None;
            if blocked && let Some(active) = item_in_use {
                self.with_equipment_slot(active.hand().into(), &mut |item| {
                    if item.item() == active.item() {
                        blocks_attacks = item.get(BLOCKS_ATTACKS).cloned();
                    }
                });
            }
            if let Some(blocks_attacks) = blocks_attacks {
                blocks_attacks::on_blocked(&blocks_attacks, world, self);
            } else {
                self.broadcast_damage_event(world, source);
            }

            if !source.is(vanilla_damage_type_tags::DamageTypeTag::NO_IMPACT)
                && (!blocked || damage > 0.0)
            {
                self.mark_hurt();
            }
            let fully_blocked = blocked && damage <= 0.0;
            if !fully_blocked {
                self.apply_damage_knockback(source, blocked);
            }
        }

        if self.is_dead_or_dying() {
            if !self.check_totem_death_protection(source) {
                if took_full_damage {
                    self.play_death_sound();
                }
                self.die(source);
            }
        } else if took_full_damage {
            self.play_hurt_sound(source);
        }
        // TODO: Play secondary hurt sounds once equipment effects expose them.

        let success = !blocked || damage > 0.0;
        if success {
            self.record_last_damage_source(source);
        }

        if let Some(player) = self.as_player()
            && damage_blocked > 0.0
            && damage_blocked < DAMAGE_STAT_LIMIT
        {
            player.award_custom_stat_with_count(
                &vanilla_custom_stats::DAMAGE_BLOCKED_BY_SHIELD,
                round_f32(damage_blocked * DAMAGE_STAT_SCALE),
            );
        }

        success
    }

    /// Reduces incoming damage with the item this entity is blocking with.
    ///
    /// Returns the amount of damage blocked.
    fn apply_item_blocking(&self, world: &World, source: &DamageSource, damage: f32) -> f32 {
        if damage <= 0.0 {
            return 0.0;
        }
        let Some((hand, blocking_with)) = self.get_item_blocking_with() else {
            return 0.0;
        };
        let Some(blocks_attacks) = blocking_with.get(BLOCKS_ATTACKS) else {
            return 0.0;
        };
        if blocks_attacks.is_bypassed_by(source.damage_type) {
            return 0.0;
        }
        // TODO: Piercing arrows bypass blocking once AbstractArrow exists.

        let angle = source
            .source_position()
            .map_or(f64::from(PI), |source_position| {
                let view = self.calculate_view_vector(0.0, self.y_head_rot());
                let position = self.position();
                let horizontal = DVec3::new(
                    source_position.x - position.x,
                    0.0,
                    source_position.z - position.z,
                );
                let length = horizontal.length();
                let to_source = if length < VEC3_NORMALIZE_EPSILON {
                    DVec3::ZERO
                } else {
                    horizontal / length
                };
                to_source.dot(view).acos()
            });

        let damage_blocked =
            blocks_attacks.resolve_blocked_damage(source.damage_type, damage, angle);
        blocks_attacks::hurt_blocking_item(
            blocks_attacks,
            &blocking_with,
            self,
            hand,
            damage_blocked,
        );
        if damage_blocked > 0.0
            && !source.is(vanilla_damage_type_tags::DamageTypeTag::IS_PROJECTILE)
            && let Some(attacker) = source
                .direct_entity()
                .and_then(|entity| entity.as_living_entity())
        {
            self.block_using_item(world, attacker, source, damage, damage_blocked >= damage);
        }
        damage_blocked
    }

    /// Called on the defender after it blocks a melee attack from `attacker`.
    fn block_using_item(
        &self,
        _world: &World,
        attacker: &dyn LivingEntity,
        source: &DamageSource,
        damage: f32,
        fully_blocked: bool,
    ) {
        let Some(defender) = self.as_living_entity() else {
            return;
        };
        attacker.blocked_by_item(defender, source, damage, fully_blocked);
    }

    /// Called on the attacker after `defender` blocks its attack.
    fn blocked_by_item(
        &self,
        defender: &dyn LivingEntity,
        _source: &DamageSource,
        _damage: f32,
        fully_blocked: bool,
    ) {
        if fully_blocked {
            return;
        }
        let position = self.position();
        let defender_position = defender.position();
        defender.knockback(
            0.5,
            defender_position.x - position.x,
            defender_position.z - position.z,
        );
    }

    /// Returns how long this entity's weapon disables a blocking item it hits.
    ///
    /// Vanilla only counts the weapon when it is also the active item, so a
    /// main-hand weapon does not count while the off hand is in use, or when
    /// it replaced the item being used in the main hand.
    fn get_seconds_to_disable_blocking(&self) -> f32 {
        if self.is_spectator() {
            return 0.0;
        }
        let active = self
            .living_base()
            .active_item_use()
            .filter(|_| self.is_using_item());
        let mut seconds = 0.0;
        self.with_weapon_item(&mut |weapon_item| {
            seconds = weapon_item
                .filter(|item| {
                    active.is_none_or(|active| {
                        active.hand() == InteractionHand::MainHand && active.item() == item.item()
                    })
                })
                .and_then(ItemStack::get_weapon)
                .map_or(0.0, |weapon| weapon.disable_blocking_for_seconds);
        });
        seconds
    }

    /// Hook before applying damage after vanilla reductions.
    fn before_actually_hurt(&self, _source: &DamageSource, _amount: f32) {
        if let Some(animal) = self.as_animal() {
            animal.reset_love();
        }
    }

    /// Damages equipment that participates in vanilla armor absorption.
    fn hurt_armor(&self, _source: &DamageSource, _damage: f32) {}

    /// Damages the helmet for sources tagged to break helmets.
    fn hurt_helmet(&self, _source: &DamageSource, _damage: f32) {}

    /// Damages equipped items in the given slots that are eligible to absorb this damage source.
    fn do_hurt_equipment(&self, source: &DamageSource, damage: f32, slots: &[EquipmentSlot]) {
        if damage <= 0.0 {
            return;
        }

        let durability_damage = (damage / 4.0).max(1.0) as i32;
        for &slot in slots {
            let mut item_broke = false;
            let mut item_ref = &*vanilla_items::AIR;
            self.with_equipment_slot_mut(slot, &mut |item| {
                item_ref = item.item;
                let damage_on_hurt = item
                    .get_equippable()
                    .is_some_and(|equippable| equippable.damage_on_hurt);
                if damage_on_hurt
                    && item.is_damageable_item()
                    && item.can_be_hurt_by(source.damage_type)
                {
                    item_broke =
                        item.hurt_and_break(durability_damage, self.has_infinite_materials());
                }
            });
            if item_broke {
                self.on_equipped_item_broken(item_ref, slot);
            }
        }
    }

    /// Reduces damage by the entity's armor value and toughness, unless the source bypasses armor.
    fn get_damage_after_armor_absorb(&self, source: &DamageSource, mut damage: f32) -> f32 {
        if !source.is(vanilla_damage_type_tags::DamageTypeTag::BYPASSES_ARMOR) {
            self.hurt_armor(source, damage);
            let armor_toughness =
                self.attributes()
                    .lock()
                    .required_value(vanilla_attributes::ARMOR_TOUGHNESS) as f32;
            damage = combat_rules::get_damage_after_absorb(
                self,
                damage,
                source,
                self.get_armor_value() as f32,
                armor_toughness,
            );
        }
        damage
    }

    /// Reduces damage based on the resistance effect, unless the source bypasses it or effects entirely.
    fn get_damage_after_magic_absorb(&self, source: &DamageSource, mut damage: f32) -> f32 {
        if source.is(vanilla_damage_type_tags::DamageTypeTag::BYPASSES_EFFECTS) {
            return damage;
        }

        if !source.is(vanilla_damage_type_tags::DamageTypeTag::BYPASSES_RESISTANCE)
            && let Some(resistance) = self.mob_effect(vanilla_mob_effects::RESISTANCE)
        {
            let absorb_value = (resistance.amplifier() + 1) * 5;
            let absorb = 25 - absorb_value;
            let old_damage = damage;
            damage = (damage * absorb as f32 / 25.0).max(0.0);
            let damage_resisted = old_damage - damage;
            if (0.0..f32::MAX).contains(&damage_resisted) {
                let stats_to_award = round_f32(damage_resisted * 10.0);
                if let Some(player) = self.as_player() {
                    player.award_custom_stat_with_count(
                        &vanilla_custom_stats::DAMAGE_RESISTED,
                        stats_to_award,
                    );
                } else if let Some(damage_causer) = source.causing_entity()
                    && let Some(player) = damage_causer.as_player()
                {
                    player.award_custom_stat_with_count(
                        &vanilla_custom_stats::DAMAGE_DEALT_RESISTED,
                        stats_to_award,
                    );
                }
            }
        }

        if damage <= 0.0 {
            return 0.0;
        }
        if source.is(vanilla_damage_type_tags::DamageTypeTag::BYPASSES_ENCHANTMENTS) {
            return damage;
        }

        let enchantment_armor = enchantment_helper::get_damage_protection(self, source);
        if enchantment_armor > 0.0 {
            damage = combat_rules::get_damage_after_magic_absorb(damage, enchantment_armor);
        }
        damage
    }

    /// Applies damage after vanilla reductions.
    fn actually_hurt(&self, world: &World, source: &DamageSource, amount: f32) {
        if self.is_invulnerable_to(world, source) {
            return;
        }

        let damage = self.get_damage_after_armor_absorb(source, amount);
        let damage = self.get_damage_after_magic_absorb(source, damage);
        let original_damage = damage;
        let damage = (damage - self.get_absorption_amount()).max(0.0);
        self.set_absorption_amount(self.get_absorption_amount() - (original_damage - damage));

        let absorbed_damage = original_damage - damage;
        if (0.0..f32::MAX).contains(&absorbed_damage)
            && let Some(damage_causer) = source.causing_entity()
            && let Some(player) = damage_causer.as_player()
        {
            player.award_custom_stat_with_count(
                &vanilla_custom_stats::DAMAGE_DEALT_ABSORBED,
                round_f32(absorbed_damage * 10.0),
            );
        }

        if damage != 0.0 {
            self.record_combat_damage(source, damage);
            self.set_health(self.get_health() - damage);
            self.set_absorption_amount(self.get_absorption_amount() - damage);
            self.game_event(&vanilla_game_events::ENTITY_DAMAGE);
        }
    }

    /// Records damage and enters combat when a living entity caused it.
    fn record_combat_damage(&self, source: &DamageSource, damage: f32) {
        self.recheck_combat_status();

        let tick_count = self.tick_count();
        self.living_base().record_combat_damage(
            source,
            damage,
            self.current_fall_location(),
            self.fall_distance() as f32,
            tick_count,
        );

        let caused_by_living = source
            .causing_entity()
            .is_some_and(|entity| entity.as_living_entity().is_some());
        if caused_by_living && Entity::is_alive(self) && self.living_base().enter_combat(tick_count)
        {
            self.on_enter_combat();
        }
    }

    /// Resets expired combat state, notifying when combat ends.
    fn recheck_combat_status(&self) {
        if self
            .living_base()
            .recheck_combat_status(self.tick_count(), Entity::is_alive(self))
        {
            self.on_leave_combat();
        }
    }

    /// Returns the combat duration in ticks.
    fn combat_duration(&self) -> i32 {
        self.living_base().combat_duration(self.tick_count())
    }

    /// Returns where this entity was climbing or swimming, if anywhere.
    fn current_fall_location(&self) -> Option<FallLocation> {
        if let Some(pos) = self.last_climbable_pos() {
            self.level()
                .map(|world| FallLocation::from_block_state(world.get_block_state(pos)))
        } else if self.is_in_water() {
            Some(FallLocation::Water)
        } else {
            None
        }
    }

    /// Called when this entity enters combat.
    fn on_enter_combat(&self) {}

    /// Called when this entity leaves combat.
    fn on_leave_combat(&self) {}

    /// Returns the death message built from this entity's combat entries.
    fn get_death_message(&self) -> TextComponent {
        death_message(self)
    }

    /// Drops recorded combat entries without changing combat status.
    ///
    /// Entries retain strong damage-source references, so entities leaving the
    /// world must release them to avoid mutual ownership cycles.
    fn clear_combat_history(&self) {
        self.living_base().clear_combat_history();
    }

    /// Applies vanilla hurt knockback for a damage source.
    ///
    /// Partially blocked hits still knock back but skip the hurt indicator.
    fn apply_damage_knockback(&self, source: &DamageSource, blocked: bool) {
        if source.is(vanilla_damage_type_tags::DamageTypeTag::NO_KNOCKBACK) {
            return;
        }

        let (xd, zd) = self.damage_knockback_direction(source);
        self.knockback(DAMAGE_KNOCKBACK_POWER, xd, zd);
        if !blocked {
            self.indicate_damage(xd, zd);
        }
    }

    /// Returns the horizontal direction used by vanilla damage knockback.
    fn damage_knockback_direction(&self, source: &DamageSource) -> (f64, f64) {
        if let Some(direct_entity) = source.direct_entity()
            && let Some(projectile) = direct_entity.as_projectile()
            && let Some(hurt_entity) = self.as_living_entity()
        {
            let (xd, zd) =
                projectile.calculate_horizontal_hurt_knockback_direction(hurt_entity, source);
            return (-xd, -zd);
        }

        let Some(source_position) = source.source_position() else {
            return (0.0, 0.0);
        };

        let position = self.position();
        (
            source_position.x - position.x,
            source_position.z - position.z,
        )
    }

    /// Applies knockback velocity in the direction (`xd`, `zd`), scaled by
    /// `power` and reduced by knockback resistance.
    fn knockback(&self, mut power: f64, mut xd: f64, mut zd: f64) {
        power *= 1.0 - self.knockback_resistance();
        if power <= 0.0 {
            return;
        }

        while xd * xd + zd * zd < KNOCKBACK_DIRECTION_EPSILON_SQ {
            xd = (rand::random::<f64>() - rand::random::<f64>()) * 0.01;
            zd = (rand::random::<f64>() - rand::random::<f64>()) * 0.01;
        }

        let old_velocity = self.velocity();
        let delta_vector = DVec3::new(xd, 0.0, zd).normalize() * power;
        self.set_velocity(DVec3::new(
            old_velocity.x / 2.0 - delta_vector.x,
            if self.on_ground() {
                0.4_f64.min(old_velocity.y / 2.0 + power)
            } else {
                old_velocity.y
            },
            old_velocity.z / 2.0 - delta_vector.z,
        ));
        self.mark_velocity_sync();
    }

    /// Returns vanilla knockback resistance.
    fn knockback_resistance(&self) -> f64 {
        self.attributes()
            .lock()
            .required_value(vanilla_attributes::KNOCKBACK_RESISTANCE)
    }

    /// Applies a client-visible damage knockback indication in the given direction.
    fn indicate_damage(&self, _xd: f64, _zd: f64) {}

    /// Returns the chunk used for vanilla nearby hurt broadcasts.
    fn hurt_broadcast_chunk(&self) -> ChunkPos {
        ChunkPos::from_entity_pos(self.position())
    }

    /// Broadcasts vanilla damage-event metadata near this entity.
    fn broadcast_damage_event(&self, world: &World, source: &DamageSource) {
        world.broadcast_to_nearby(
            self.hurt_broadcast_chunk(),
            CDamageEvent {
                entity_id: self.id(),
                source_type_id: source.damage_type.id() as i32,
                source_cause_id: source
                    .causing_entity()
                    .map_or(0, |entity| entity.id().wrapping_add(1)),
                source_direct_id: source
                    .direct_entity()
                    .map_or(0, |entity| entity.id().wrapping_add(1)),
                source_position: source.source_position_raw(),
            },
            None,
        );
    }

    /// Uses a held death-protection item to survive lethal damage. Returns whether one was used.
    fn check_totem_death_protection(&self, source: &DamageSource) -> bool {
        if source.bypasses_invulnerability() {
            return false;
        }

        let mut used = None;
        for slot in [EquipmentSlot::MainHand, EquipmentSlot::OffHand] {
            self.with_equipment_slot_mut(slot, &mut |stack| {
                if let Some(protection) = stack.get(DEATH_PROTECTION).cloned() {
                    used = Some((protection, stack.clone()));
                    stack.shrink(1);
                }
            });
            if used.is_some() {
                break;
            }
        }
        let Some((protection, protection_item)) = used else {
            return false;
        };

        if let Some(player) = self.as_player() {
            player.award_stat(&vanilla_stat_types::ITEM_USED, protection_item.item());
            // TODO: trigger the `used_totem` advancement criterion once advancements exist.
            if protection_item
                .get(USE_EFFECTS)
                .is_some_and(|effects| effects.interact_vibrations)
            {
                self.game_event(&vanilla_game_events::ITEM_INTERACT_FINISH);
            }
        }

        self.set_health(1.0);
        if let (Some(world), Some(entity)) = (self.level(), self.as_living_entity()) {
            for effect in protection.death_effects() {
                apply_consume_effect(effect, &world, entity);
            }
        }
        self.broadcast_entity_event(EntityStatus::ProtectedFromDeath);
        true
    }

    /// Processes vanilla living death side effects.
    fn die(&self, source: &DamageSource) {
        if self.is_removed() {
            return;
        }
        if !self.living_base().mark_death_processed() {
            return;
        }

        self.handle_killing_blow();

        // Can't directly use &self for &dyn LivingEntity, as the compiler doesn't know if it's Sized.
        // Using a function meant for getting &dyn LivingEntity directly works well here.
        if let Some(world) = self.level()
            && let Some(self_entity) = self.as_living_entity()
        {
            let source_entity = source.causing_entity();
            if source_entity.is_none_or(|entity| entity.killed_entity(&world, self_entity, source))
            {
                self.game_event(&vanilla_game_events::ENTITY_DIE);
                self.drop_all_death_loot(source);
                // TODO: Create wither rose for killer
            }
        }

        self.broadcast_entity_event(EntityStatus::Death);
        self.set_pose(EntityPose::Dying);
    }

    /// Runs vanilla `LivingEntity.handleKillingBlow`.
    ///
    /// Vanilla's body is `this.dead = true`, which [`Self::die`] has already done
    /// atomically by the time this runs. The hook exists for the subclasses that
    /// replace it: bosses playing a death animation clamp their health and enter a
    /// dying state here instead of falling over.
    fn handle_killing_blow(&self) {}

    /// Returns vanilla `LivingEntity.shouldDropLoot`.
    /// Returns whether this entity should drop loot on death: not a baby,
    /// and the mob-drops game rule allows it.
    fn should_drop_loot(&self, world: &World) -> bool {
        !self.is_baby() && world.get_game_rule(&MOB_DROPS)
    }

    /// Returns whether this entity should drop experience on death: not a baby.
    fn should_drop_experience(&self) -> bool {
        !self.is_baby()
    }

    /// Returns whether this entity always drops experience regardless of the
    /// player-kill requirement; false by default.
    fn is_always_experience_dropper(&self) -> bool {
        false
    }

    /// Marks this entity to skip dropping experience on death.
    fn skip_drop_experience(&self) {
        self.living_base().skip_drop_experience();
    }

    /// Returns whether this entity has been marked to skip dropping experience.
    fn was_experience_consumed(&self) -> bool {
        self.living_base().was_experience_consumed()
    }

    /// Returns the base experience reward for killing this entity, using the
    /// animal-specific reward when applicable.
    fn base_experience_reward(&self) -> i32 {
        if let Some(animal) = self.as_animal() {
            return animal.base_experience_reward_animal();
        }

        self.as_mob().map_or(0, Mob::base_experience_reward_mob)
    }

    /// Returns the experience reward for this entity's death; currently
    /// equal to the base reward (see TODO).
    fn experience_reward(&self, _world: &World, _killer_entity: Option<&dyn Entity>) -> i32 {
        // TODO: Apply EnchantmentHelper.processMobExperience once enchantment
        // value-effect hooks can receive the killer/living-entity context.
        self.base_experience_reward()
    }

    /// Runs the currently implemented subset of vanilla `LivingEntity.dropAllDeathLoot`.
    fn drop_all_death_loot(&self, source: &DamageSource) {
        let Some(world) = self.level() else {
            return;
        };
        if self.should_drop_loot(world.as_ref()) {
            let killed_by_player = self.last_hurt_by_player_memory_time() > 0;
            self.drop_from_loot_table(source, killed_by_player);
            self.drop_custom_death_loot(source, killed_by_player);
            if let Some(mob) = self.as_mob() {
                mob.drop_custom_death_loot_mob(source, killed_by_player);
            }
        }
        self.drop_experience(&world, source.causing_entity().map(AsRef::as_ref));
        // TODO: Drop non-mob equipment overrides once those foundations exist.
    }

    /// Awards experience for this entity's death when eligible, spawning an experience orb.
    fn drop_experience(&self, world: &Arc<World>, killer_entity: Option<&dyn Entity>) {
        if self.was_experience_consumed() {
            return;
        }

        let should_drop = self.is_always_experience_dropper()
            || self.last_hurt_by_player_memory_time() > 0
                && self.should_drop_experience()
                && world.get_game_rule(&MOB_DROPS);
        if !should_drop {
            return;
        }

        let reward = self.experience_reward(world, killer_entity);
        if reward > 0 {
            ExperienceOrbEntity::award(world, self.position(), reward);
        }
    }

    /// Returns this entity's death loot table: a mob's custom override if
    /// set, otherwise the default table for its entity type.
    fn death_loot_table(&self) -> Option<LootTableRef> {
        if let Some(mob) = self.as_mob()
            && mob.has_custom_death_loot_table()
        {
            return mob.custom_death_loot_table();
        }

        let entity_type = self.entity_type();
        let loot_key = Identifier::vanilla(format!("entities/{}", entity_type.key.path));
        LOOT_TABLES.by_key(&loot_key)
    }

    /// Returns the loot-table seed for this entity's death loot, if it's a mob.
    fn death_loot_table_seed(&self) -> i64 {
        self.as_mob().map_or(0, Mob::death_loot_table_seed)
    }

    /// Rolls and spawns this entity's death-loot drops from its loot table,
    /// seeded deterministically when a loot-table seed is set.
    fn drop_from_loot_table(&self, source: &DamageSource, killed_by_player: bool) {
        let Some(world) = self.level() else {
            return;
        };
        let has_custom_death_loot_table =
            self.as_mob().is_some_and(Mob::has_custom_death_loot_table);
        let Some(loot_table) = self.death_loot_table() else {
            if has_custom_death_loot_table && let Some(mob) = self.as_mob() {
                mob.clear_custom_death_loot_table();
            }
            return;
        };

        let seed = self.death_loot_table_seed();
        let drops = world.with_loot_random(Some(loot_table), seed, |rng| {
            death_loot_items_with_rng(
                self,
                loot_table,
                world.as_ref(),
                source,
                killed_by_player,
                rng,
            )
        });

        if has_custom_death_loot_table && let Some(mob) = self.as_mob() {
            mob.clear_custom_death_loot_table();
        }

        let drops = drops.unwrap_or_else(|error| {
            log::error!("Failed to generate death loot {}: {error}", loot_table.key);
            Vec::new()
        });
        for item_stack in drops {
            self.spawn_at_location(item_stack, 0.0);
        }
    }

    /// Hook for non-mob custom death loot.
    fn drop_custom_death_loot(&self, _source: &DamageSource, _killed_by_player: bool) {}

    /// Ticks the vanilla living death animation and removes the entity at completion.
    fn tick_death(&self) {
        let death_time = self.living_base().increment_death_time();
        if death_time >= DEATH_DURATION && !self.is_removed() {
            self.broadcast_entity_event(EntityStatus::Poof);
            self.set_removed(RemovalReason::Killed);
        }
    }

    /// Gets the absorption amount (extra health from effects like absorption).
    fn get_absorption_amount(&self) -> f32 {
        self.living_base().absorption_amount()
    }

    /// Sets the absorption amount.
    fn set_absorption_amount(&self, amount: f32) {
        self.living_base().set_absorption_amount(amount);
    }

    /// Returns the small or big fall sound based on `damage`.
    fn fall_damage_sound(&self, damage: i32) -> SoundEventRef {
        let (small, big) = self.fall_sounds();
        if damage > 4 { big } else { small }
    }

    /// Plays the sound of the block this entity is standing in/on after a fall.
    fn play_block_fall_sound(&self) {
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

    /// Applies fall damage to a living entity, factoring in effects that reduce or negate it.
    fn cause_living_fall_damage(
        &self,
        fall_distance: f64,
        damage_modifier: f32,
        source: &DamageSource,
    ) -> bool {
        let effective_fall_distance =
            if let Some(impact_pos) = self.living_base().current_impulse_impact_pos() {
                let effective_fall_distance = fall_distance.min(impact_pos.y - self.position().y);
                if effective_fall_distance <= 0.0 {
                    self.reset_current_impulse_context();
                } else {
                    self.try_reset_current_impulse_context();
                }
                effective_fall_distance
            } else {
                fall_distance
            };

        if self.is_fall_damage_immune() {
            return false;
        }

        self.propagate_fall_to_passengers(effective_fall_distance, damage_modifier, source);

        let attributes = self.attributes().lock();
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

        self.reset_current_impulse_context();
        self.play_sound(self.fall_damage_sound(damage), 1.0, 1.0);
        self.play_block_fall_sound();
        if let Some(world) = self.level() {
            self.hurt(&world, source, damage as f32);
        }
        true
    }

    /// Gets the entity's armor value from the attribute system.
    fn get_armor_value(&self) -> i32 {
        self.attributes()
            .lock()
            .get_value(vanilla_attributes::ARMOR)
            .unwrap_or(0.0) as i32
    }

    /// Gets the gravity value from the attribute system.
    fn get_attribute_gravity(&self) -> f64 {
        self.attributes()
            .lock()
            .required_value(vanilla_attributes::GRAVITY)
    }

    /// Returns this entity's gravity, reduced while falling under Slow Falling.
    fn get_effective_gravity(&self) -> f64 {
        let gravity = self.get_gravity();
        if self.velocity().y <= 0.0 && self.has_mob_effect(vanilla_mob_effects::SLOW_FALLING) {
            gravity.min(0.01)
        } else {
            gravity
        }
    }

    /// Checks if the entity can be affected by potions.
    fn is_affected_by_potions(&self) -> bool {
        !self.is_dead_or_dying()
    }

    /// Returns whether healing and harm effects are inverted for this entity (e.g. undead mobs).
    fn is_inverted_heal_and_harm(&self) -> bool {
        REGISTRY
            .entity_types
            .is_in_tag(self.entity_type(), EntityTypeTag::INVERTED_HEALING_AND_HARM)
    }

    /// Returns vanilla base `LivingEntity.canBeAffected` eligibility.
    fn default_can_be_affected(&self, effect: &MobEffectInstance) -> bool {
        if REGISTRY
            .entity_types
            .is_in_tag(self.entity_type(), EntityTypeTag::IMMUNE_TO_INFESTED)
        {
            return effect.effect() != vanilla_mob_effects::INFESTED;
        }
        if REGISTRY
            .entity_types
            .is_in_tag(self.entity_type(), EntityTypeTag::IMMUNE_TO_OOZING)
        {
            return effect.effect() != vanilla_mob_effects::OOZING;
        }
        if REGISTRY
            .entity_types
            .is_in_tag(self.entity_type(), EntityTypeTag::IGNORES_POISON_AND_REGEN)
        {
            return effect.effect() != vanilla_mob_effects::REGENERATION
                && effect.effect() != vanilla_mob_effects::POISON;
        }

        true
    }

    /// Returns whether this entity accepts a mob-effect instance.
    ///
    /// Concrete entities override this for vanilla class-specific immunities.
    fn can_be_affected(&self, effect: &MobEffectInstance) -> bool {
        self.default_can_be_affected(effect)
    }

    /// Returns whether this entity currently has `effect` active.
    fn has_mob_effect(&self, effect: MobEffectRef) -> bool {
        self.living_base().has_mob_effect(effect)
    }

    /// Returns this entity's active instance of `effect`, if any.
    fn mob_effect(&self, effect: MobEffectRef) -> Option<ActiveMobEffect> {
        self.living_base().mob_effect(effect)
    }

    /// Returns all active vanilla mob effects.
    fn active_mob_effects(&self) -> Vec<ActiveMobEffect> {
        self.living_base().active_mob_effects()
    }

    /// Sets active vanilla mob-effect state.
    fn set_mob_effect(&self, effect: MobEffectRef, amplifier: i32) {
        self.add_mob_effect(MobEffectInstance::new(effect, amplifier));
    }

    /// Adds or updates active vanilla mob-effect state.
    fn add_mob_effect(&self, effect: MobEffectInstance) -> bool {
        self.add_mob_effect_with_source(effect, None)
    }

    /// Adds or updates active vanilla mob-effect state, attributing it to
    /// `source`.
    fn add_mob_effect_with_source(
        &self,
        effect: MobEffectInstance,
        source: Option<&dyn Entity>,
    ) -> bool {
        if !self.can_be_affected(&effect) {
            return false;
        }
        let (effect_key, amplifier) = (effect.effect(), effect.amplifier());
        let result = self.living_base().add_mob_effect(effect);
        // TODO: Trigger CriteriaTriggers.EFFECTS_CHANGED with `source` when `result.changed()`,
        // once the advancement-criteria foundation exists.
        let _ = source;
        let dyn_self = self
            .as_living_entity()
            .expect("Self implements LivingEntity");
        let behavior = MOB_EFFECT_BEHAVIORS.get_behavior(effect_key);
        if result == MobEffectAddResult::Added {
            behavior.on_effect_added(dyn_self, effect_key, amplifier);
        }
        // Calls on_effect_started unconditionally, even when it didn't replace a stronger instance.
        behavior.on_effect_started(dyn_self, amplifier);
        result.changed()
    }

    /// Sets the presence of a vanilla mob effect.
    fn set_mob_effect_active(&self, effect: MobEffectRef, active: bool) {
        if active {
            self.set_mob_effect(effect, 0);
        } else {
            self.remove_mob_effect(effect);
        }
    }

    /// Removes active vanilla mob-effect state.
    fn remove_mob_effect(&self, effect: MobEffectRef) -> bool {
        self.living_base().remove_mob_effect(effect)
    }

    /// Removes all active vanilla mob-effect.
    fn remove_all_mob_effect(&self) -> bool {
        let active_effect = self.active_mob_effects();

        if active_effect.is_empty() {
            return false;
        }

        for effect in active_effect {
            self.living_base().remove_mob_effect(effect.effect());
        }

        true
    }

    /// Ticks vanilla server-side mob-effect behavior and durations.
    fn tick_mob_effects(&self) {
        let world = self.level();
        let dyn_self = self
            .as_living_entity()
            .expect("Self implements LivingEntity");
        for effect in self.active_mob_effects() {
            if !effect.has_remaining_duration() {
                self.living_base().tick_mob_effect_duration(effect.effect());
                continue;
            }

            if effect.should_apply_effect_tick_this_tick(self.tick_count())
                && world
                    .as_deref()
                    .is_some_and(|world| !effect.apply_effect_tick(world, dyn_self))
            {
                self.remove_mob_effect(effect.effect());
                continue;
            }

            self.living_base().tick_mob_effect_duration(effect.effect());
        }
    }

    /// Returns whether vanilla effects keep this entity from drowning.
    fn has_water_breathing(&self) -> bool {
        self.has_mob_effect(vanilla_mob_effects::WATER_BREATHING)
            || self.has_mob_effect(vanilla_mob_effects::CONDUIT_POWER)
            || self.has_mob_effect(vanilla_mob_effects::BREATH_OF_THE_NAUTILUS)
    }

    /// Returns whether active vanilla effects refill this entity's air supply.
    fn should_effects_refill_air_supply(&self) -> bool {
        !self.has_mob_effect(vanilla_mob_effects::BREATH_OF_THE_NAUTILUS)
            || self.has_mob_effect(vanilla_mob_effects::WATER_BREATHING)
            || self.has_mob_effect(vanilla_mob_effects::CONDUIT_POWER)
    }

    /// Returns whether this entity's type can breathe underwater.
    fn can_breathe_underwater(&self) -> bool {
        self.entity_type().flags.can_breathe_underwater
    }

    /// Returns whether this entity can lose air and take drowning damage.
    fn can_drown_in_water(&self) -> bool {
        if self.can_breathe_underwater() || self.has_water_breathing() {
            return false;
        }

        !self
            .as_player()
            .is_some_and(|player| player.abilities.lock().invulnerable)
    }

    /// Returns whether the entity's eye block is a bubble column.
    fn is_eye_in_bubble_column(&self) -> bool {
        let Some(world) = self.level() else {
            return false;
        };

        world
            .get_block_state(BlockPos::new(
                self.position().x.floor() as i32,
                self.get_eye_y().floor() as i32,
                self.position().z.floor() as i32,
            ))
            .get_block()
            == &vanilla_blocks::BUBBLE_COLUMN
    }

    /// Decreases air supply while drowning, occasionally skipped when the oxygen bonus effect applies.
    fn decrease_air_supply(&self, current_supply: i32) -> i32 {
        let oxygen_bonus = self
            .attributes()
            .lock()
            .get_value(vanilla_attributes::OXYGEN_BONUS)
            .unwrap_or(0.0);
        if oxygen_bonus > 0.0 && rand::random::<f64>() >= 1.0 / (oxygen_bonus + 1.0) {
            current_supply
        } else {
            current_supply - 1
        }
    }

    /// Refills air supply while out of water, capped at the entity's maximum.
    fn increase_air_supply(&self, current_supply: i32) -> i32 {
        (current_supply + 4).min(self.max_air_supply())
    }

    /// Returns whether air supply has dropped low enough to start dealing drowning damage.
    fn should_take_drowning_damage(&self) -> bool {
        self.air_supply() <= -20
    }

    /// Ticks vanilla living air-supply and drowning behavior from `baseTick`.
    fn tick_living_air_supply(&self) {
        if !LivingEntity::is_alive(self) {
            return;
        }

        let eye_in_water = self.is_eye_in_water() && !self.is_eye_in_bubble_column();
        if eye_in_water {
            if self.can_drown_in_water() {
                self.set_air_supply(self.decrease_air_supply(self.air_supply()));
                if self.should_take_drowning_damage() {
                    self.set_air_supply(0);
                    self.broadcast_entity_event(EntityStatus::DrownParticles);
                    if let Some(world) = self.level() {
                        self.hurt(
                            &world,
                            &DamageSource::environment(&vanilla_damage_types::DROWN),
                            2.0,
                        );
                    }
                }
            } else if self.air_supply() < self.max_air_supply()
                && self.should_effects_refill_air_supply()
            {
                self.set_air_supply(self.increase_air_supply(self.air_supply()));
            }

            if self
                .vehicle()
                .is_some_and(|vehicle| vehicle.dismounts_underwater())
            {
                self.stop_riding();
            }
            return;
        }

        if self.air_supply() < self.max_air_supply() {
            self.set_air_supply(self.increase_air_supply(self.air_supply()));
        }
    }

    /// Returns whether the entity is suffocating in a wall, ignoring the check while sleeping.
    fn is_in_wall(&self) -> bool {
        !self.is_sleeping() && Entity::is_in_wall(self)
    }

    /// Applies vanilla living in-wall damage from `baseTick`.
    fn tick_in_wall_damage(&self) {
        if !LivingEntity::is_alive(self) || !LivingEntity::is_in_wall(self) {
            return;
        }

        if let Some(world) = self.level() {
            self.hurt(
                &world,
                &DamageSource::environment(&vanilla_damage_types::IN_WALL),
                1.0,
            );
        }
    }

    /// Applies vanilla living environmental damage in `LivingEntity.baseTick` order.
    fn tick_living_environmental_damage(&self) {
        if !LivingEntity::is_alive(self) {
            return;
        }

        if LivingEntity::is_in_wall(self) {
            self.tick_in_wall_damage();
        } else if self.as_player().is_some()
            && let Some(world) = self.level()
        {
            let border = world.world_border_snapshot();
            let position = self.position();
            if let Some(damage) =
                border.outside_damage_amount(position.x, position.z, self.bounding_box())
            {
                self.hurt(
                    &world,
                    &DamageSource::environment(&vanilla_damage_types::OUTSIDE_BORDER),
                    damage,
                );
            }
        }

        self.tick_living_air_supply();
    }

    /// Returns whether water or rain damages this entity each AI tick.
    fn is_sensitive_to_water(&self) -> bool {
        self.entity_type().flags.is_sensitive_to_water
    }

    /// Returns whether this entity is affected by fluid physics; true by default.
    fn is_affected_by_fluids(&self) -> bool {
        true
    }

    /// Returns whether this entity can stand on the given fluid's surface; false by default.
    fn can_stand_on_fluid(&self, _fluid_state: FluidState) -> bool {
        false
    }

    /// Checks if the entity is currently using an item.
    fn is_using_item(&self) -> bool {
        false
    }

    /// Stops active item use without calling item hooks.
    fn stop_using_item(&self) {
        self.living_base().stop_using_item();
    }

    /// Checks if the entity is blocking with a shield or similar item.
    fn is_blocking(&self) -> bool {
        self.get_item_blocking_with().is_some()
    }

    /// Returns the hand and stack this entity is blocking with, once the
    /// item's block delay has elapsed.
    fn get_item_blocking_with(&self) -> Option<(InteractionHand, ItemStack)> {
        if !self.is_using_item() {
            return None;
        }
        let user = self.as_living_entity()?;
        let active = self.living_base().active_item_use()?;
        let mut blocking_item = None;
        self.with_equipment_slot(active.hand().into(), &mut |item| {
            if item.item() == active.item()
                && let Some(blocks_attacks) = item.get(BLOCKS_ATTACKS)
            {
                blocking_item = Some((item.clone(), blocks_attacks.block_delay_ticks()));
            }
        });
        // Use duration is read outside the equipment lock so behaviors may inspect the user.
        let (use_item, block_delay_ticks) = blocking_item?;
        let use_duration = ITEM_BEHAVIORS
            .get_behavior(use_item.item())
            .get_use_duration(&use_item, user);
        (use_duration - active.remaining_ticks() >= block_delay_ticks)
            .then_some((active.hand(), use_item))
    }

    /// Checks if the entity is fall flying (using elytra).
    fn is_fall_flying(&self) -> bool {
        self.living_base().is_fall_flying()
    }

    /// Sets whether this entity is fall flying.
    fn set_fall_flying(&self, fall_flying: bool) {
        self.set_shared_fall_flying(fall_flying);
        self.living_base().set_fall_flying(fall_flying);
    }

    /// Returns ticks this entity has been fall-flying.
    fn fall_flying_ticks(&self) -> i32 {
        self.living_base().fall_flying_ticks()
    }

    /// Visits the item in a vanilla living-entity equipment slot.
    fn with_equipment_slot(&self, slot: EquipmentSlot, visitor: &mut dyn FnMut(&ItemStack)) {
        let equipment = self.living_base().equipment().lock();
        visitor(equipment.get_ref(slot));
    }

    /// Returns whether the item in this entity's main hand matches `predicate`.
    fn is_holding(&self, predicate: &mut dyn FnMut(&ItemStack) -> bool) -> bool {
        let mut holding = false;
        self.with_equipment_slot(EquipmentSlot::MainHand, &mut |item_stack| {
            holding = predicate(item_stack);
        });
        if holding {
            return true;
        }

        self.with_equipment_slot(EquipmentSlot::OffHand, &mut |item_stack| {
            holding = predicate(item_stack);
        });
        holding
    }

    /// Ticks every equipped item.
    fn tick_equipment(&self) {
        let (Some(world), Some(owner)) = (self.level(), self.as_living_entity()) else {
            return;
        };
        InventoryTickContext::tick_equipment(&world, owner, EquipmentSlot::ALL);
    }

    /// Mutates the item in a vanilla living-entity equipment slot.
    fn with_equipment_slot_mut(
        &self,
        slot: EquipmentSlot,
        visitor: &mut dyn FnMut(&mut ItemStack),
    ) {
        let mut equipment = self.living_base().equipment().lock();
        visitor(equipment.get_mut(slot));
    }

    /// Returns whether this entity currently has an item in `slot`.
    fn has_item_in_slot(&self, slot: EquipmentSlot) -> bool {
        let mut has_item = false;
        self.with_equipment_slot(slot, &mut |item_stack| {
            has_item = !item_stack.is_empty();
        });
        has_item
    }

    /// Returns whether vanilla allows this entity to use `slot`.
    fn can_use_slot(&self, _slot: EquipmentSlot) -> bool {
        true
    }

    /// Returns the effective vanilla dispenser slot gate for living entities and mobs.
    fn can_dispenser_equip_into_slot(&self, _slot: EquipmentSlot) -> bool {
        self.as_mob().is_none_or(Mob::can_pick_up_loot)
    }

    /// Returns whether a dispenser may auto-equip this item onto this entity:
    /// alive, not a spectator, and the item is dispensable equipment for an
    /// open, usable slot this entity's type accepts.
    fn can_equip_with_dispenser(&self, item_stack: &ItemStack) -> bool {
        if !Entity::is_alive(self) || self.is_spectator() {
            return false;
        }

        let Some(equippable) = item_stack.get_equippable() else {
            return false;
        };
        if !equippable.dispensable {
            return false;
        }

        let slot = equippable.slot;
        self.can_use_slot(slot)
            && equippable.can_be_equipped_by(self.entity_type())
            && !self.has_item_in_slot(slot)
            && self.can_dispenser_equip_into_slot(slot)
    }

    /// Returns whether `item_stack` may be worn in `slot`, defaulting to
    /// holdable-in-main-hand items with no equippable component.
    fn is_equippable_in_slot(&self, item_stack: &ItemStack, slot: EquipmentSlot) -> bool {
        let Some(equippable) = item_stack.get_equippable() else {
            return slot == EquipmentSlot::MainHand && self.can_use_slot(EquipmentSlot::MainHand);
        };

        slot == equippable.slot
            && self.can_use_slot(equippable.slot)
            && equippable.can_be_equipped_by(self.entity_type())
    }

    /// Returns the equip sound Steel can currently resolve for this entity.
    fn equip_sound(&self, slot: EquipmentSlot, stack: &ItemStack) -> Option<SoundEventRef> {
        let equippable = stack.get_equippable()?;
        (slot == equippable.slot)
            .then(|| equippable.equip_sound.registry_ref())
            .flatten()
    }

    /// Applies the sound portion of vanilla's equipment-change hook.
    fn on_equip_item(&self, slot: EquipmentSlot, previous: &ItemStack, stack: &ItemStack) {
        if self.is_spectator()
            || self.is_first_tick()
            || ItemStack::is_same_item_same_components(previous, stack)
        {
            return;
        }

        let Some(sound) = self.equip_sound(slot, stack) else {
            return;
        };
        if self.is_silent() {
            return;
        }
        if let Some(world) = self.level() {
            world.play_sound_at(sound, self.sound_source(), self.position(), 1.0, 1.0, None);
        }
    }

    /// Runs vanilla's equippable `ItemStack.interactLivingEntity` branch.
    fn interact_living_entity_with_equippable(
        &self,
        player: &Player,
        hand: InteractionHand,
    ) -> InteractionResult {
        let item_stack = {
            let inventory = player.inventory.lock();
            let item_stack = inventory.get_item_in_hand(hand);
            item_stack.copy_with_count(item_stack.count())
        };
        let Some(equippable) = item_stack.get_equippable() else {
            return InteractionResult::Pass;
        };
        if !equippable.equip_on_interact {
            return InteractionResult::Pass;
        }

        let slot = equippable.slot;
        if !self.is_equippable_in_slot(&item_stack, slot) || !Entity::is_alive(self) {
            return InteractionResult::Pass;
        }

        let equipped = {
            let mut equipment = self.living_base().equipment().lock();
            if !equipment.get_ref(slot).is_empty() {
                return InteractionResult::Pass;
            }

            let mut inventory = player.inventory.lock();
            if !self.is_equippable_in_slot(inventory.get_item_in_hand(hand), slot) {
                return InteractionResult::Pass;
            }

            let equipped = inventory.split_item_in_hand(hand, 1);
            if equipped.is_empty() {
                return InteractionResult::Pass;
            }

            equipment.set(slot, equipped);
            equipment.get_ref(slot).copy_with_count(1)
        };

        self.on_equip_item(slot, &ItemStack::empty(), &equipped);
        if let Some(mob) = self.as_mob() {
            mob.set_guaranteed_drop(slot);
        }
        // TODO: Emit EQUIP game event once game-event dispatch is implemented.
        InteractionResult::Success
    }

    /// Refreshes transient item and enchantment attribute modifiers for one equipment slot.
    fn refresh_equipment_attribute_modifiers(&self, slot: EquipmentSlot) {
        self.with_equipment_slot(slot, &mut |item_stack| {
            self.living_base()
                .refresh_equipment_attribute_modifiers(slot, item_stack);
        });
    }

    /// Detects and applies Vanilla living-equipment changes once per tick.
    fn detect_equipment_updates(&self) {
        let mut changes = self.living_base().collect_equipment_changes();
        if changes.is_empty() {
            return;
        }

        for (slot, _, current) in &changes {
            self.living_base()
                .refresh_equipment_attribute_modifiers(*slot, current);
        }

        let main_hand = changes
            .iter()
            .find(|(slot, _, _)| *slot == EquipmentSlot::MainHand);
        let offhand = changes
            .iter()
            .find(|(slot, _, _)| *slot == EquipmentSlot::OffHand);
        let hands_swapped = main_hand.zip(offhand).is_some_and(
            |((_, previous_main, current_main), (_, previous_off, current_off))| {
                ItemStack::matches(current_main, previous_off)
                    && ItemStack::matches(current_off, previous_main)
            },
        );

        if hands_swapped {
            if let Some(world) = self.level() {
                world.broadcast_to_entity_trackers(
                    self.id(),
                    CEntityEvent {
                        entity_id: self.id(),
                        event: EntityStatus::SwapHands,
                    },
                    None,
                );
            }
            changes.retain(|(slot, _, _)| {
                !matches!(slot, EquipmentSlot::MainHand | EquipmentSlot::OffHand)
            });
        }

        self.living_base().queue_equipment_changes(
            changes
                .into_iter()
                .map(|(slot, _, current)| (slot, current)),
        );
    }

    /// Packs non-empty living equipment slots for initial spawn pairing.
    fn pack_living_equipment(&self) -> Vec<EquipmentSlotItem> {
        equipment_items_to_packet_items(self.living_base().equipment().lock().non_empty_items())
    }

    /// Drains dirty living equipment slots for tracker sync.
    fn drain_dirty_living_equipment(&self) -> Vec<EquipmentSlotItem> {
        equipment_items_to_packet_items(self.living_base().drain_equipment_changes())
    }

    /// Returns whether equipment durability should be skipped for this entity.
    fn has_infinite_materials(&self) -> bool {
        false
    }

    /// Mirrors vanilla `LivingEntity.handleExtraItemsCreatedOnUse`,
    /// which is a no-op for non-player mobs.
    fn handle_extra_items_created_on_use(&self, _extra: ItemStack) {}

    /// Called after an equipped item breaks.
    ///
    /// The broken stack may already have been replaced in the slot, so remove
    /// the slot's installed modifiers instead of re-reading the hand item.
    fn on_equipped_item_broken(&self, _item: ItemRef, slot: EquipmentSlot) {
        self.broadcast_entity_event(slot.into());
        self.living_base()
            .remove_equipment_attribute_modifiers(slot);
    }

    /// Returns vanilla `LivingEntity.canFreeze()` after concrete entity exemptions.
    ///
    /// Vanilla keeps the entity-type freeze immunity on `Entity` and the equipment
    /// immunity on `LivingEntity`. Steel keeps this helper separate so concrete
    /// `Entity::can_freeze` implementations can delegate without downcasting.
    fn default_living_can_freeze(&self) -> bool {
        for slot in EquipmentSlot::ALL {
            if !slot.is_armor() {
                continue;
            }
            let mut is_freeze_immune = false;
            self.with_equipment_slot(slot, &mut |item_stack| {
                is_freeze_immune = REGISTRY
                    .items
                    .is_in_tag(item_stack.item(), ItemTag::FREEZE_IMMUNE_WEARABLES);
            });

            if is_freeze_immune {
                return false;
            }
        }

        self.default_can_freeze()
    }

    /// Returns whether the block this entity is standing on is non-air,
    /// required for the powder-snow speed penalty to apply.
    fn is_on_non_air_block_for_frost(&self) -> bool {
        let Some(world) = self.level() else {
            return false;
        };
        let Some(pos) = self.on_pos_legacy() else {
            return false;
        };

        world.get_block_state(pos).get_block() != &vanilla_blocks::AIR
    }

    /// Removes the powder snow speed penalty modifier.
    fn remove_frost(&self) {
        self.attributes().lock().remove_modifier(
            vanilla_attributes::MOVEMENT_SPEED,
            &SPEED_MODIFIER_POWDER_SNOW_ID,
        );
    }

    /// Applies the powder snow speed penalty modifier if the entity is frozen and can freeze.
    fn try_add_frost(&self) {
        if !self.is_on_non_air_block_for_frost() || self.ticks_frozen() <= 0 {
            return;
        }

        self.attributes().lock().add_modifier(
            vanilla_attributes::MOVEMENT_SPEED,
            AttributeModifier {
                id: SPEED_MODIFIER_POWDER_SNOW_ID,
                amount: f64::from(-0.05_f32 * self.percent_frozen()),
                operation: AttributeModifierOperation::AddValue,
            },
            false,
        );
    }

    /// Ticks freeze-related state each AI step: cools `ticks_frozen` when not
    /// in powder snow (or unable to freeze), then refreshes the powder-snow
    /// speed penalty.
    fn tick_freezing(&self) {
        if !self.is_in_powder_snow() || !self.can_freeze() {
            self.set_ticks_frozen((self.ticks_frozen() - 2).max(0));
        }

        self.remove_frost();
        self.try_add_frost();
        if self.tick_count() % 40 == 0
            && self.is_fully_frozen()
            && self.can_freeze()
            && let Some(world) = self.level()
        {
            self.hurt(
                &world,
                &DamageSource::environment(&vanilla_damage_types::FREEZE),
                1.0,
            );
        }
    }

    /// Runs vanilla `LivingEntity.tick`.
    ///
    /// The default `Entity::tick` dispatches living entities here.
    fn tick_living_entity(&self, entity: &SharedEntity) {
        self.default_tick();
        self.tick_stuck_arrow_count();
        self.living_base().decrement_invulnerable_time();

        if self.is_dead_or_dying() {
            self.tick_death();
        }

        self.tick_mob_effects();
        self.detect_equipment_updates();

        if !self.is_removed() {
            self.ai_step(entity);
        }

        self.tick_living_state();
    }

    /// Ticks living-entity counters after movement.
    fn tick_living_state(&self) {
        if let Some(mob) = self.as_mob() {
            mob.tick_body_rotation_control();
        }
        self.living_base()
            .tick_fall_flying_state(self.is_fall_flying());
        self.refresh_dirty_attributes();
        self.living_base().tick_post_impulse_grace_time();
        self.living_base().tick_last_hurt_by_player_memory();
        self.living_base()
            .tick_living_combat_memory(self.level().as_deref(), self.tick_count());
        if self.tick_count() % TICKS_PER_SECOND == 0 {
            self.recheck_combat_status();
        }
    }

    /// Returns whether the given item in the given slot allows elytra-style gliding.
    fn can_glide_using(&self, item_stack: &ItemStack, slot: EquipmentSlot) -> bool {
        let Some(equippable) = item_stack.get_equippable() else {
            return false;
        };

        item_stack.has(GLIDER) && equippable.slot == slot && !item_stack.next_damage_will_break()
    }

    /// Returns whether the item in `slot` can be used for vanilla gliding.
    fn can_glide_using_equipment_slot(&self, slot: EquipmentSlot) -> bool {
        let mut can_glide = false;
        self.with_equipment_slot(slot, &mut |item_stack| {
            can_glide = self.can_glide_using(item_stack, slot);
        });
        can_glide
    }

    /// Damages a random equipped item slot that's currently enabling this
    /// entity to glide, breaking it if durability runs out.
    fn damage_random_glider(&self) {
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

    /// Returns whether this entity meets the base conditions to glide: not
    /// grounded, not a passenger, not levitating, and wearing something that
    /// allows gliding.
    fn default_can_glide(&self) -> bool {
        !self.on_ground()
            && !self.is_passenger()
            && !self.has_mob_effect(vanilla_mob_effects::LEVITATION)
            && EquipmentSlot::ALL
                .iter()
                .any(|&slot| self.can_glide_using_equipment_slot(slot))
    }

    /// Returns whether the entity currently meets the conditions to glide with an elytra.
    fn can_glide(&self) -> bool {
        self.default_can_glide()
    }

    /// Puts the entity into the fall-flying (elytra gliding) state.
    fn start_fall_flying(&self) {
        self.set_fall_flying(true);
    }

    /// Attempts to start fall flying if the entity isn't already gliding, can glide, and isn't in water.
    fn try_to_start_fall_flying(&self) -> bool {
        if !self.is_fall_flying() && self.can_glide() && !self.is_in_water() {
            self.start_fall_flying();
            return true;
        }

        false
    }

    /// Returns the last climbable block position this living entity touched.
    fn last_climbable_pos(&self) -> Option<BlockPos> {
        self.living_base().last_climbable_pos()
    }

    /// Records or clears the last climbable block position this living entity touched.
    fn set_last_climbable_pos(&self, pos: Option<BlockPos>) {
        self.living_base().set_last_climbable_pos(pos);
    }

    /// Returns whether this entity is currently touching a climbable block;
    /// always false for spectators.
    fn default_living_on_climbable(&self) -> bool {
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
    fn should_discard_friction(&self) -> bool {
        self.living_base().should_discard_friction()
    }

    /// Sets whether vanilla living travel should skip friction damping.
    fn set_discard_friction(&self, discard_friction: bool) {
        self.living_base().set_discard_friction(discard_friction);
    }

    /// Returns whether this living entity is currently applying jump input.
    fn is_jumping(&self) -> bool {
        self.living_base().is_jumping()
    }

    /// Sets whether this living entity is currently applying jump input.
    fn set_jumping(&self, jumping: bool) {
        self.living_base().set_jumping(jumping);
    }

    /// Returns vanilla living travel input.
    fn travel_input(&self) -> LivingTravelInput {
        self.living_base().travel_input()
    }

    /// Sets vanilla living travel input.
    fn set_travel_input(&self, input: LivingTravelInput) {
        self.living_base().set_travel_input(input);
    }

    /// Applies horizontal damping to the entity's stored travel input for this tick.
    fn apply_input(&self) {
        self.living_base().dampen_travel_input();
    }

    /// Returns vanilla jump cooldown ticks.
    fn no_jump_delay(&self) -> i32 {
        self.living_base().no_jump_delay()
    }

    /// Sets vanilla jump cooldown ticks.
    fn set_no_jump_delay(&self, ticks: i32) {
        self.living_base().set_no_jump_delay(ticks);
    }

    /// Decrements vanilla jump cooldown once per living AI step.
    fn tick_no_jump_delay(&self) {
        self.living_base().tick_no_jump_delay();
    }

    /// returns the remaining hurt animation ticks
    fn hurt_time(&self) -> i32 {
        self.living_base().hurt_time()
    }

    /// Returns vanilla `LivingEntity.isImmobile()`.
    /// Returns whether this entity is immobile because it's dead or dying.
    fn default_is_immobile(&self) -> bool {
        self.is_dead_or_dying()
    }

    /// Returns whether this entity is currently immobile.
    fn is_immobile(&self) -> bool {
        self.default_is_immobile()
    }

    /// Zeroes out velocity components too small to matter, using a stricter
    /// horizontal threshold for players than other entities.
    fn apply_living_velocity_thresholds(&self) {
        let movement = self.velocity();
        let mut dx = movement.x;
        let mut dy = movement.y;
        let mut dz = movement.z;

        if self.entity_type() == &vanilla_entities::PLAYER {
            if movement.x * movement.x + movement.z * movement.z < 9.0E-6 {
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

    /// Server AI hook called from vanilla `LivingEntity.aiStep()`.
    fn server_ai_step(&self, _entity: &SharedEntity) {}

    /// Returns the jump-height bonus from the Jump Boost effect, scaling with amplifier.
    fn get_jump_boost_power(&self) -> f32 {
        self.mob_effect(vanilla_mob_effects::JUMP_BOOST)
            .map_or(0.0, |effect| 0.1 * (effect.amplifier() as f32 + 1.0))
    }

    /// Returns jump velocity from the jump-strength attribute, scaled by
    /// `multiplier`, the standing block's jump factor, and Jump Boost.
    fn get_jump_power_with_multiplier(&self, multiplier: f32) -> f32 {
        let jump_strength =
            self.attributes()
                .lock()
                .get_value(vanilla_attributes::JUMP_STRENGTH)
                .unwrap_or(vanilla_attributes::JUMP_STRENGTH.default_value) as f32;
        jump_strength * multiplier * self.block_jump_factor() + self.get_jump_boost_power()
    }

    /// Returns this entity's jump power at the default multiplier.
    fn get_jump_power(&self) -> f32 {
        self.get_jump_power_with_multiplier(1.0)
    }

    /// Applies this entity's jump velocity, unless jump power is negligible.
    fn default_jump_from_ground(&self) {
        let jump_power = self.get_jump_power();
        if jump_power <= 1.0E-5 {
            return;
        }

        let movement = self.velocity();
        self.set_velocity(DVec3::new(
            movement.x,
            movement.y.max(f64::from(jump_power)),
            movement.z,
        ));
        if self.is_sprinting() {
            let angle = self.rotation().0.to_radians();
            self.set_velocity(
                self.velocity()
                    + DVec3::new(
                        -f64::from(trig::sin(angle)) * 0.2,
                        0.0,
                        f64::from(trig::cos(angle)) * 0.2,
                    ),
            );
        }

        self.mark_velocity_sync();
    }

    /// Applies the entity's jump velocity.
    fn jump_from_ground(&self) {
        self.default_jump_from_ground();
    }

    /// Applies downward velocity while submerged and not jumping out of a liquid.
    fn go_down_in_water(&self) {
        self.set_velocity(self.velocity() + DVec3::new(0.0, f64::from(-0.04_f32), 0.0));
    }

    /// Applies upward velocity to jump out of the given liquid.
    fn jump_in_liquid(&self, _fluid_tag: &Tag<Fluid>) {
        self.set_velocity(self.velocity() + DVec3::new(0.0, f64::from(0.04_f32), 0.0));
    }

    /// Handles jump input each AI step: jumps from the ground when clear of
    /// jump delay, or jumps within water/lava when only partially submerged.
    fn handle_living_jump(&self) {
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
        let fluid_jump_threshold = self.get_fluid_jump_threshold();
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

    /// Ticks side effects of a rider controlling this entity, such as steering-based input.
    fn tick_ridden(&self, _controller: &Player, _ridden_input: DVec3) {}

    /// Transforms the rider's raw input into this entity's movement input while ridden.
    fn ridden_input(&self, _controller: &Player, self_input: DVec3) -> DVec3 {
        self_input
    }

    /// Returns the movement speed to use while being ridden.
    fn ridden_speed(&self, _controller: &Player) -> f32 {
        self.get_speed()
    }

    /// Handles movement while this entity is being ridden and steered by a controlling player.
    fn travel_ridden(
        &self,
        entity: &SharedEntity,
        controller: &Player,
        self_input: DVec3,
    ) -> Option<MoveResult> {
        let ridden_input = self.ridden_input(controller, self_input);
        self.tick_ridden(controller, ridden_input);
        if self.can_simulate_movement() {
            self.set_speed(self.ridden_speed(controller));
            return self.travel(entity, ridden_input);
        }

        self.set_velocity(DVec3::ZERO);
        None
    }

    /// Default vanilla-shaped `LivingEntity.aiStep()` movement foundation for overrides.
    ///
    /// This covers the shared travel state Steel currently has; mob AI and
    /// equipment ticking are still separate follow-up work.
    fn default_ai_step(&self, entity: &SharedEntity) -> Option<MoveResult> {
        self.tick_no_jump_delay();
        if !self.can_simulate_movement() {
            self.set_velocity(self.velocity() * 0.98);
        }

        self.tick_equipment();
        self.apply_living_velocity_thresholds();
        self.apply_input();
        if self.is_immobile() {
            self.set_jumping(false);
            let input = self.travel_input();
            self.set_travel_input(LivingTravelInput::new(0.0, input.vertical(), 0.0));
        } else if self.is_effective_ai() {
            self.server_ai_step(entity);
        }

        self.handle_living_jump();

        if self.is_fall_flying() {
            self.update_fall_flying();
        }

        if self.has_mob_effect(vanilla_mob_effects::SLOW_FALLING)
            || self.has_mob_effect(vanilla_mob_effects::LEVITATION)
        {
            self.reset_fall_distance();
        }

        let input = self.travel_input();
        let input = DVec3::new(
            f64::from(input.sideways()),
            f64::from(input.vertical()),
            f64::from(input.forward()),
        );
        let result = if Entity::is_alive(self)
            && let Some(controller_entity) = self.controlling_passenger()
            && let Some(controller) = controller_entity.as_player()
        {
            self.travel_ridden(entity, controller, input)
        } else if self.can_simulate_movement() && self.is_effective_ai() {
            self.travel(entity, input)
        } else {
            None
        };

        self.apply_effects_from_blocks();
        self.tick_freezing();
        self.push_entities();
        if self.is_sensitive_to_water()
            && self.is_in_water_or_rain()
            && let Some(world) = self.level()
        {
            self.hurt(
                &world,
                &DamageSource::environment(&vanilla_damage_types::DROWN),
                WATER_SENSITIVE_DAMAGE,
            );
        }
        result
    }

    /// Runs one AI-driven movement and effect tick for the entity.
    fn ai_step(&self, entity: &SharedEntity) -> Option<MoveResult> {
        self.default_ai_step(entity)
    }

    /// Pushes nearby colliding entities away from this one.
    fn push_entities(&self) {
        EntityPush::push_entities(self);
    }

    /// Pushes against `entities` in the given order. The caller applies cramming damage first.
    fn push_entities_in_order(&self, entities: &[SharedEntity]) {
        EntityPush::push_entities_in_order(self.as_entity_event_source(), entities);
    }

    /// Applies vanilla max entity cramming damage from `LivingEntity.pushEntities()`.
    fn apply_entity_cramming_damage(&self, world: &World, pushable_entities: &[SharedEntity]) {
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

    /// Returns whether this entity is suppressing sliding down a ladder (sneaking on one).
    fn is_suppressing_sliding_down_ladder(&self) -> bool {
        self.is_suppressing_bounce()
    }

    /// Returns a levitation velocity adjustment for `travelInAir`.
    fn levitation_travel_y_delta(&self, movement_y: f64) -> Option<f64> {
        self.mob_effect(vanilla_mob_effects::LEVITATION)
            .map(|effect| (0.05 * f64::from(effect.amplifier() + 1) - movement_y) * 0.2)
    }

    /// Returns whether movement should use fluid physics: currently in water
    /// or lava, affected by fluids, and unable to stand on this fluid.
    fn should_travel_in_fluid(&self, fluid_state: FluidState) -> bool {
        (self.is_in_water() || self.is_in_lava())
            && self.is_affected_by_fluids()
            && !self.can_stand_on_fluid(fluid_state)
    }

    /// Returns the water-movement slowdown multiplier.
    fn get_water_slow_down(&self) -> f32 {
        0.8
    }

    /// Returns the water movement efficiency attribute used by fluid travel.
    fn water_movement_efficiency(&self) -> f32 {
        self.attributes()
            .lock()
            .get_value(vanilla_attributes::WATER_MOVEMENT_EFFICIENCY)
            .unwrap_or(0.0) as f32
    }

    /// Returns whether dolphin's grace should apply to water travel.
    fn has_dolphins_grace(&self) -> bool {
        self.has_mob_effect(vanilla_mob_effects::DOLPHINS_GRACE)
    }

    /// Returns airborne movement speed: scaled from this entity's speed when
    /// ridden by a player, otherwise a small constant.
    fn get_flying_speed(&self) -> f32 {
        if self
            .controlling_passenger()
            .is_some_and(|passenger| passenger.entity_type() == &vanilla_entities::PLAYER)
        {
            self.get_speed() * 0.1
        } else {
            0.02
        }
    }

    /// Returns movement speed adjusted by ground friction; airborne entities
    /// use flying speed instead.
    fn get_friction_influenced_speed(&self, block_friction: f32) -> f32 {
        if self.on_ground() {
            self.get_speed() * (0.216_000_02 / (block_friction * block_friction * block_friction))
        } else {
            self.get_flying_speed()
        }
    }

    /// Returns the vertical friction used by `travelInAir`.
    fn air_travel_vertical_friction(&self, _horizontal_friction: f32) -> f32 {
        // TODO: FlyingAnimal uses horizontal friction here once animal types exist.
        self.get_air_drag() as f32
    }

    /// Clamps movement while on a climbable block: caps horizontal and
    /// downward speed, and resets fall distance; sneaking players holding on
    /// don't slide down non-scaffolding ladders.
    fn handle_on_climbable(&self, movement: DVec3) -> DVec3 {
        if !self.on_climbable() {
            return movement;
        }

        self.reset_fall_distance();
        let Some(world) = self.level() else {
            return movement;
        };
        let block_state = self.in_block_state(&world);
        let mut y = movement.y.max(-0.15);
        if y < 0.0
            && block_state.get_block() != &vanilla_blocks::SCAFFOLDING
            && self.is_suppressing_sliding_down_ladder()
            && self.entity_type() == &vanilla_entities::PLAYER
        {
            y = 0.0;
        }

        DVec3::new(
            movement.x.clamp(-0.15, 0.15),
            y,
            movement.z.clamp(-0.15, 0.15),
        )
    }

    /// Applies gravity using vanilla living-entity effective gravity.
    fn apply_living_travel_gravity(&self) {
        let gravity = self.get_effective_gravity();
        if gravity != 0.0 {
            let mut velocity = self.velocity();
            velocity.y -= gravity;
            self.set_velocity(velocity);
        }
    }

    /// Applies friction-adjusted relative movement and returns the resulting velocity and move result.
    fn handle_relative_friction_and_calculate_movement(
        &self,
        entity: &SharedEntity,
        input: DVec3,
        block_friction: f32,
    ) -> Option<(DVec3, MoveResult)> {
        self.move_relative(self.get_friction_influenced_speed(block_friction), input);
        self.set_velocity(self.handle_on_climbable(self.velocity()));
        let result = Arc::clone(entity).move_entity(MoverType::SelfMovement, self.velocity())?;
        let mut movement = self.velocity();
        if (result.horizontal_collision || self.is_jumping())
            && (self.on_climbable()
                || self.was_in_powder_snow()
                    && PowderSnowBlock::can_entity_walk_on_powder_snow(self))
        {
            movement.y = 0.2;
        }

        Some((movement, result))
    }

    /// Handles movement, gravity, and air friction while the entity is airborne.
    fn travel_in_air(&self, entity: &SharedEntity, input: DVec3) -> Option<MoveResult> {
        let world = self.level()?;
        let pos_below = self.block_pos_below_that_affects_movement()?;
        let block_friction = if self.on_ground() {
            let friction = world.get_block_state(pos_below).get_block().config.friction;
            let modifier =
                self.attributes()
                    .lock()
                    .required_value(vanilla_attributes::FRICTION_MODIFIER) as f32;

            compute_modified_friction(friction, modifier)
        } else {
            1.0
        };
        let (movement, result) =
            self.handle_relative_friction_and_calculate_movement(entity, input, block_friction)?;
        let movement_y = if let Some(levitation_y) = self.levitation_travel_y_delta(movement.y) {
            movement.y + levitation_y
        } else {
            movement.y - self.get_effective_gravity()
        };

        if self.should_discard_friction() {
            self.set_velocity(DVec3::new(movement.x, movement_y, movement.z));
        } else {
            let air_drag_modifier =
                self.attributes()
                    .lock()
                    .required_value(vanilla_attributes::AIR_DRAG_MODIFIER) as f32;
            let horizontal_friction =
                block_friction * compute_modified_friction(0.91, air_drag_modifier);
            let vertical_friction = self.air_travel_vertical_friction(horizontal_friction);

            self.set_velocity(DVec3::new(
                movement.x * f64::from(horizontal_friction),
                movement_y * f64::from(vertical_friction),
                movement.z * f64::from(horizontal_friction),
            ));
        }

        Some(result)
    }

    /// Adjusts vertical movement while falling through a fluid to smooth the fall speed.
    fn get_fluid_falling_adjusted_movement(
        &self,
        base_gravity: f64,
        is_falling: bool,
        movement: DVec3,
    ) -> DVec3 {
        if base_gravity == 0.0 || self.is_sprinting() {
            return movement;
        }

        let y = if is_falling
            && (movement.y - 0.005).abs() >= 0.003
            && (movement.y - base_gravity / 16.0).abs() < 0.003
        {
            -0.003
        } else {
            movement.y - base_gravity / 16.0
        };

        DVec3::new(movement.x, y, movement.z)
    }

    /// Gives the entity an upward boost when it collides horizontally while rising out of a fluid.
    fn jump_out_of_fluid(&self, old_y: f64) {
        if !self.horizontal_collision() {
            return;
        }

        let movement = self.velocity();
        let target_delta = DVec3::new(
            movement.x,
            movement.y + f64::from(0.6_f32) - self.position().y + old_y,
            movement.z,
        );
        if self.is_free(target_delta) {
            self.set_velocity(DVec3::new(movement.x, f64::from(0.3_f32), movement.z));
        }
    }

    /// Applies buoyancy to keep a ridden entity afloat when it's tagged to float while ridden.
    fn float_in_water_while_ridden(&self) {
        if !REGISTRY
            .entity_types
            .is_in_tag(self.entity_type(), EntityTypeTag::CAN_FLOAT_WHILE_RIDDEN)
        {
            return;
        }
        if !self.is_vehicle()
            || self.fluid_contact().water_height() <= self.get_fluid_jump_threshold()
        {
            return;
        }

        self.set_velocity(self.velocity() + DVec3::new(0.0, f64::from(0.04_f32), 0.0));
    }

    /// Handles movement, drag, and buoyancy effects while the entity is swimming in water.
    fn travel_in_water(
        &self,
        entity: &SharedEntity,
        input: DVec3,
        base_gravity: f64,
        is_falling: bool,
        old_y: f64,
    ) -> Option<MoveResult> {
        let mut slow_down = if self.is_sprinting() {
            0.9
        } else {
            self.get_water_slow_down()
        };
        let mut speed = 0.02;
        let mut water_movement_efficiency = self.water_movement_efficiency();
        if !self.on_ground() {
            water_movement_efficiency *= 0.5;
        }

        if water_movement_efficiency > 0.0 {
            slow_down += (0.546_000_06 - slow_down) * water_movement_efficiency;
            speed += (self.get_speed() - speed) * water_movement_efficiency;
        }

        if self.has_dolphins_grace() {
            slow_down = 0.96;
        }

        self.move_relative(speed, input);
        let result = Arc::clone(entity).move_entity(MoverType::SelfMovement, self.velocity())?;
        let mut movement = self.velocity();
        if result.horizontal_collision && self.on_climbable() {
            movement.y = 0.2;
        }

        movement = DVec3::new(
            movement.x * f64::from(slow_down),
            movement.y * f64::from(0.8_f32),
            movement.z * f64::from(slow_down),
        );
        self.set_velocity(self.get_fluid_falling_adjusted_movement(
            base_gravity,
            is_falling,
            movement,
        ));
        self.jump_out_of_fluid(old_y);

        Some(result)
    }

    /// Handles movement and drag effects while the entity is moving through lava.
    fn travel_in_lava(
        &self,
        entity: &SharedEntity,
        input: DVec3,
        base_gravity: f64,
        is_falling: bool,
        old_y: f64,
    ) -> Option<MoveResult> {
        self.move_relative(0.02, input);
        let result = Arc::clone(entity).move_entity(MoverType::SelfMovement, self.velocity())?;
        if self.fluid_contact().lava_height() <= self.get_fluid_jump_threshold() {
            let movement = self.velocity();
            self.set_velocity(DVec3::new(
                movement.x * 0.5,
                movement.y * f64::from(0.8_f32),
                movement.z * 0.5,
            ));
            self.set_velocity(self.get_fluid_falling_adjusted_movement(
                base_gravity,
                is_falling,
                self.velocity(),
            ));
        } else {
            self.set_velocity(self.velocity() * 0.5);
        }

        if base_gravity != 0.0 {
            self.set_velocity(self.velocity() + DVec3::new(0.0, -base_gravity / 4.0, 0.0));
        }

        self.jump_out_of_fluid(old_y);

        Some(result)
    }

    /// Dispatches fluid movement handling to the water or lava variant based on the current fluid.
    fn travel_in_fluid(&self, entity: &SharedEntity, input: DVec3) -> Option<MoveResult> {
        let is_falling = self.velocity().y <= 0.0;
        let old_y = self.position().y;
        let base_gravity = self.get_effective_gravity();
        if self.is_in_water() {
            let result = self.travel_in_water(entity, input, base_gravity, is_falling, old_y);
            self.float_in_water_while_ridden();
            return result;
        }

        self.travel_in_lava(entity, input, base_gravity, is_falling, old_y)
    }

    /// Mirrors the validation part of vanilla `LivingEntity.updateFallFlying()`.
    fn update_fall_flying(&self) {
        self.check_fall_distance_accumulation();
        if self.can_glide() {
            if let Some(free_fall_interval) =
                fall_flying_free_fall_interval(self.fall_flying_ticks())
            {
                if free_fall_interval % 2 == 0 {
                    self.damage_random_glider();
                }
                self.game_event(&vanilla_game_events::ELYTRA_GLIDE);
            }
        } else {
            self.set_fall_flying(false);
        }
    }

    /// Computes the next movement vector for elytra gliding based on look direction and lift.
    fn update_fall_flying_movement(&self, mut movement: DVec3) -> DVec3 {
        let look_angle = self.look_angle();
        let pitch_radians = self.rotation().1.to_radians();
        let look_horizontal_length = horizontal_distance(look_angle);
        let move_horizontal_length = horizontal_distance(movement);
        let gravity = self.get_effective_gravity();
        let lift_force = f64::from(pitch_radians).cos().powi(2);
        movement.y += gravity * (-1.0 + lift_force * 0.75);

        if movement.y < 0.0 && look_horizontal_length > 0.0 {
            let convert = movement.y * -0.1 * lift_force;
            movement += DVec3::new(
                look_angle.x * convert / look_horizontal_length,
                convert,
                look_angle.z * convert / look_horizontal_length,
            );
        }

        if pitch_radians < 0.0 && look_horizontal_length > 0.0 {
            let convert = move_horizontal_length * -f64::from(trig::sin(pitch_radians)) * 0.04;
            movement += DVec3::new(
                -look_angle.x * convert / look_horizontal_length,
                convert * 3.2,
                -look_angle.z * convert / look_horizontal_length,
            );
        }

        if look_horizontal_length > 0.0 {
            movement += DVec3::new(
                (look_angle.x / look_horizontal_length * move_horizontal_length - movement.x) * 0.1,
                0.0,
                (look_angle.z / look_horizontal_length * move_horizontal_length - movement.z) * 0.1,
            );
        }

        DVec3::new(
            movement.x * f64::from(0.99_f32),
            movement.y * f64::from(0.98_f32),
            movement.z * f64::from(0.99_f32),
        )
    }

    /// Toggles fall flying off, ending the elytra gliding state.
    fn stop_fall_flying(&self) {
        self.set_fall_flying(true);
        self.set_fall_flying(false);
    }

    /// Applies fly-into-wall damage when a horizontal collision occurs while gliding.
    fn handle_fall_flying_collisions(
        &self,
        previous_horizontal_speed: f64,
        new_horizontal_speed: f64,
    ) {
        if !self.horizontal_collision() {
            return;
        }

        let damage = fall_flying_collision_damage(previous_horizontal_speed, new_horizontal_speed);
        if damage <= 0.0 {
            return;
        }

        self.play_sound(self.fall_damage_sound(damage as i32), 1.0, 1.0);
        if let Some(world) = self.level() {
            self.hurt(
                &world,
                &DamageSource::environment(&vanilla_damage_types::FLY_INTO_WALL),
                damage,
            );
        }
    }

    /// Handles movement, lift, and collision damage while the entity is gliding with an elytra.
    fn travel_fall_flying(&self, entity: &SharedEntity, input: DVec3) -> Option<MoveResult> {
        if self.on_climbable() {
            let result = self.travel_in_air(entity, input);
            self.stop_fall_flying();
            return result;
        }

        let previous_movement = self.velocity();
        let previous_horizontal_speed = horizontal_distance(previous_movement);
        self.set_velocity(self.update_fall_flying_movement(previous_movement));
        let result = Arc::clone(entity).move_entity(MoverType::SelfMovement, self.velocity());
        let new_horizontal_speed = horizontal_distance(self.velocity());
        self.handle_fall_flying_collisions(previous_horizontal_speed, new_horizontal_speed);
        result
    }

    /// Dispatches movement to fluid, fall-flying, or air travel handling
    /// based on current state.
    fn default_travel(&self, entity: &SharedEntity, input: DVec3) -> Option<MoveResult> {
        let world = self.level()?;
        let fluid_state = get_fluid_state(&world, self.block_position());
        if self.should_travel_in_fluid(fluid_state) {
            return self.travel_in_fluid(entity, input);
        }
        if self.is_fall_flying() {
            return self.travel_fall_flying(entity, input);
        }

        self.travel_in_air(entity, input)
    }

    /// Handles the entity's self-driven movement for the current tick based on its input.
    fn travel(&self, entity: &SharedEntity, input: DVec3) -> Option<MoveResult> {
        self.default_travel(entity, input)
    }

    /// Returns the bed position that makes this living entity sleeping.
    fn sleeping_pos(&self) -> Option<BlockPos> {
        self.living_base().sleeping_pos()
    }

    /// Sets the vanilla living-entity sleeping position.
    fn set_sleeping_pos(&self, bed_position: BlockPos) {
        self.living_base().set_sleeping_pos(bed_position);
        if let Some(entity_data) = self.living_synced_data() {
            entity_data.set_sleeping_pos(bed_position);
        }
    }

    /// Clears the vanilla living-entity sleeping position.
    fn clear_sleeping_pos(&self) {
        self.living_base().clear_sleeping_pos();
        if let Some(entity_data) = self.living_synced_data() {
            entity_data.clear_sleeping_pos();
        }
    }

    /// Checks if the entity is sleeping.
    fn is_sleeping(&self) -> bool {
        self.sleeping_pos().is_some()
    }

    /// Returns synchronized data specific to this living entity type, if
    /// any; `None` by default.
    fn living_synced_data(&self) -> Option<&dyn LivingEntitySyncedData> {
        None
    }

    /// Returns the number of arrows stuck in this entity.
    fn arrow_count(&self) -> i32 {
        self.living_synced_data()
            .map_or(0, LivingEntitySyncedData::arrow_count)
    }

    /// Sets the number of arrows stuck in this entity.
    fn set_arrow_count(&self, arrow_count: i32) {
        if let Some(data) = self.living_synced_data() {
            data.set_arrow_count(arrow_count);
        }
    }

    /// Detaches one stuck arrow when vanilla's decay timer elapses.
    fn tick_stuck_arrow_count(&self) {
        if let Some(arrow_count) = self
            .living_base()
            .tick_stuck_arrow_count(self.arrow_count())
        {
            self.set_arrow_count(arrow_count);
        }
    }

    /// Starts sleeping at the given bed position.
    fn start_sleeping(&self, bed_position: BlockPos) -> Result<(), EntityMoveError> {
        let Some(world) = self.level() else {
            return Err(EntityMoveError::NotLive {
                entity_id: self.id(),
            });
        };
        let block_state = world.get_block_state(bed_position);

        let Some(sleep_height) = BLOCK_BEHAVIORS
            .get_behavior(block_state.get_block())
            .get_sleep_height(block_state, world.as_ref(), bed_position)
        else {
            return Err(EntityMoveError::InvalidSleepPosition {
                entity_id: self.id(),
                bed_position,
            });
        };

        if self.is_passenger() {
            self.stop_riding();
        }

        self.try_set_position(DVec3::new(
            f64::from(bed_position.x()) + 0.5,
            f64::from(bed_position.y()) + sleep_height + BED_SLEEP_POSITION_OFFSET,
            f64::from(bed_position.z()) + 0.5,
        ))?;

        if block_state.is_bed() {
            world.set_block(
                bed_position,
                block_state.set_value(&BlockStateProperties::OCCUPIED, true),
                UpdateFlags::UPDATE_ALL,
            );
        }

        self.set_pose(EntityPose::Sleeping);
        self.set_sleeping_pos(bed_position);
        self.set_velocity(DVec3::ZERO);
        Ok(())
    }

    /// Shared body for overrides that need vanilla `super.stopSleeping()`.
    fn default_stop_sleeping(&self) {
        if let Some(bed_position) = self.sleeping_pos()
            && let Some(world) = self.level()
        {
            let state = world.get_block_state(bed_position);
            if state.is_bed() {
                let facing = state.get_value(&BlockStateProperties::HORIZONTAL_FACING);
                world.set_block(
                    bed_position,
                    state.set_value(&BlockStateProperties::OCCUPIED, false),
                    UpdateFlags::UPDATE_ALL,
                );
                BLOCK_BEHAVIORS
                    .get_behavior(state.get_block())
                    .on_stop_sleeping(state, &world, bed_position);
                let stand_up = BedBlock::find_standup_position(
                    &world,
                    self.as_entity_event_source(),
                    facing,
                    bed_position,
                )
                .unwrap_or_else(|| {
                    let above = bed_position.above();
                    DVec3::new(
                        f64::from(above.x()) + 0.5,
                        f64::from(above.y()) + 0.1,
                        f64::from(above.z()) + 0.5,
                    )
                });
                let bed_center = DVec3::new(
                    f64::from(bed_position.x()) + 0.5,
                    f64::from(bed_position.y()),
                    f64::from(bed_position.z()) + 0.5,
                );
                let look_direction = (bed_center - stand_up).normalize_or_zero();
                let yaw = wrap_degrees(
                    (trig::atan2(look_direction.z, look_direction.x) * RAD_TO_DEG_F64
                        - f64::from(DEGREE_90)) as f32,
                );
                if let Err(error) = self.try_set_position(stand_up) {
                    log::warn!(
                        "failed to move entity {} to bed stand-up position: {error}",
                        self.id()
                    );
                }
                self.set_rotation((yaw, 0.0));
            }
        }

        self.set_pose(EntityPose::Standing);
        self.clear_sleeping_pos();
    }

    /// Stops the entity from sleeping.
    fn stop_sleeping(&self) {
        self.default_stop_sleeping();
    }

    /// Checks if the entity is sprinting.
    fn is_sprinting(&self) -> bool {
        self.living_base().is_sprinting()
    }

    /// Sets whether the entity is sprinting.
    fn set_sprinting(&self, sprinting: bool) {
        self.set_shared_sprinting(sprinting);
        self.living_base().set_sprinting(sprinting);
    }

    /// Gets the entity's cached movement speed.
    fn get_speed(&self) -> f32 {
        self.living_base().speed()
    }

    /// Sets the entity's cached movement speed.
    fn set_speed(&self, speed: f32) {
        self.living_base().set_speed(speed);
    }

    /// Applies vanilla post-impulse movement validation grace.
    fn apply_post_impulse_grace_time(&self, ticks: i32) {
        self.living_base().apply_post_impulse_grace_time(ticks);
    }

    /// Sets whether fall damage from the current knockback/impulse impact should be ignored.
    fn set_ignore_fall_damage_from_current_impulse(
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
    fn is_ignoring_fall_damage_from_current_impulse(&self) -> bool {
        self.living_base()
            .is_ignoring_fall_damage_from_current_impulse()
    }

    /// Returns the position of the most recent knockback/impulse impact, if still active.
    fn current_impulse_impact_pos(&self) -> Option<DVec3> {
        self.living_base().current_impulse_impact_pos()
    }

    /// Attempts to reset the current impulse context.
    fn try_reset_current_impulse_context(&self) {
        self.living_base().try_reset_current_impulse_context();
    }

    /// Resets the current impulse context.
    fn reset_current_impulse_context(&self) {
        self.living_base().reset_current_impulse_context();
    }

    /// Returns whether movement validation is inside post-impulse grace.
    fn is_in_post_impulse_grace_time(&self) -> bool {
        self.living_base().is_in_post_impulse_grace_time()
    }

    /// Decrements post-impulse grace once per living-entity tick.
    fn tick_post_impulse_grace_time(&self) {
        self.living_base().tick_post_impulse_grace_time();
    }

    /// Drains dirty attributes and applies server-side effects.
    fn refresh_dirty_attributes(&self) {
        let dirty = self.attributes().lock().drain_dirty_updates();
        for attr in dirty {
            if attr.key == vanilla_attributes::MAX_HEALTH.key {
                let max = self.get_max_health();
                if self.get_health() > max {
                    self.set_health(max);
                }
            } else if attr.key == vanilla_attributes::MAX_ABSORPTION.key {
                let max = self
                    .attributes()
                    .lock()
                    .get_value(vanilla_attributes::MAX_ABSORPTION)
                    .unwrap_or(0.0) as f32;
                if self.get_absorption_amount() > max {
                    self.set_absorption_amount(max);
                }
            } else if attr.key == vanilla_attributes::SCALE.key {
                self.refresh_dimensions();
            }
            // TODO: WAYPOINT_TRANSMIT_RANGE → waypoint manager
        }
    }

    /// Teleports to `(x, y, z)` after validating the landing position.
    fn random_teleport(&self, world: &Arc<World>, x: f64, y: f64, z: f64, broadcast: bool) -> bool {
        let never_invalid = |_| false;
        self.random_teleport_with_predicate(world, x, y, z, broadcast, &never_invalid)
    }

    /// Teleports to `(x, y, z)`, rejecting blocks matching `is_invalid_position`.
    fn random_teleport_with_predicate(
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
    fn check_position_and_teleport(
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
        let collision = WorldCollisionProvider::for_entity(world, self.as_entity_event_source());
        if collision.has_entity_collision(&aabb)
            || collision.has_block_collision_with_context(&aabb, BlockCollisionContext::empty())
            || world.contains_any_liquid(aabb)
        {
            return false;
        }

        // The visitor returns false on an invalid block; the helper stops there.
        let has_invalid_position = !super::block_effects::for_each_block_in_aabb(aabb, |pos| {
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
        if let Some(pathfinder) = self.as_pathfinder_mob() {
            pathfinder.mob_base().navigation().lock().stop();
        }
        true
    }

    /// Returns whether this entity accepts a teleport landing at `(x, y, z)`.
    fn can_randomly_teleport_to(&self, _x: f64, _y: f64, _z: f64) -> bool {
        true
    }
}

fn death_loot_items_with_rng<E: LivingEntity + ?Sized>(
    entity: &E,
    loot_table: LootTableRef,
    world: &World,
    source: &DamageSource,
    killed_by_player: bool,
    rng: &mut RandomSource,
) -> OperationResult<Vec<ItemStack>> {
    let causing_entity = source.causing_entity().map(AsRef::as_ref);
    let direct_entity = source.direct_entity().map(AsRef::as_ref);
    let last_damage_player = if killed_by_player {
        entity.living_base().last_hurt_by_player(world)
    } else {
        None
    };

    let position = entity.position();
    let this_equipment = living_loot_equipment(entity);
    let causing_equipment = causing_entity.and_then(loot_equipment);
    let direct_equipment = direct_entity.and_then(loot_equipment);
    let luck = last_damage_player
        .as_deref()
        .and_then(Entity::as_player)
        .map_or(0.0, Player::get_luck);
    let last_damage_player_equipment = last_damage_player.as_deref().and_then(loot_equipment);
    let this_entity = entity_loot_ref(entity.as_entity_event_source(), Some(&this_equipment));
    let causing_entity =
        causing_entity.map(|causing| entity_loot_ref(causing, causing_equipment.as_ref()));
    let direct_entity =
        direct_entity.map(|direct| entity_loot_ref(direct, direct_equipment.as_ref()));
    let last_damage_player = last_damage_player
        .as_deref()
        .map(|player| entity_loot_ref(player, last_damage_player_equipment.as_ref()));
    let damage_source = DamageSourceInfo {
        damage_type: Some(&source.damage_type.key),
        tags: &[],
        is_direct: source.is_direct(),
    };

    let mut context = LootContext::new(rng)
        .with_world(world)
        .with_luck(luck)
        .with_origin(position)
        .with_game_time(world.game_time())
        .with_killed_by_player(last_damage_player.is_some())
        .with_this_entity(this_entity)
        .with_damage_source(damage_source);
    if let Some(entity) = causing_entity {
        context = context.with_killer_entity(entity);
    }
    if let Some(entity) = direct_entity {
        context = context.with_direct_killer_entity(entity);
    }
    if let Some(entity) = last_damage_player {
        context = context.with_last_damage_player(entity);
    }

    loot_table.get_random_items(&mut context)
}

/// Selects the world's loot stream for shearing before resolving its parameters.
pub(crate) fn shearing_loot_items<E: LivingEntity + ?Sized>(
    entity: &E,
    loot_table: LootTableRef,
    world: &World,
    tool: &ItemStack,
) -> Vec<ItemStack> {
    world
        .with_loot_random(Some(loot_table), 0, |rng| {
            shearing_loot_items_with_rng(entity, loot_table, tool, rng)
        })
        .unwrap_or_else(|error| {
            log::error!(
                "Failed to generate shearing loot {}: {error}",
                loot_table.key
            );
            Vec::new()
        })
}

/// Runs vanilla `LivingEntity.dropFromShearingLootTable` for `loot_table`, returning the
/// drops resolved with the vanilla shearing loot params (origin, entity, tool).
pub(crate) fn shearing_loot_items_with_rng<E: LivingEntity + ?Sized>(
    entity: &E,
    loot_table: LootTableRef,
    tool: &ItemStack,
    rng: &mut RandomSource,
) -> OperationResult<Vec<ItemStack>> {
    let position = entity.position();
    let equipment = living_loot_equipment(entity);
    let mut context = LootContext::new(rng)
        .with_origin(position)
        .with_this_entity(entity_loot_ref(
            entity.as_entity_event_source(),
            Some(&equipment),
        ))
        .with_tool(tool);
    let level = entity.level();
    if let Some(level) = level.as_deref() {
        context = context.with_world(level).with_game_time(level.game_time());
    }
    loot_table.get_random_items(&mut context)
}
