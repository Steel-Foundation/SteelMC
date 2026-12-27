//! Vanilla `Snowball`.

use glam::DVec3;

use steel_macros::entity_behavior;
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::vanilla_entity_data::SnowballEntityData;
use steel_registry::{vanilla_entities, vanilla_items};
use steel_utils::locks::SyncMutex;

use crate::entity::EntityTable;
use crate::entity::SharedEntity;
use crate::entity::prelude::*;
use crate::entity::projectile::ProjectileTable;
use crate::entity::projectile::throwable_item::ThrownItem;
use crate::entity::projectile::{ProjectileBase, ProjectileProps};
use crate::entity::projectile::{throwable, throwable_ball};
use crate::entity::{Entity, EntityBase, EntityProps};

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
    const ENTITY: EntityProps<Self> = throwable_ball::entity_props();
}

impl SnowballEntity {
    fn projectile_on_hit_entity(&self, target: &SharedEntity, location: DVec3) {
        let damage = if target.entity_type() == &vanilla_entities::BLAZE {
            BLAZE_HIT_DAMAGE
        } else {
            0.0
        };

        throwable_ball::on_hit_entity(self, target, location, damage);
    }
}

impl ProjectileTable for SnowballEntity {
    const PROJECTILE: ProjectileProps<Self> = ProjectileProps {
        on_hit: |ball, hit| throwable_ball::on_hit(ball, hit, None),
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
