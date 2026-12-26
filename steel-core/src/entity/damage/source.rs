use std::fmt;
use std::sync::Arc;

use glam::DVec3;
use text_components::{TextComponent, translation::TranslatedMessage};

use steel_registry::{
    REGISTRY, TagQuery, TaggedRegistryExt, damage_type::DamageScaling, damage_type::DamageType,
    data_components::vanilla_components::CUSTOM_NAME, vanilla_damage_type_tags,
    vanilla_damage_types, vanilla_item_tags::ItemTag,
};

use crate::behavior::ITEM_BEHAVIORS;
use crate::entity::EntityCast as _;
use crate::entity::{Living, SharedEntity, get_kill_credit};
use crate::inventory::equipment::EquipmentSlot;
use crate::player::Player;

/// Describes damage while retaining the exact direct and causing entity allocations.
///
/// Removal and respawn never rebind attribution. Store recent sources in
/// [`super::DamageHistory`] to avoid self/mutual ownership cycles.
#[derive(Clone)]
pub struct DamageSource {
    /// The damage type registry entry.
    pub damage_type: &'static DamageType,
    causing_entity: Option<SharedEntity>,
    direct_entity: Option<SharedEntity>,
    source_position: Option<DVec3>,
}

impl DamageSource {
    /// Environmental damage with no entity or position context (void, starvation, etc.).
    #[must_use]
    pub const fn environment(damage_type: &'static DamageType) -> Self {
        Self {
            damage_type,
            causing_entity: None,
            direct_entity: None,
            source_position: None,
        }
    }

    /// Damage delivered directly by its causing entity.
    #[must_use]
    pub fn direct(damage_type: &'static DamageType, entity: SharedEntity) -> Self {
        Self {
            damage_type,
            causing_entity: Some(Arc::clone(&entity)),
            direct_entity: Some(entity),
            source_position: None,
        }
    }

    /// Explosion damage directly from `direct`, credited to `cause`.
    ///
    /// Vanilla `DamageSources.explosion(entity, cause)`: only a blast with both entities
    /// uses `player_explosion`, whatever the cause actually is.
    #[must_use]
    pub fn explosion(direct: Option<SharedEntity>, cause: Option<SharedEntity>) -> Self {
        let damage_type = if direct.is_some() && cause.is_some() {
            &vanilla_damage_types::PLAYER_EXPLOSION
        } else {
            &vanilla_damage_types::EXPLOSION
        };
        Self {
            damage_type,
            causing_entity: cause,
            direct_entity: direct,
            source_position: None,
        }
    }

    /// Adds the entity ultimately responsible for the damage.
    #[must_use]
    pub fn with_causing_entity(mut self, entity: SharedEntity) -> Self {
        self.causing_entity = Some(entity);
        self
    }

    /// Adds the direct entity that delivered the damage.
    #[must_use]
    pub fn with_direct_entity(mut self, entity: SharedEntity) -> Self {
        self.direct_entity = Some(entity);
        self
    }

    /// The original cause (e.g. a projectile's shooter), retained after removal.
    #[must_use]
    pub const fn causing_entity(&self) -> Option<&SharedEntity> {
        self.causing_entity.as_ref()
    }

    /// The original direct entity (e.g. the projectile), retained after removal.
    #[must_use]
    pub const fn direct_entity(&self) -> Option<&SharedEntity> {
        self.direct_entity.as_ref()
    }

    /// The explicit source position, or the direct entity's position when none was set.
    /// Distinct from the raw position sent in packets.
    #[must_use]
    pub fn source_position(&self) -> Option<DVec3> {
        self.source_position
            .or_else(|| self.direct_entity().map(|entity| entity.position()))
    }

    /// The explicit source position without the direct-entity fallback, used by the
    /// damage-event packet.
    #[must_use]
    pub const fn source_position_raw(&self) -> Option<DVec3> {
        self.source_position
    }

    /// Whether the causing player has vanilla infinite-materials abilities.
    #[must_use]
    pub fn is_creative_player(&self) -> bool {
        self.causing_entity()
            .and_then(|entity| entity.cast::<Player>())
            .is_some_and(Player::has_infinite_materials)
    }

    /// Adds the vanilla source position used by damage events and knockback.
    #[must_use]
    pub const fn with_source_position(mut self, source_position: DVec3) -> Self {
        self.source_position = Some(source_position);
        self
    }

