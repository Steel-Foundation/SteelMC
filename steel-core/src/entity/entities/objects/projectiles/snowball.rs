//! Vanilla `Snowball`.

use glam::DVec3;

use steel_macros::entity_behavior;
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::vanilla_entity_data::SnowballEntityData;
use steel_registry::{vanilla_entities, vanilla_items};
use steel_utils::entity_events::EntityStatus;
use steel_utils::locks::SyncMutex;

use crate::enchantment_helper::{self, EnchantmentPostAttackContext};
use crate::entity::EntityTable;
use crate::entity::Living;
use crate::entity::ProjectileHit;
use crate::entity::SharedEntity;
use crate::entity::prelude::*;
use crate::entity::projectile;
use crate::entity::projectile::ProjectileTable;
use crate::entity::projectile::throwable;
use crate::entity::projectile::throwable_item::ThrownItem;
use crate::entity::projectile::{ProjectileBase, ProjectileProps};
use crate::entity::{Entity, EntityBase, EntityProps, RemovalReason};

const BLAZE_HIT_DAMAGE: f32 = 3.0;

/// A thrown snowball.
#[entity_behavior(class = "Snowball")]
#[derive(Entity)]
pub struct SnowballEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    #[entity(component)]
    projectile: ProjectileBase,
    #[entity(component)]
    thrown_item: ThrownItem,
    entity_data: SyncMutex<SnowballEntityData>,
}

impl FromEntityBase for SnowballEntity {
    fn from_base(base: EntityBase, entity_type: EntityTypeRef) -> Self {
        let mut entity_data = SnowballEntityData::new();
        let thrown_item = ThrownItem::new(&vanilla_items::SNOWBALL, &mut entity_data);
        Self {
            base,
            entity_type,
            projectile: ProjectileBase::new(),
            thrown_item,
            entity_data: SyncMutex::new(entity_data),
        }
    }
}

impl EntityTable for SnowballEntity {
    type Layer = ThrowableLayer;
    const ENTITY: EntityProps<Self> = EntityProps {
        with_weapon_item: |snowball, visitor| visitor(Some(&snowball.throwable_item().item())),
        ..throwable::entity_props()
    };
}

impl SnowballEntity {
    /// `Snowball.onHit`: breaks into particles on clients and disappears.
    fn projectile_on_hit(&self, hit: &ProjectileHit) {
        projectile::on_hit(self, hit);
        // VANILLA CLIENT-LOCAL: entity event 3 shows the break particles.
        self.broadcast_entity_event(EntityStatus::Death);
        self.set_removed(RemovalReason::Discarded);
    }

    fn projectile_on_hit_entity(&self, target: &SharedEntity, location: DVec3) {
        projectile::on_hit_entity(self, target, location);
        let damage = if target.entity_type() == &vanilla_entities::BLAZE {
            BLAZE_HIT_DAMAGE
        } else {
            0.0
        };
        let Some(world) = target.level() else {
            return;
        };
        let Some(source) = self.projectile().thrown_damage() else {
            return;
        };
        if target.hurt(&world, &source, damage) && damage > 0.0 && target.is_type::<Living<'_>>() {
            let context = EnchantmentPostAttackContext::new(target, &source);
            enchantment_helper::do_post_attack_effects_with_item_source(
                &world,
                target.as_ref(),
                Some(self.throwable_item().item()),
                &context,
            );
        }
    }
}

impl ProjectileTable for SnowballEntity {
    const PROJECTILE: ProjectileProps<Self> = ProjectileProps {
        on_hit: Self::projectile_on_hit,
        on_hit_entity: Self::projectile_on_hit_entity,
        ..throwable::projectile_props()
    };
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use glam::DVec3;

    use steel_registry::{init_vanilla_registry, vanilla_damage_types};
    use steel_utils::{BlockPos, Direction};

    use super::*;
    use crate::behavior::init_behaviors;
    use crate::entity::damage::DamageSource;
    use crate::entity::projectile::ProjectileHit;
    use crate::test_support::test_world;
    use crate::world::ClipHitResult;

    fn snowball() -> Arc<SnowballEntity> {
        SnowballEntity::new(
            &vanilla_entities::SNOWBALL,
            1,
            DVec3::ZERO,
            Arc::downgrade(test_world()),
        )
    }

    #[test]
    fn starts_as_a_snowball_item() {
        init_vanilla_registry();
        assert!(
            snowball()
                .throwable_item()
                .item()
                .is(&vanilla_items::SNOWBALL)
        );
    }

    #[test]
    fn hurt_marks_the_snowball_but_never_damages_it() {
        init_vanilla_registry();
        let snowball = snowball();
        let source = DamageSource::environment(&vanilla_damage_types::GENERIC);

        assert!(!snowball.hurt(test_world(), &source, 1.0));
        assert!(snowball.hurt_marked());

        snowball.clear_hurt_mark();
        snowball.set_invulnerable(true);
        assert!(!snowball.hurt(test_world(), &source, 1.0));
        assert!(!snowball.hurt_marked());
    }

    #[test]
    fn hitting_a_block_discards_the_snowball() {
        init_vanilla_registry();
        init_behaviors();
        let snowball = snowball();
        let hit = ProjectileHit::Block {
            location: DVec3::ZERO,
            hit: ClipHitResult {
                location: DVec3::ZERO,
                direction: Direction::Up,
                block_pos: BlockPos::new(0, 0, 0),
                miss: false,
                inside: false,
                world_border_hit: false,
            },
        };

        snowball.projectile().on_hit(&hit);
        assert!(snowball.is_removed());
    }
}
