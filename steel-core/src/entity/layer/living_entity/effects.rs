//! Mob effects on living entities.

use super::Parts;
use super::{
    ActiveMobEffect, Entity, EntityTypeTag, Living, MOB_EFFECT_BEHAVIORS, MobEffectAddResult,
    MobEffectInstance, MobEffectRef, ParticleList, REGISTRY, TaggedRegistryExt,
    vanilla_mob_effects,
};

impl Living<'_> {
    /// `LivingEntity.updateInvisibilityStatus` and `updateGlowingStatus` once effects
    /// changed: effect particles, ambience, invisibility and glowing go to synced data.
    /// Spectators (`ServerPlayer`'s override) stay invisible without particles.
    pub fn sync_mob_effect_data(&self) {
        if !self.living_base().take_effects_dirty() {
            return;
        }

        let mut display = self.living_base().mob_effect_display_state();
        if self.is_spectator() {
            display.particles = ParticleList::default();
            display.invisible = true;
        }
        let (particles, ambient) = (display.particles, display.ambient);
        self.with_synced(move |living| {
            living.effect_particles.set(particles);
            living.effect_ambience.set(ambient);
        });
        let Some(synced) = self.synced_data() else {
            return;
        };
        synced.set_base_invisible_flag(display.invisible);
        synced.set_base_glowing_flag(self.has_glowing_tag() || display.glowing);
    }

    /// Checks if the entity can be affected by potions.
    #[must_use]
    pub fn is_affected_by_potions(&self) -> bool {
        !self.is_dead_or_dying()
    }

    /// Returns whether healing and harm effects are inverted for this entity (e.g. undead mobs).
    #[must_use]
    pub fn is_inverted_heal_and_harm(&self) -> bool {
        REGISTRY
            .entity_types
            .is_in_tag(self.entity_type(), EntityTypeTag::INVERTED_HEALING_AND_HARM)
    }

    /// Returns whether this entity currently has `effect` active.
    #[must_use]
    pub fn has_mob_effect(&self, effect: MobEffectRef) -> bool {
        self.living_base().has_mob_effect(effect)
    }

    /// Returns this entity's active instance of `effect`, if any.
    #[must_use]
    pub fn mob_effect(&self, effect: MobEffectRef) -> Option<ActiveMobEffect> {
        self.living_base().mob_effect(effect)
    }

    /// Returns all active vanilla mob effects.
    #[must_use]
    pub fn active_mob_effects(&self) -> Vec<ActiveMobEffect> {
        self.living_base().active_mob_effects()
    }

    /// Sets active vanilla mob-effect state.
    pub fn set_mob_effect(&self, effect: MobEffectRef, amplifier: i32) {
        self.add_mob_effect(MobEffectInstance::new(effect, amplifier));
    }

    /// Adds or updates active vanilla mob-effect state.
    #[expect(
        clippy::must_use_candidate,
        reason = "callers often ignore whether the effect changed"
    )]
    pub fn add_mob_effect(&self, effect: MobEffectInstance) -> bool {
        self.add_mob_effect_with_source(effect, None)
    }

    /// Adds or updates active vanilla mob-effect state, attributing it to
    /// `source`.
    pub fn add_mob_effect_with_source(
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
        let behavior = MOB_EFFECT_BEHAVIORS.get_behavior(effect_key);
        if result == MobEffectAddResult::Added {
            behavior.on_effect_added(self, effect_key, amplifier);
        }
        behavior.on_effect_started(self, amplifier);
        result.changed()
    }

    /// Sets the presence of a vanilla mob effect.
    pub fn set_mob_effect_active(&self, effect: MobEffectRef, active: bool) {
        if active {
            self.set_mob_effect(effect, 0);
        } else {
            self.remove_mob_effect(effect);
        }
    }

    /// Removes active vanilla mob-effect state.
    #[expect(
        clippy::must_use_candidate,
        reason = "callers often ignore whether an effect was removed"
    )]
    pub fn remove_mob_effect(&self, effect: MobEffectRef) -> bool {
        self.living_base().remove_mob_effect(effect)
    }

    /// Removes all active vanilla mob effects.
    #[expect(
        clippy::must_use_candidate,
        reason = "callers often ignore whether any effect was removed"
    )]
    pub fn remove_all_mob_effect(&self) -> bool {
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
    pub fn tick_mob_effects(&self) {
        let world = self.level();
        let dyn_self = *self;
        for effect in self.active_mob_effects() {
            if !effect.has_remaining_duration() {
                self.living_base().tick_mob_effect_duration(effect.effect());
                continue;
            }

            if effect.should_apply_effect_tick_this_tick(self.tick_count())
                && world
                    .as_deref()
                    .is_some_and(|world| !effect.apply_effect_tick(world, &dyn_self))
            {
                self.remove_mob_effect(effect.effect());
                continue;
            }

            self.living_base().tick_mob_effect_duration(effect.effect());
        }
    }
}

/// `LivingEntity`'s [`LivingProps::can_be_affected`].
///
/// Returns whether this entity accepts a mob-effect instance.
///
/// Concrete entities override this for vanilla class-specific immunities.
#[must_use]
pub fn can_be_affected<E: Parts>(entity: &E, effect: &MobEffectInstance) -> bool {
    let immunity_tag = match effect.effect() {
        effect if effect == vanilla_mob_effects::INFESTED => EntityTypeTag::IMMUNE_TO_INFESTED,
        effect if effect == vanilla_mob_effects::FREEZING => EntityTypeTag::IMMUNE_TO_FREEZING,
        effect if effect == vanilla_mob_effects::OOZING => EntityTypeTag::IMMUNE_TO_OOZING,
        effect if effect == vanilla_mob_effects::REGENERATION => {
            EntityTypeTag::IMMUNE_TO_REGENERATION
        }
        effect if effect == vanilla_mob_effects::POISON => EntityTypeTag::IMMUNE_TO_POISON,
        effect if effect == vanilla_mob_effects::WITHER => EntityTypeTag::IMMUNE_TO_WITHER,
        effect if effect == vanilla_mob_effects::WEAKNESS => EntityTypeTag::IMMUNE_TO_WEAKNESS,
        _ => return true,
    };
    !REGISTRY
        .entity_types
        .is_in_tag(entity.entity_type(), immunity_tag)
}
