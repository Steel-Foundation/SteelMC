//! Thrown bottle o' enchanting (`ThrownExperienceBottle`).

use glam::DVec3;

use steel_macros::entity_behavior;
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::vanilla_entity_data::ExperienceBottleEntityData;
use steel_registry::{level_events, vanilla_items};
use steel_utils::locks::SyncMutex;

use crate::entity::entities::ExperienceOrbEntity;
use crate::entity::prelude::*;
use crate::entity::projectile::throwable;
use crate::entity::projectile::throwable_item::ThrownItem;
use crate::entity::projectile::{self, ProjectileHit, ProjectileProps, ProjectileTable};
use crate::entity::{EntityBase, EntityProps, EntityTable, ProjectileBase, RemovalReason};

const DEFAULT_GRAVITY: f64 = 0.07;
/// Packed ARGB splash color matching vanilla `PotionContents.getColor(Potions.WATER)`.
const SPLASH_COLOR: i32 = -13_083_194;
const BASE_EXPERIENCE: i32 = 3;
const EXPERIENCE_RANDOM_BOUND: i32 = 5;

/// A thrown bottle o' enchanting that shatters into experience orbs on impact.
#[entity_behavior(class = "ThrownExperienceBottle")]
#[derive(Entity)]
pub struct ThrownExperienceBottleEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    #[entity(component)]
    projectile: ProjectileBase,
    #[entity(component)]
    thrown_item: ThrownItem,
    entity_data: SyncMutex<ExperienceBottleEntityData>,
}

impl FromEntityBase for ThrownExperienceBottleEntity {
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

impl EntityTable for ThrownExperienceBottleEntity {
    type Layer = ThrowableLayer;
    const ENTITY: EntityProps<Self> = EntityProps {
        default_gravity: |_| DEFAULT_GRAVITY,
        ..throwable::entity_props()
    };
}

impl ThrownExperienceBottleEntity {
    fn projectile_on_hit(&self, hit: &ProjectileHit) {
        projectile::on_hit(self, hit);
        let Some(world) = self.level() else {
            return;
        };

        let block_pos = self.block_position();
        world.level_event(
            level_events::PARTICLES_SPELL_POTION_SPLASH,
            block_pos,
            SPLASH_COLOR,
            None,
        );
        if !self.is_silent() {
            world.level_event(level_events::SOUND_SPELL_POTION_SPLASH, block_pos, 0, None);
        }

        let xp_count = BASE_EXPERIENCE
            + rand::random_range(0..EXPERIENCE_RANDOM_BOUND)
            + rand::random_range(0..EXPERIENCE_RANDOM_BOUND);

        let rough_direction = match hit {
            ProjectileHit::Block { hit, .. } => {
                let (dx, dy, dz) = hit.direction.offset();
                DVec3::new(f64::from(dx), f64::from(dy), f64::from(dz))
            }
            ProjectileHit::Entity(_) => -self.velocity(),
        };
        ExperienceOrbEntity::award_with_direction(
            &world,
            hit.location(),
            rough_direction,
            xp_count,
        );
        self.set_removed(RemovalReason::Discarded);
    }
}

impl ProjectileTable for ThrownExperienceBottleEntity {
    const PROJECTILE: ProjectileProps<Self> = ProjectileProps {
        on_hit: Self::projectile_on_hit,
        ..throwable::projectile_props()
    };
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use glam::DVec3;

    use steel_registry::{init_vanilla_registry, vanilla_entities, vanilla_items};
    use steel_utils::{BlockPos, ChunkPos, Direction, WorldAabb};

    use super::*;
    use crate::behavior::init_behaviors;
    use crate::entity::next_entity_id;
    use crate::test_support::{fresh_test_world, insert_ready_full_chunk};
    use crate::world::ClipHitResult;

    #[test]
    fn hitting_a_block_spawns_experience_orbs_and_discards_bottle() {
        init_vanilla_registry();
        init_behaviors();
        let fixture = fresh_test_world("experience_bottle_hit_block");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));

        let bottle = ThrownExperienceBottleEntity::new(
            &vanilla_entities::EXPERIENCE_BOTTLE,
            next_entity_id(),
            DVec3::new(8.0, 66.0, 8.0),
            Arc::downgrade(world),
        );
        assert!(
            bottle
                .throwable_item()
                .item()
                .is(&vanilla_items::EXPERIENCE_BOTTLE)
        );
        assert_eq!(bottle.default_gravity(), DEFAULT_GRAVITY);

        let hit = ProjectileHit::Block {
            location: DVec3::new(8.0, 65.0, 8.0),
            hit: ClipHitResult {
                location: DVec3::new(8.0, 65.0, 8.0),
                direction: Direction::Up,
                block_pos: BlockPos::new(8, 64, 8),
                miss: false,
                inside: false,
                world_border_hit: false,
            },
        };
        bottle.projectile().on_hit(&hit);

        assert!(bottle.is_removed());
        let total_xp: i32 = world
            .get_entities_in_aabb_matching(
                &WorldAabb::new(0.0, 60.0, 0.0, 16.0, 70.0, 16.0),
                |entity| entity.is_type::<ExperienceOrbEntity>(),
            )
            .into_iter()
            .filter_map(|entity| {
                entity
                    .cast::<ExperienceOrbEntity>()
                    .map(|orb| orb.value() * orb.count())
            })
            .sum();
        assert!(
            (3..=11).contains(&total_xp),
            "expected vanilla 3..=11 XP from bottle, got {total_xp}"
        );
    }
}
