use std::ops::Add;
use std::sync::Arc;

use glam::Vec3Swizzles;

use steel_math::{round_f32, trig};
use steel_protocol::packets::game::CAnimate;
use steel_registry::particle_type::ParticleData;
use steel_registry::vanilla_entity_type_tags::EntityTypeTag;
use steel_registry::vanilla_item_tags::ItemTag;
use steel_registry::{
    REGISTRY, TaggedRegistryExt as _, vanilla_custom_stats, vanilla_mob_effects,
    vanilla_particle_types,
};

use super::{
    ATTACK_RANGE_BUFFER, BlockCollisionContext, CSetEntityMotion, ClipBlockShape, ClipFluid, DVec3,
    DamageSource, DamageType, ENTITY_INTERACTION_RANGE_BUFFER, EnchantmentDamageContext,
    EnchantmentPostAttackContext, Entity, EntityTypeRef, GameType, ITEM_BEHAVIORS, InteractionHand,
    InteractionResult, InventoryAccess, ItemStack, PiercingWeapon, Player, SAttack, SInteract,
    SharedEntity, SoundEventHolder, SoundEventRef, TextComponent, TranslatedMessage, World,
    WorldAabb, enchantment_helper, piercing_ray_hits, sound_events, vanilla_attributes,
    vanilla_damage_types, vanilla_entities,
};
use crate::entity::Living;
use crate::entity::Projectile;
use crate::entity::prelude::*;
use crate::entity::{DAMAGE_STAT_SCALE, EntityReference, PartEntity, ProjectileDeflection};
use crate::player::food_data::food_constants;

/// An attack only counts as full strength once the attack strength scale exceeds this.
const FULL_ATTACK_STRENGTH_SCALE_THRESHOLD: f32 = 0.9;
const CRITICAL_ATTACK_DAMAGE_MULTIPLIER: f32 = 1.5;
/// Sweeps are only allowed while moving slower than this multiple of movement speed.
const MAX_SWEEP_SPEED_MOVEMENT_SPEED_FACTOR: f64 = 2.5;
const SWEEP_AREA_INFLATE_XZ: f64 = 1.0;
const SWEEP_AREA_INFLATE_Y: f64 = 0.25;
const SWEEP_MAX_DISTANCE_SQ: f64 = 9.0;
/// Vanilla passes `0.4F` to a `double` parameter, widening the `f32` approximation.
const SWEEP_KNOCKBACK: f64 = 0.4_f32 as f64;
/// Fixed knockback applied before the attribute knockback of a stab, widened like [`SWEEP_KNOCKBACK`].
const STAB_KNOCKBACK: f64 = 0.4_f32 as f64;

/// The kind of melee hit, which selects its attack sound.
///
/// Vanilla passes these as separate flags to `attackVisualEffects`, but they are
/// mutually exclusive: sweeps require a non-critical hit, and stabs are their own path.
#[derive(Clone, Copy)]
enum AttackVisualKind {
    Critical,
    Sweep,
    Stab,
    Normal { full_strength: bool },
}

impl AttackVisualKind {
    const fn melee(critical: bool, sweep: bool, full_strength: bool) -> Self {
        if critical {
            Self::Critical
        } else if sweep {
            Self::Sweep
        } else {
            Self::Normal { full_strength }
        }
    }
}

const fn sound_holder_ref(holder: &SoundEventHolder) -> Option<SoundEventRef> {
    match holder {
        SoundEventHolder::Registry(sound) => Some(*sound),
        SoundEventHolder::Direct { .. } => {
            // TODO: Support direct sound holders when entity sound playback can send them.
            None
        }
    }
}
impl Player {
    fn invalid_entity_attacked_message() -> TextComponent {
        TranslatedMessage {
            key: "multiplayer.disconnect.invalid_entity_attacked".into(),
            fallback: None,
            args: None,
        }
        .component()
    }

    pub(super) fn eye_position(&self) -> DVec3 {
        let position = self.position();
        DVec3::new(position.x, self.eye_y(), position.z)
    }

    fn weapon_item(&self) -> ItemStack {
        let mut weapon = None;
        self.with_weapon_item(&mut |item| weapon = item.cloned());
        weapon.unwrap_or_default()
    }

    /// Returns a copy of the item currently held in `hand`.
    fn item_in_hand(&self, hand: InteractionHand) -> ItemStack {
        let inventory = self.inventory.lock();
        let stack = inventory.get_item_in_hand(hand);
        stack.copy_with_count(stack.count())
    }

    fn damage_source_for_attack_type(
        self: &Arc<Self>,
        damage_type: &'static DamageType,
    ) -> DamageSource {
        DamageSource::direct(damage_type, Arc::<Player>::clone(self))
    }

