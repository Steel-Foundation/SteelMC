use glam::DVec3;

use steel_macros::entity_behavior;
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::vanilla_entity_data::ExperienceBottleEntityData;
use steel_registry::{level_events, vanilla_items};
use steel_utils::locks::SyncMutex;

use crate::entity::EntityTable;
use crate::entity::ProjectileHit;
use crate::entity::entities::ExperienceOrbEntity;
use crate::entity::prelude::*;
use crate::entity::projectile;
use crate::entity::projectile::ProjectileTable;
use crate::entity::projectile::throwable;
use crate::entity::projectile::throwable_item::ThrownItem;
use crate::entity::projectile::{ProjectileBase, ProjectileProps};
use crate::entity::{Entity, EntityBase, EntityProps, RemovalReason};

const EXPERIENCE_BOTTLE_PARTICLE_COLOR: i32 = -13_083_194;
const MIN_EXPERIENCE: i32 = 3;
const EXPERIENCE_ROLL_BOUND: i32 = 5;

/// A thrown experience bottle that releases experience orbs on impact.
#[entity_behavior(class = "ThrownExperienceBottle")]
#[derive(Entity)]
pub struct ExperienceBottleEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    #[entity(component)]
    projectile: ProjectileBase,
    #[entity(component)]
    thrown_item: ThrownItem,
    entity_data: SyncMutex<ExperienceBottleEntityData>,
}

impl FromEntityBase for ExperienceBottleEntity {
    fn from_base(base: EntityBase, entity_type: EntityTypeRef) -> Self {
        let mut entity_data = ExperienceBottleEntityData::new();
        let thrown_item = ThrownItem::new(&vanilla_items::EXPERIENCE_BOTTLE, &mut entity_data);
        Self {
            base,
            entity_type,
            projectile: ProjectileBase::new(),
            thrown_item,
            entity_data: SyncMutex::new(entity_data),
        }
    }
}

impl EntityTable for ExperienceBottleEntity {
    type Layer = ThrowableLayer;
    const ENTITY: EntityProps<Self> = EntityProps {
        default_gravity: |_| 0.07,
        ..throwable::entity_props()
    };
}

impl ExperienceBottleEntity {
    fn projectile_on_hit(&self, hit: &ProjectileHit) {
        projectile::on_hit(self, hit);
        let Some(world) = self.level() else {
            return;
        };

        world.level_event(
            level_events::PARTICLES_SPELL_POTION_SPLASH,
            self.block_position(),
            EXPERIENCE_BOTTLE_PARTICLE_COLOR,
            None,
        );
        if !self.is_silent() {
            world.level_event(
                level_events::SOUND_SPELL_POTION_SPLASH,
                self.block_position(),
                0,
                None,
            );
        }

        let experience = MIN_EXPERIENCE
            + rand::random_range(0..EXPERIENCE_ROLL_BOUND)
            + rand::random_range(0..EXPERIENCE_ROLL_BOUND);
        let direction = match hit {
            ProjectileHit::Block { hit, .. } => {
                let (x, y, z) = hit.direction.offset();
                DVec3::new(f64::from(x), f64::from(y), f64::from(z))
            }
            ProjectileHit::Entity(_) => -self.velocity(),
        };
        ExperienceOrbEntity::award_with_direction(&world, hit.location(), direction, experience);
        self.set_removed(RemovalReason::Discarded);
    }
}

impl ProjectileTable for ExperienceBottleEntity {
    const PROJECTILE: ProjectileProps<Self> = ProjectileProps {
        on_hit: Self::projectile_on_hit,
        ..throwable::projectile_props()
    };
}