    /// Whether this damage bypasses creative/spectator invulnerability.
    #[must_use]
    pub fn bypasses_invulnerability(&self) -> bool {
        self.is(vanilla_damage_type_tags::DamageTypeTag::BYPASSES_INVULNERABILITY)
    }

    /// Returns whether this damage type is in the given vanilla damage-type tag.
    #[must_use]
    pub fn is(&self, tag: &(impl TagQuery<DamageType> + ?Sized)) -> bool {
        REGISTRY.damage_types.is_in_tag(self.damage_type, tag)
    }

    /// Whether the damage was dealt directly by the causing entity rather than
    /// indirectly, e.g. by a thrown projectile.
    #[must_use]
    pub fn is_direct(&self) -> bool {
        match (self.causing_entity(), self.direct_entity()) {
            (None, None) => true,
            (Some(cause), Some(direct)) => Arc::ptr_eq(cause, direct),
            _ => false,
        }
    }

    /// Whether this damage bypasses the invulnerability cooldown timer.
    /// No vanilla damage types currently use this, but the logic exists in
    /// `LivingEntity.hurtServer()`.
    /// TODO: use damage type tag query once supported
    #[expect(clippy::unused_self, reason = "this is an api function")]
    #[must_use]
    pub const fn bypasses_cooldown(&self) -> bool {
        false
    }

    /// Returns the death message shown for `victim`.
    #[must_use]
    pub fn get_localized_death_message(&self, victim: &Living<'_>) -> TextComponent {
        let death_message = format!("death.attack.{}", self.damage_type.message_id);

        let Some(name_entity) = self.causing_entity().or_else(|| self.direct_entity()) else {
            let victim_name = victim.display_name();
            let Some(kill_credit) = victim
                .level()
                .and_then(|world| get_kill_credit(victim, world.as_ref()))
            else {
                return translated_message(death_message, vec![victim_name]);
            };
            return translated_message(
                format!("{death_message}.player"),
                vec![victim_name, kill_credit.display_name()],
            );
        };

        let name = name_entity.display_name();

        let mut weapon_name = None;
        if let Some(living) = self
            .causing_entity()
            .and_then(|entity| entity.cast::<Living<'_>>())
        {
            living.with_equipment_slot(EquipmentSlot::MainHand, &mut |item| {
                if !item.is_empty() && item.has(CUSTOM_NAME) {
                    weapon_name = Some(ITEM_BEHAVIORS.display_name(item));
                }
            });
        }

        let victim_name = victim.display_name();
        match weapon_name {
            Some(weapon_name) => translated_message(
                format!("{death_message}.item"),
                vec![victim_name, name, weapon_name],
            ),
            _ => translated_message(death_message, vec![victim_name, name]),
        }
    }

    /// Returns whether this hit knocks players back even when it deals no damage.
    #[must_use]
    pub fn knocks_back_players_without_damage(&self) -> bool {
        let Some(direct_entity) = &self.direct_entity else {
            return false;
        };
        let mut knocks_back = false;
        direct_entity.with_weapon_item(&mut |weapon| {
            knocks_back = weapon.is_some_and(|weapon| {
                weapon
                    .item()
                    .has_tag(ItemTag::KNOCKS_BACK_PLAYERS_EVEN_WITH_ZERO_DAMAGE)
            });
        });
        knocks_back
    }

    /// Whether this damage scales with difficulty for the retained causing entity.
    #[must_use]
    pub fn scales_with_difficulty(&self) -> bool {
        let causing_entity = self.causing_entity();
        match self.damage_type.scaling {
            DamageScaling::Never => false,
            DamageScaling::WhenCausedByLivingNonPlayer => causing_entity.is_some_and(|entity| {
                entity.is_type::<Living<'_>>() && !entity.is_type::<Player>()
            }),
            DamageScaling::Always => true,
        }
    }
}

pub(crate) fn translated_message(key: String, args: Vec<TextComponent>) -> TextComponent {
    TextComponent::translated(TranslatedMessage {
        key: key.into(),
        fallback: None,
        args: Some(args.into_boxed_slice()),
    })
}

impl fmt::Debug for DamageSource {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DamageSource")
            .field("damage_type", &self.damage_type)
            .field(
                "causing_entity",
                &self
                    .causing_entity
                    .as_ref()
                    .map(|entity| entity.generation()),
            )
            .field(
                "direct_entity",
                &self
                    .direct_entity
                    .as_ref()
                    .map(|entity| entity.generation()),
            )
            .field("source_position", &self.source_position)
            .finish()
    }
}