    fn attack_damage_source(self: &Arc<Self>, attacking_item: &ItemStack) -> DamageSource {
        if let Some(damage_type) = attacking_item.get_damage_type() {
            return self.damage_source_for_attack_type(damage_type);
        }
        let attacker: SharedEntity = Arc::<Player>::clone(self);
        if let Some(source) = ITEM_BEHAVIORS
            .get_behavior(attacking_item.item())
            .get_item_damage_source(&attacker)
        {
            return source;
        }
        self.damage_source_for_attack_type(&vanilla_damage_types::PLAYER_ATTACK)
    }

    /// Ticks vanilla attack-strength recovery and resets it on main-hand item changes.
    pub(in crate::player) fn tick_attack_strength(&self) {
        self.tick_state.lock().advance_attack_strength_ticker();

        let main_hand_item = self.item_in_hand(InteractionHand::MainHand);

        let mut last_item = self.last_item_in_main_hand.lock();
        if ItemStack::matches(&last_item, &main_hand_item) {
            return;
        }

        if !ItemStack::is_same_item(&last_item, &main_hand_item) {
            self.reset_attack_strength_ticker();
        }

        *last_item = main_hand_item;
    }

    pub(crate) fn reset_attack_strength_ticker(&self) {
        self.tick_state.lock().reset_attack_strength_ticker();
    }

    fn current_item_attack_strength_delay(&self) -> f32 {
        let attack_speed = self
            .living()
            .attributes()
            .lock()
            .required_value(vanilla_attributes::ATTACK_SPEED);
        Self::attack_strength_delay_from_speed(attack_speed)
    }

    fn attack_strength_delay_from_speed(attack_speed: f64) -> f32 {
        (1.0 / attack_speed * 20.0) as f32
    }

    /// Returns how much of the current weapon's attack cooldown has
    /// recovered, in [0.0, 1.0], for scaling attack damage.
    #[must_use]
    pub fn attack_strength_scale(&self, partial_tick: f32) -> f32 {
        let attack_strength_delay = self.current_item_attack_strength_delay();
        self.attack_strength_scale_for_delay(partial_tick, attack_strength_delay)
    }

    fn attack_strength_scale_for_delay(
        &self,
        partial_tick: f32,
        attack_strength_delay: f32,
    ) -> f32 {
        let ticker = self.tick_state.lock().attack_strength_ticker() as f32;
        ((ticker + partial_tick) / attack_strength_delay).clamp(0.0, 1.0)
    }

    fn base_damage_scale_factor(attack_strength_scale: f32) -> f32 {
        0.2 + attack_strength_scale * attack_strength_scale * 0.8
    }

    fn get_knockback(
        attack_knockback: f64,
        weapon: &ItemStack,
        enchantment_context: &EnchantmentDamageContext<'_>,
    ) -> f64 {
        let modified = enchantment_helper::modify_knockback(
            weapon,
            enchantment_context,
            attack_knockback as f32,
        );
        f64::from(modified / 2.0)
    }

    fn cause_extra_knockback(
        &self,
        entity: &dyn Entity,
        knockback_amount: f64,
        old_movement: DVec3,
    ) {
        if knockback_amount > 0.0 {
            let yaw_radians = self.rotation().0.to_radians();
            let yaw_sin = f64::from(trig::sin(yaw_radians));
            let yaw_cos = f64::from(trig::cos(yaw_radians));
            if let Some(living_target) = entity.cast::<Living<'_>>() {
                living_target.knockback(knockback_amount, yaw_sin, -yaw_cos);
            } else {
                entity.push_impulse(DVec3::new(
                    -yaw_sin * knockback_amount,
                    0.1,
                    yaw_cos * knockback_amount,
                ));
            }

            let velocity = self.velocity();
            self.set_velocity(DVec3::new(velocity.x * 0.6, velocity.y, velocity.z * 0.6));
            self.living().set_sprinting(false);
        }

