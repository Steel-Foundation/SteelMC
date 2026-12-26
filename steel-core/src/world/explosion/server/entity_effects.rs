//! Entity damage, knockback, and post-explosion callbacks.

use glam::DVec3;

use steel_protocol::packets::game::CAddEntityMotion;
use steel_registry::vanilla_entity_type_tags::EntityTypeTag;
use steel_registry::{REGISTRY, TaggedRegistryExt as _, vanilla_attributes};
use steel_utils::{BlockPos, WorldAabb};

use super::ServerExplosion;
use super::exposure::EntityExplosionExposure;
use crate::behavior::BlockCollisionContext;
use crate::entity::EntityCast as _;
use crate::entity::Living;
use crate::entity::Projectile;
use crate::entity::SharedEntity;
use crate::entity::entities::PrimedTntEntity;
use crate::player::Player;
use crate::world::explosion::ExplosionDamageCalculator as _;
use crate::world::raycast::ExplosionExposureRaycast;

const MIN_DAMAGE_RADIUS: f32 = 1.0e-5;
const DAMAGE_RADIUS_SCALE: f32 = 2.0;
const ENTITY_QUERY_PADDING: f64 = 1.0;
const NORMALIZE_EPSILON: f64 = 1.0e-5_f32 as f64;

impl ServerExplosion<'_> {
    pub(super) fn hurt_entities(&mut self) {
        if self.radius < MIN_DAMAGE_RADIUS {
            return;
        }

        let double_radius = f64::from(self.radius * DAMAGE_RADIUS_SCALE);
        let bounds = WorldAabb::from_min_max(
            DVec3::new(
                (self.center.x - double_radius - ENTITY_QUERY_PADDING).floor(),
                (self.center.y - double_radius - ENTITY_QUERY_PADDING).floor(),
                (self.center.z - double_radius - ENTITY_QUERY_PADDING).floor(),
            ),
            DVec3::new(
                (self.center.x + double_radius + ENTITY_QUERY_PADDING).floor(),
                (self.center.y + double_radius + ENTITY_QUERY_PADDING).floor(),
                (self.center.z + double_radius + ENTITY_QUERY_PADDING).floor(),
            ),
        );
        let source_id = self.source.as_ref().map(|source| source.id());
        let entities = self.world.get_entities_in_aabb_matching(&bounds, |entity| {
            source_id != Some(entity.id()) && !entity.is_spectator()
        });
        let builtin_entity_effects = self.damage_calculator.has_builtin_entity_effects();
        let mut exposure_raycast =
            ExplosionExposureRaycast::new(self.world.as_ref(), BlockCollisionContext::empty());
        exposure_raycast.configure_clear_grid(
            BlockPos::from(bounds.min_corner()),
            BlockPos::from(bounds.max_corner()),
        );
        // The freshly constructed cache is already safe for the first target.
        let mut reusable_from_previous_tnt = true;

        for entity in entities {
            // Exact Steel PrimedTNT rejects damage, keeps the base no-op explosion callback, and
            // only accepts the impulse. With built-in entity effects, no block mutation can occur
            // between these targets, so their static exposure shapes remain current.
            let inert_primed_tnt = builtin_entity_effects
                && steel_utils::Downcast::downcast_ref::<PrimedTntEntity>(entity.as_ref())
                    .is_some();
            if !reusable_from_previous_tnt || !inert_primed_tnt {
                exposure_raycast.clear();
            }
            reusable_from_previous_tnt = inert_primed_tnt;

            if entity.ignore_explosion(self) {
                continue;
            }
            let distance = entity.position().distance(self.center) / double_radius;
            if distance > 1.0 {
                continue;
            }

            let delta = entity.explosion_damage_origin() - self.center;
            let delta_length = delta.length();
            let direction = if delta_length < NORMALIZE_EPSILON {
                DVec3::ZERO
            } else {
                delta / delta_length
            };
            let should_damage = self
                .damage_calculator
                .should_damage_entity(self, entity.as_ref());
            let knockback_multiplier = self.damage_calculator.knockback_multiplier(entity.as_ref());
            let exposure = if !should_damage && knockback_multiplier == 0.0 {
                0.0
            } else {
                EntityExplosionExposure::capture(entity.as_ref())
                    .calculate_cached_with(&mut exposure_raycast, self.center)
            };

            if should_damage {
                let amount =
                    self.damage_calculator
                        .entity_damage_amount(self, entity.as_ref(), exposure);
                entity.hurt(self.world, &self.damage_source, amount);
            }

            if entity.is_pushed_by_explosions() {
                let knockback_power =
                    (1.0 - distance) * f64::from(exposure) * f64::from(knockback_multiplier);
                Self::push_entity(&entity, direction, knockback_power);
            }

            if REGISTRY
                .entity_types
                .is_in_tag(entity.entity_type(), EntityTypeTag::REDIRECTABLE_PROJECTILE)
                && let Some(projectile) = entity.cast::<Projectile<'_>>()
            {
                projectile.set_owner(self.damage_source.causing_entity());
            }

            entity.on_explosion_hit(self.source.as_deref());
        }
    }

    /// Applies knockback, leaving entities a player controls to that player's client.
    fn push_entity(entity: &SharedEntity, direction: DVec3, power: f64) {
        let resistance = entity.cast::<Living<'_>>().map_or(0.0, |living| {
            living
                .attributes()
                .lock()
                .required_value(vanilla_attributes::EXPLOSION_KNOCKBACK_RESISTANCE)
        });
        let knockback = direction * (power * (1.0 - resistance));

        let controller = entity.controlling_passenger();
        let controller = controller.as_ref().unwrap_or(entity);
        if let Some(player) = controller.cast::<Player>() {
            player.send_packet(CAddEntityMotion::new(entity.id(), knockback));
            if !entity.can_simulate_movement() {
                return;
            }
        }
        entity.push_impulse(knockback);
    }
}