        let controller_id = entity
            .controlling_passenger()
            .map_or_else(|| entity.id(), |passenger| passenger.id());
        if entity.hurt_marked()
            && let Some(player) = self.get_world().players.get_by_entity_id(controller_id)
        {
            let velocity = entity.velocity();
            player.send_packet(CSetEntityMotion::new(entity.id(), velocity));
            entity.clear_hurt_mark();
            entity.set_velocity(old_movement);
        }
    }

    fn entity_interaction_range(&self) -> f64 {
        self.living()
            .attributes()
            .lock()
            .required_value(vanilla_attributes::ENTITY_INTERACTION_RANGE)
    }

    /// Returns true if the target box is within the player's attack range for `item_stack`.
    #[must_use]
    pub fn is_within_attack_range_with_buffer(
        &self,
        item_stack: &ItemStack,
        aabb: WorldAabb,
        buffer: f64,
    ) -> bool {
        let distance = aabb.distance_to_sqr(self.eye_position()).sqrt();
        let (min_reach, max_reach, hitbox_margin) =
            if let Some(attack_range) = item_stack.get_attack_range() {
                if self.game_mode() == GameType::Creative {
                    (
                        attack_range.min_creative_reach,
                        attack_range.max_creative_reach,
                        attack_range.hitbox_margin,
                    )
                } else {
                    (
                        attack_range.min_reach,
                        attack_range.max_reach,
                        attack_range.hitbox_margin,
                    )
                }
            } else {
                (0.0, self.entity_interaction_range() as f32, 0.0)
            };
        let min_reach = f64::from(min_reach) - f64::from(hitbox_margin) - buffer;
        let max_reach = f64::from(max_reach) + f64::from(hitbox_margin) + buffer;
        distance >= min_reach && distance <= max_reach
    }

    /// Returns true if the target box is within the player's entity interaction range.
    #[must_use]
    pub fn is_within_entity_interaction_range_with_buffer(
        &self,
        aabb: WorldAabb,
        buffer: f64,
    ) -> bool {
        let max_range = self.entity_interaction_range() + buffer;
        aabb.distance_to_sqr(self.eye_position()) <= max_range * max_range
    }

    fn attack_range_for_item(&self, item_stack: &ItemStack) -> (f64, f64, f64) {
        let Some(attack_range) = item_stack.get_attack_range() else {
            return (0.0, self.entity_interaction_range(), 0.0);
        };

        let (min_reach, max_reach) = if self.game_mode() == GameType::Creative {
            (
                attack_range.min_creative_reach,
                attack_range.max_creative_reach,
            )
        } else {
            (attack_range.min_reach, attack_range.max_reach)
        };
        (
            f64::from(min_reach),
            f64::from(max_reach),
            f64::from(attack_range.hitbox_margin),
        )
    }

    /// Returns the entities a piercing ray along `look` hits, in world query order.
    pub(super) fn piercing_hit_entities(
        &self,
        item_stack: &ItemStack,
        world: &World,
        look: DVec3,
    ) -> Vec<SharedEntity> {
        if look.length_squared() <= f64::EPSILON {
            return Vec::new();
        }

        let (min_reach, max_reach, hitbox_margin) = self.attack_range_for_item(item_stack);
        let eye_position = self.eye_position();
        let from = eye_position + look * min_reach;
        let movement_extension = self.known_movement().dot(look).max(0.0);
        let mut to = eye_position + look * (max_reach + movement_extension);

        let collision_context =
            BlockCollisionContext::entity(self.position().y, self.is_descending());
        let block_hit = world.clip_including_border(
            eye_position,
            to,
            ClipBlockShape::Collider,
            ClipFluid::None,
            collision_context,
        );
        if !block_hit.is_miss() {
            to = block_hit.location;
            if eye_position.distance_squared(to) < eye_position.distance_squared(from) {
                return Vec::new();
            }
        }

        let search_area = WorldAabb::of_size(from, hitbox_margin, hitbox_margin, hitbox_margin)
            .expand_towards(to - from)
            .inflate(1.0);
        world.get_entities_in_aabb_excluding(&search_area, self, |entity| {
            self.can_piercing_hit_entity(entity)
                && piercing_ray_hits(
                    world,
                    entity.bounding_box(),
                    from,
                    to,
                    hitbox_margin,
                    collision_context,
                )
        })
    }

    /// Vanilla `PiercingWeapon.canHitEntity`, shared by jabs and kinetic charges.
    fn can_piercing_hit_entity(&self, target: &dyn Entity) -> bool {
        if target.id() == self.id() || target.is_invulnerable() || !target.is_alive() {
            return false;
        }
        if target.entity_type() == &vanilla_entities::INTERACTION {
            return true;
        }
        target.can_be_hit_by_projectile()
            && target
                .cast::<Player>()
                .is_none_or(|target_player| self.can_harm_player(target_player))
            && !self.is_passenger_of_same_vehicle(target)
    }

    pub(super) fn piercing_attack(
        self: &Arc<Self>,
        item_stack: &ItemStack,
        piercing_weapon: &PiercingWeapon,
    ) {
        let world = self.get_world();
        let base_damage = self
            .living()
            .attributes()
            .lock()
            .required_value(vanilla_attributes::ATTACK_DAMAGE) as f32;
        let mut hit_something = false;
        for target in self.piercing_hit_entities(item_stack, &world, self.head_look_angle()) {
            hit_something |= self.stab_attack(
                InteractionHand::MainHand,
                &target,
                base_damage,
                true,
                piercing_weapon.deals_knockback,
                piercing_weapon.dismounts,
            );
        }

        self.reset_attack_strength_ticker();
        enchantment_helper::do_post_piercing_attack_effects(&world, &self.living());
        if hit_something {
            self.play_sound_holder(piercing_weapon.hit_sound.as_ref());
        }
        self.play_sound_holder(piercing_weapon.sound.as_ref());
        self.swing(
            InteractionHand::MainHand,
            self.living().attack_animation(InteractionHand::MainHand),
            false,
        );
    }

    /// Stabs `target` with the item in `hand`, as a jab or a kinetic-weapon charge.
    pub(super) fn stab_attack(
        self: &Arc<Self>,
        hand: InteractionHand,
        target: &SharedEntity,
        mut base_damage: f32,
        deals_damage: bool,
        deals_knockback: bool,
        dismounts: bool,
    ) -> bool {
        let entity = target.as_ref();
        if self.cannot_attack(entity) {
            return false;
        }

        let attacking_item = self.item_in_hand(hand);
        let damage_source = self.attack_damage_source(&attacking_item);
        // Enchantment damage and knockback always read the main-hand weapon.
        let weapon = self.weapon_item();
        let enchantment_context = EnchantmentDamageContext::new(
            entity.entity_type(),
            Some(self.entity_type()),
            Some(self.entity_type()),
            &damage_source,
        );
        let mut magic_boost =
            enchantment_helper::modify_damage(&weapon, &enchantment_context, base_damage)
                - base_damage;
        // A charge with the actively used item is not scaled by attack strength.
        if self.living().active_item_use_hand() != Some(hand) {
            let attack_strength_scale = self.attack_strength_scale(0.5);
            magic_boost *= attack_strength_scale;
            base_damage *= Self::base_damage_scale_factor(attack_strength_scale);
        }
        if deals_knockback && self.deflect_projectile(entity) {
            return true;
        }

        let old_entity_living_health = entity
            .cast::<Living<'_>>()
            .map_or(0.0, |living| living.health());
        let old_movement = entity.velocity();
        let was_hurt = deals_damage
            && entity.level().is_some_and(|world| {
                entity.hurt(&world, &damage_source, base_damage + magic_boost)
            });
        if deals_knockback {
            let attack_knockback = self
                .living()
                .attributes()
                .lock()
                .required_value(vanilla_attributes::ATTACK_KNOCKBACK);
            self.cause_extra_knockback(entity, STAB_KNOCKBACK, old_movement);
            self.cause_extra_knockback(
                entity,
                Self::get_knockback(attack_knockback, &weapon, &enchantment_context),
                old_movement,
            );
        }

        let dismounted = dismounts
            && entity.is_passenger()
            && !REGISTRY.entity_types.is_in_tag(
                entity.entity_type(),
                EntityTypeTag::CANNOT_BE_DISMOUNTED_BY_ITEM_USAGE,
            );
        if dismounted {
            entity.stop_riding();
        }

        if !was_hurt && !deals_knockback && !dismounted {
            return false;
        }

        self.attack_visual_effects(entity, AttackVisualKind::Stab, magic_boost);
        self.living().set_last_hurt_mob(Some(target));
        self.item_attack_interaction(hand, target, attacking_item, &damage_source, was_hurt);
        self.damage_stats_and_hearts(entity, old_entity_living_health);
        self.cause_food_exhaustion(food_constants::EXHAUSTION_ATTACK);
        true
    }

    fn play_sound_holder(&self, holder: Option<&SoundEventHolder>) {
        let Some(sound) = holder.and_then(sound_holder_ref) else {
            return;
        };
        self.play_sound(sound, 1.0, 1.0);
    }

    fn play_attack_sound(&self, sound: SoundEventRef) {
        if let Some(world) = self.level() {
            world.play_sound_at(sound, self.sound_source(), self.position(), 1.0, 1.0, None);
        }
    }

    /// Redirects a redirectable projectile along this player's look direction
    /// instead of attacking it.
    fn deflect_projectile(self: &Arc<Self>, entity: &dyn Entity) -> bool {
        if !REGISTRY
            .entity_types
            .is_in_tag(entity.entity_type(), EntityTypeTag::REDIRECTABLE_PROJECTILE)
        {
            return false;
        }
        let Some(projectile) = entity.cast::<Projectile<'_>>() else {
            return false;
        };
        let owner: SharedEntity = Arc::<Player>::clone(self);
        if !projectile.deflect(
            ProjectileDeflection::AimDeflect,
            Some(self.as_ref()),
            Some(EntityReference::from_entity(&owner)),
            true,
        ) {
            return false;
        }
        self.play_attack_sound(&sound_events::ENTITY_PLAYER_ATTACK_NODAMAGE);
        true
    }

    fn cannot_attack(self: &Arc<Self>, entity: &dyn Entity) -> bool {
        !entity.attackable()
            || entity.skip_attack_interaction(&(Arc::clone(self) as Arc<dyn Entity>))
    }

    /// Attacks an entity with the player's main-hand base damage.
    ///
    /// Returns `true` if the target accepted damage.
    #[must_use]
    pub fn attack(self: &Arc<Self>, target: &SharedEntity) -> bool {
        let entity = target.as_ref();
        if self.cannot_attack(entity) {
            return false;
        }

        let auto_spin_attack = self.living().is_auto_spin_attack();
        let attacking_item = self.weapon_item();
        let attack_hand = if auto_spin_attack {
            self.living_base
                .auto_spin_attack_hand()
                .unwrap_or(InteractionHand::MainHand)
        } else {
            InteractionHand::MainHand
        };
        let (attribute_damage, attack_speed, attack_knockback) = {
            let attributes = self.living_base.attributes().lock();
            (
                attributes.required_value(vanilla_attributes::ATTACK_DAMAGE) as f32,
                attributes.required_value(vanilla_attributes::ATTACK_SPEED),
                attributes.required_value(vanilla_attributes::ATTACK_KNOCKBACK),
            )
        };
        let attack_damage = if auto_spin_attack {
            self.living_base.auto_spin_attack_dmg()
        } else {
            attribute_damage
        };
        let attack_strength_delay = Self::attack_strength_delay_from_speed(attack_speed);
        let attack_strength_scale =
            self.attack_strength_scale_for_delay(0.5, attack_strength_delay);
        let damage_source = self.attack_damage_source(&attacking_item);
        let enchantment_context = EnchantmentDamageContext::new(
            entity.entity_type(),
            Some(self.entity_type()),
            Some(self.entity_type()),
            &damage_source,
        );
        let enchanted_damage =
            enchantment_helper::modify_damage(&attacking_item, &enchantment_context, attack_damage);
        let magic_boost = attack_strength_scale * (enchanted_damage - attack_damage);
        let mut base_damage = attack_damage * Self::base_damage_scale_factor(attack_strength_scale);
        self.reset_attack_strength_ticker();
        if self.deflect_projectile(entity) {
            return false;
        }

        if base_damage <= 0.0 && magic_boost <= 0.0 {
            // Vanilla still runs post-piercing attack effects when no damage is dealt.
            let world = self.get_world();
            enchantment_helper::do_post_piercing_attack_effects(&world, &self.living());
            return false;
        }

        let full_strength_attack = attack_strength_scale > FULL_ATTACK_STRENGTH_SCALE_THRESHOLD;
        let knockback_attack = self.living().is_sprinting() && full_strength_attack;
        if knockback_attack {
            self.play_attack_sound(&sound_events::ENTITY_PLAYER_ATTACK_KNOCKBACK);
        }
        base_damage += ITEM_BEHAVIORS
            .get_behavior(attacking_item.item())
            .get_attack_damage_bonus(&self.living(), entity, base_damage, &damage_source);
        let critical_attack = full_strength_attack && self.can_critical_attack(entity);
        if critical_attack {
            base_damage *= CRITICAL_ATTACK_DAMAGE_MULTIPLIER;
        }

        let total_damage = base_damage + magic_boost;
        let sweep_attack =
            self.is_sweep_attack(full_strength_attack, critical_attack, knockback_attack);

        let old_entity_living_health = entity
            .cast::<Living<'_>>()
            .map_or(0.0, |living| living.health());

        let old_movement = entity.velocity();
        let Some(target_world) = entity.level() else {
            return false;
        };
        let was_hurt = entity.hurt(&target_world, &damage_source, total_damage);
        if was_hurt {
            let sprint_knockback = if knockback_attack { 0.5 } else { 0.0 };
            self.cause_extra_knockback(
                entity,
                Self::get_knockback(attack_knockback, &attacking_item, &enchantment_context)
                    + sprint_knockback,
                old_movement,
            );
            if sweep_attack {
                self.do_sweep_attack(entity, base_damage, &damage_source, attack_strength_scale);
            }
            let visual_kind =
                AttackVisualKind::melee(critical_attack, sweep_attack, full_strength_attack);
            self.attack_visual_effects(entity, visual_kind, magic_boost);
            self.living().set_last_hurt_mob(Some(target));
            self.item_attack_interaction(attack_hand, target, attacking_item, &damage_source, true);
            self.damage_stats_and_hearts(entity, old_entity_living_health);
            self.cause_food_exhaustion(food_constants::EXHAUSTION_ATTACK);
        } else {
            self.play_attack_sound(&sound_events::ENTITY_PLAYER_ATTACK_NODAMAGE);
        }

        let world = self.get_world();
        enchantment_helper::do_post_piercing_attack_effects(&world, &self.living());
        was_hurt
    }

    fn can_critical_attack(&self, target: &dyn Entity) -> bool {
        self.fall_distance() > 0.0
            && !self.on_ground()
            && !self.on_climbable()
            && !self.is_in_water()
            && !self.is_mobility_restricted()
            && !self.is_passenger()
            && target.is_type::<Living<'_>>()
            && !self.living().is_sprinting()
    }

    fn is_mobility_restricted(&self) -> bool {
        self.living().has_mob_effect(vanilla_mob_effects::BLINDNESS)
    }

    fn is_sweep_attack(
        &self,
        full_strength_attack: bool,
        critical_attack: bool,
        knockback_attack: bool,
    ) -> bool {
        if !full_strength_attack || critical_attack || knockback_attack || !self.on_ground() {
            return false;
        }

        let known_movement = self.known_movement();
        let approximate_speed_sq = known_movement.xz().length_squared();
        let movement_speed = self
            .living()
            .attributes()
            .lock()
            .required_value(vanilla_attributes::MOVEMENT_SPEED);
        let max_speed_for_sweep_attack =
            f64::from(movement_speed as f32) * MAX_SWEEP_SPEED_MOVEMENT_SPEED_FACTOR;

        approximate_speed_sq < max_speed_for_sweep_attack * max_speed_for_sweep_attack
            && REGISTRY.items.is_in_tag(
                self.inventory.lock().get_selected_item().item(),
                ItemTag::SWORDS,
            )
    }

    fn do_sweep_attack(
        &self,
        target: &dyn Entity,
        base_damage: f32,
        damage_source: &DamageSource,
        attack_strength_scale: f32,
    ) {
        self.play_attack_sound(&sound_events::ENTITY_PLAYER_ATTACK_SWEEP);
        let world = self.get_world();
        let sweeping_damage_ratio =
            self.living()
                .attributes()
                .lock()
                .required_value(vanilla_attributes::SWEEPING_DAMAGE_RATIO) as f32;
        let sweep_damage = 1.0 + sweeping_damage_ratio * base_damage;
        let yaw_radians = self.rotation().0.to_radians();
        let yaw_sin = f64::from(trig::sin(yaw_radians));
        let yaw_cos = f64::from(trig::cos(yaw_radians));

        let sweep_area = target.bounding_box().inflate_xyz(
            SWEEP_AREA_INFLATE_XZ,
            SWEEP_AREA_INFLATE_Y,
            SWEEP_AREA_INFLATE_XZ,
        );
        let nearby_entities = world.get_entities_in_aabb_matching(&sweep_area, |nearby| {
            nearby.is_type::<Living<'_>>() && !nearby.is_spectator()
        });
        let position = self.position();
        for nearby in nearby_entities {
            if nearby.id() == self.id()
                || nearby.id() == target.id()
                || self.is_allied_to(nearby.as_ref())
                || nearby.is_marker_armor_stand()
                || nearby.position().distance_squared(position) >= SWEEP_MAX_DISTANCE_SQ
            {
                continue;
            }
            let Some(living_nearby) = nearby.cast::<Living<'_>>() else {
                continue;
            };

            // Re-read per target: an earlier sweep hit can change the hand (e.g. thorns death).
            let weapon = self.weapon_item();
            let enchantment_context = EnchantmentDamageContext::new(
                nearby.entity_type(),
                Some(self.entity_type()),
                Some(self.entity_type()),
                damage_source,
            );
            let enchanted_damage =
                enchantment_helper::modify_damage(&weapon, &enchantment_context, sweep_damage)
                    * attack_strength_scale;
            if !nearby.hurt(&world, damage_source, enchanted_damage) {
                continue;
            }
            living_nearby.knockback(SWEEP_KNOCKBACK, yaw_sin, -yaw_cos);
            let post_attack_context = EnchantmentPostAttackContext::new(&nearby, damage_source);
            enchantment_helper::do_post_attack_effects_with_item_source(
                &world,
                nearby.as_ref(),
                Some(weapon),
                &post_attack_context,
            );
        }

        let dx = -yaw_sin;
        let dz = yaw_cos;
        let height = f64::from(self.base().dimensions().height);
        world.send_particles(
            ParticleData::simple(&vanilla_particle_types::SWEEP_ATTACK),
            DVec3::new(position.x + dx, position.y + height * 0.5, position.z + dz),
            0,
            DVec3::new(dx, 0.0, dz),
            0.0,
        );
    }

    fn attack_visual_effects(&self, target: &dyn Entity, kind: AttackVisualKind, magic_boost: f32) {
        match kind {
            AttackVisualKind::Critical => {
                self.play_attack_sound(&sound_events::ENTITY_PLAYER_ATTACK_CRIT);
                self.send_to_tracking_players_and_self(CAnimate::critical_hit(target.id()));
            }
            AttackVisualKind::Normal { full_strength } => {
                self.play_attack_sound(if full_strength {
                    &sound_events::ENTITY_PLAYER_ATTACK_STRONG
                } else {
                    &sound_events::ENTITY_PLAYER_ATTACK_WEAK
                });
            }
            AttackVisualKind::Sweep | AttackVisualKind::Stab => {}
        }

        if magic_boost > 0.0 {
            self.send_to_tracking_players_and_self(CAnimate::magic_critical_hit(target.id()));
        }
    }

    fn send_to_tracking_players_and_self(&self, packet: CAnimate) {
        self.get_world()
            .broadcast_to_entity_trackers(self.id(), packet.clone(), None);
        self.send_packet(packet);
    }

    fn item_attack_interaction(
        &self,
        hand: InteractionHand,
        target: &SharedEntity,
        attacking_item: ItemStack,
        damage_source: &DamageSource,
        apply_to_target: bool,
    ) {
        let entity = target.as_ref();
        // Vanilla hands a part's `parentMob` to the weapon hooks; enchantments keep the part.
        let parent = entity.cast::<dyn PartEntity>().and_then(PartEntity::parent);
        let hurt_target = parent.as_deref().unwrap_or(entity);
        let post_attack_context = EnchantmentPostAttackContext::new(target, damage_source);

        // TODO: apply riptide hit durability to the original stack after slot/hand swaps
        let matches_attacking_item =
            |stack: &ItemStack| !stack.is_empty() && stack.item() == attacking_item.item();
        let (source_item, item_hurt_enemy) = {
            let mut inventory = self.inventory.lock();
            inventory.mutate_item_in_hand(hand, |stack| {
                if !matches_attacking_item(stack) {
                    return (attacking_item.clone(), false);
                }
                let behavior = ITEM_BEHAVIORS.get_behavior(stack.item());
                if let Some(living_target) = hurt_target.cast::<Living<'_>>() {
                    behavior.hurt_enemy(stack, &living_target, &self.living());
                }
                (stack.clone(), stack.get_weapon().is_some())
            })
        };

        if apply_to_target {
            let world = self.get_world();
            enchantment_helper::do_post_attack_effects_with_item_source(
                &world,
                entity,
                Some(source_item),
                &post_attack_context,
            );
        }

        if !item_hurt_enemy {
            return;
        }

        let Some(living_target) = hurt_target.cast::<Living<'_>>() else {
            return;
        };
        let has_infinite_materials = self.has_infinite_materials();
        let mut inventory = self.inventory.lock();
        inventory.mutate_item_in_hand(hand, |stack| {
            if !matches_attacking_item(stack) {
                return;
            }
            let behavior = ITEM_BEHAVIORS.get_behavior(stack.item());
            behavior.post_hurt_enemy(stack, &living_target, &self.living());
            if let Some(damage) = behavior.item_damage_per_attack(stack) {
                stack.hurt_and_break(damage, has_infinite_materials);
            }
        });
    }

    /// Interacts with an entity using the held item.
    pub fn interact_on(
        &self,
        entity: &dyn Entity,
        hand: InteractionHand,
        location: DVec3,
    ) -> InteractionResult {
        if self.is_spectator() {
            // TODO: Open entity menu providers in spectator once that foundation exists.
            return InteractionResult::Pass;
        }

        let inventory_access = InventoryAccess::new(Arc::clone(&self.inventory), hand);
        if inventory_access.with_item(|item| self.is_item_on_cooldown(item)) {
            return InteractionResult::Pass;
        }
        let original_count = inventory_access.with_item(|item| item.count);
        let result = entity.interact(self, hand, location);

        if self.has_infinite_materials() {
            inventory_access.with_item(|item| {
                if item.count < original_count {
                    item.count = original_count;
                }
            });
        }

        if result.consumes_action() {
            return result;
        }

        if inventory_access.with_item(|item| item.is_empty()) {
            return InteractionResult::Pass;
        }
        let Some(living_entity) = entity.cast::<Living<'_>>() else {
            return InteractionResult::Pass;
        };
        let result = living_entity.interact_living_entity_with_equippable(self, hand);
        if self.has_infinite_materials() {
            inventory_access.with_item(|item| {
                if item.count < original_count {
                    item.count = original_count;
                }
            });
        }
        if result.consumes_action() {
            return result;
        }

        let item_ref = inventory_access.with_item(|item| item.item());
        let item_behavior = ITEM_BEHAVIORS.get_behavior(item_ref);
        let result = inventory_access.with_item(|item| {
            item_behavior.interact_living_entity(item, self, &living_entity, hand)
        });
        if self.has_infinite_materials() {
            inventory_access.with_item(|item| {
                if item.count < original_count {
                    item.count = original_count;
                }
            });
        }
        result
    }

    /// Handles a client request to attack an entity.
    pub fn handle_attack(self: &Arc<Self>, packet: SAttack) {
        if !self.has_client_loaded() || self.is_spectator() {
            return;
        }

        let world = self.get_world();
        let Some(target) = world.get_accessible_entity_or_part_by_id(packet.entity_id) else {
            return;
        };

        self.reset_last_action_time();

        let target_pos = target.block_position();
        if !world.world_border_snapshot().is_within_bounds_with_margin(
            f64::from(target_pos.x()),
            f64::from(target_pos.z()),
            0.0,
        ) {
            return;
        }

        let main_hand_item = self.item_in_hand(InteractionHand::MainHand);

        if !self.is_within_attack_range_with_buffer(
            &main_hand_item,
            target.bounding_box(),
            ATTACK_RANGE_BUFFER,
        ) {
            return;
        }

        if main_hand_item.get_piercing_weapon().is_some() {
            return;
        }

        if Self::is_invalid_attack_target(self.id(), target.id(), target.entity_type()) {
            self.disconnect(Self::invalid_entity_attacked_message());
            log::warn!(
                "Player {} tried to attack an invalid entity",
                self.gameprofile.name()
            );
            return;
        }

        if self.cannot_attack_with_item(&main_hand_item, 5) {
            return;
        }

        let _ = self.attack(&target);
    }

    pub(super) fn cannot_attack_with_item(&self, item_stack: &ItemStack, tolerance: i32) -> bool {
        let required_strength = item_stack.minimum_attack_charge();
        if required_strength <= 0.0 {
            return false;
        }

        let optimistic_strength = {
            let ticker = self.tick_state.lock().attack_strength_ticker() + tolerance;
            ticker as f32 / self.current_item_attack_strength_delay()
        };
        optimistic_strength < required_strength
    }

    pub(super) fn is_invalid_attack_target(
        player_id: i32,
        target_id: i32,
        target_type: EntityTypeRef,
    ) -> bool {
        target_id == player_id
            || target_type == &vanilla_entities::ITEM
            || target_type == &vanilla_entities::EXPERIENCE_ORB
    }

    /// Handles a client request to interact with an entity.
    pub fn handle_interact(&self, packet: SInteract) {
        if !self.has_client_loaded() {
            return;
        }

        let world = self.get_world();
        self.reset_last_action_time();
        let target = world.get_accessible_entity_or_part_by_id(packet.entity_id);
        self.set_crouching(packet.using_secondary_action);
        let Some(target) = target else {
            return;
        };

        let target_pos = target.block_position();
        if !world.world_border_snapshot().is_within_bounds_with_margin(
            f64::from(target_pos.x()),
            f64::from(target_pos.z()),
            0.0,
        ) {
            return;
        }

        if !self.is_within_entity_interaction_range_with_buffer(
            target.bounding_box(),
            ENTITY_INTERACTION_RANGE_BUFFER,
        ) {
            return;
        }

        let animation = self.living().interact_animation(packet.hand);
        let result = self.interact_on(target.as_ref(), packet.hand, packet.location);
        self.swing_after_interaction(packet.hand, animation, result);
        self.broadcast_inventory_changes();
    }

    /// Awards stats and sends particles when an entity gets attacked by this player.
    pub fn damage_stats_and_hearts(&self, entity: &dyn Entity, old_entity_living_health: f32) {
        const PARTICLES_PER_HEALTH: f32 = 0.5;
        /// Vanilla sends no damage indicators for hits of this much damage or less.
        const MIN_DAMAGE_FOR_INDICATORS: f32 = 2.0;
        /// Indicator particles per point of damage dealt, truncated to a whole count.
        const INDICATORS_PER_DAMAGE: f64 = 0.5;
        const PARTICLE_SPREAD_XZ: f64 = 0.1;
        const PARTICLE_SPEED: f64 = 0.2;

        if let Some(entity) = entity.cast::<Living<'_>>() {
            let actual_damage = old_entity_living_health - entity.health();
            self.award_custom_stat_with_count(
                &vanilla_custom_stats::DAMAGE_DEALT,
                round_f32(actual_damage * DAMAGE_STAT_SCALE),
            );

            if actual_damage <= MIN_DAMAGE_FOR_INDICATORS {
                return;
            }
            let count = (f64::from(actual_damage) * INDICATORS_PER_DAMAGE) as i32;
            let offset = DVec3::new(
                0.0,
                f64::from(entity.base().dimensions().height * PARTICLES_PER_HEALTH),
                0.0,
            );
            self.get_world().send_particles(
                ParticleData::simple(&vanilla_particle_types::DAMAGE_INDICATOR),
                entity.position().add(offset),
                count,
                DVec3::new(PARTICLE_SPREAD_XZ, 0.0, PARTICLE_SPREAD_XZ),
                PARTICLE_SPEED,
            );
        }
    }
}
