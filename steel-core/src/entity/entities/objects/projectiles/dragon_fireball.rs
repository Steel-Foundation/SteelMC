//! Ender dragon fireball projectile entity (`DragonFireball`).

use std::sync::Arc;

use steel_macros::entity_behavior;
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::particle_type::{ParticleData, PowerParticleOption};
use steel_registry::vanilla_entity_data::DragonFireballEntityData;
use steel_registry::{
    MobEffectInstance, level_events, vanilla_entities, vanilla_mob_effects, vanilla_particle_types,
};
use steel_utils::locks::SyncMutex;

use crate::entity::entities::AreaEffectCloudEntity;
use crate::entity::prelude::*;
use crate::entity::projectile::{self, ProjectileTable, hurting};
use crate::entity::{
    EntityBase, EntityProps, EntityTable, HurtingProjectileBase, Living, ProjectileBase,
    ProjectileHit, ProjectileProps, RemovalReason, next_entity_id,
};

const SPLASH_HORIZONTAL_RANGE: f64 = 4.0;
const SPLASH_VERTICAL_RANGE: f64 = 2.0;
const MAX_SNAP_DISTANCE_SQR: f64 = 16.0;
const CLOUD_RADIUS: f32 = 3.0;
const CLOUD_MAX_RADIUS: f32 = 7.0;
const CLOUD_DURATION: i32 = 600;
const CLOUD_POTION_DURATION_SCALE: f32 = 0.25;
const CLOUD_EFFECT_DURATION: i32 = 1;
const CLOUD_EFFECT_AMPLIFIER: i32 = 1;
const SILENT_LEVEL_EVENT_DATA: i32 = -1;
const AUDIBLE_LEVEL_EVENT_DATA: i32 = 1;

/// A dragon fireball that spawns a lingering dragon-breath cloud on impact.
#[entity_behavior(class = "DragonFireball")]
#[derive(Entity)]
pub struct DragonFireballEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    #[entity(component)]
    projectile: ProjectileBase,
    #[entity(component)]
    hurting_projectile: HurtingProjectileBase,
    entity_data: SyncMutex<DragonFireballEntityData>,
}

impl FromEntityBase for DragonFireballEntity {
    fn from_base(base: EntityBase, entity_type: EntityTypeRef) -> Self {
        Self {
            base,
            entity_type,
            projectile: ProjectileBase::new(),
            hurting_projectile: HurtingProjectileBase::default(),
            entity_data: SyncMutex::new(DragonFireballEntityData::new()),
        }
    }
}

impl DragonFireballEntity {
    fn projectile_on_hit(&self, hit: &ProjectileHit) {
        projectile::on_hit(self, hit);
        if let ProjectileHit::Entity(entity_hit) = hit
            && self.projectile().owned_by(entity_hit.entity.as_ref())
        {
            return;
        }
        let Some(world) = self.level() else {
            return;
        };

        let search_box = self.bounding_box().inflate_xyz(
            SPLASH_HORIZONTAL_RANGE,
            SPLASH_VERTICAL_RANGE,
            SPLASH_HORIZONTAL_RANGE,
        );
        let living_targets = world
            .get_entities_in_aabb_matching(&search_box, |entity| entity.is_type::<Living<'_>>());

        let cloud = AreaEffectCloudEntity::new(
            &vanilla_entities::AREA_EFFECT_CLOUD,
            next_entity_id(),
            self.position(),
            Arc::downgrade(&world),
        );
        if let Some(owner) = self.projectile().owner()
            && owner.is_type::<Living<'_>>()
        {
            cloud.set_owner(Some(&owner));
        }

        cloud.set_custom_particle(Some(ParticleData::new(
            &vanilla_particle_types::DRAGON_BREATH,
            PowerParticleOption::new(1.0),
        )));
        cloud.set_radius(CLOUD_RADIUS);
        cloud.set_duration(CLOUD_DURATION);
        cloud.set_radius_per_tick((CLOUD_MAX_RADIUS - cloud.radius()) / cloud.duration() as f32);
        cloud.set_potion_duration_scale(CLOUD_POTION_DURATION_SCALE);
        cloud.add_effect(MobEffectInstance::simple(
            vanilla_mob_effects::INSTANT_DAMAGE,
            CLOUD_EFFECT_DURATION,
            CLOUD_EFFECT_AMPLIFIER,
        ));

        let origin = self.position();
        for target in living_targets {
            if origin.distance_squared(target.position()) < MAX_SNAP_DISTANCE_SQR {
                cloud.base().set_position_local(target.position());
                break;
            }
        }

        world.level_event(
            level_events::PARTICLES_DRAGON_FIREBALL_SPLASH,
            self.block_position(),
            if self.is_silent() {
                SILENT_LEVEL_EVENT_DATA
            } else {
                AUDIBLE_LEVEL_EVENT_DATA
            },
            None,
        );
        if let Err(error) = world.try_add_entity(cloud) {
            log::debug!("failed to add dragon fireball cloud: {error}");
        }
        self.set_removed(RemovalReason::Discarded);
    }
}

impl EntityTable for DragonFireballEntity {
    type Layer = HurtingProjectileLayer;
    const ENTITY: EntityProps<Self> = hurting::entity_props();
}

impl ProjectileTable for DragonFireballEntity {
    const PROJECTILE: ProjectileProps<Self> = ProjectileProps {
        on_hit: Self::projectile_on_hit,
        ..hurting::projectile_props()
    };
}

impl hurting::HurtingProjectile for DragonFireballEntity {
    const SHOULD_BURN: bool = false;
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use glam::DVec3;

    use steel_registry::{init_vanilla_registry, vanilla_entities};
    use steel_utils::{BlockPos, ChunkPos, Direction, WorldAabb};

    use super::*;
    use crate::entity::SharedEntity;
    use crate::entity::entities::PigEntity;
    use crate::entity::projectile::EntityHitResult;
    use crate::test_support::{fresh_test_world, insert_ready_full_chunk};
    use crate::world::ClipHitResult;

    #[test]
    fn hitting_block_spawns_dragon_breath_cloud_snapped_to_nearby_living() {
        init_vanilla_registry();
        let fixture = fresh_test_world("dragon_fireball_hit");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));

        let pig_pos = DVec3::new(9.5, 65.0, 8.0);
        let pig = PigEntity::new(
            &vanilla_entities::PIG,
            next_entity_id(),
            pig_pos,
            Arc::downgrade(world),
        );
        world
            .try_add_entity(Arc::<PigEntity>::clone(&pig))
            .expect("pig should attach");

        let fireball = DragonFireballEntity::new(
            &vanilla_entities::DRAGON_FIREBALL,
            next_entity_id(),
            DVec3::new(8.0, 65.0, 8.0),
            Arc::downgrade(world),
        );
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
        fireball.projectile().on_hit(&hit);

        assert!(fireball.is_removed());
        let cloud = world
            .get_entities_in_aabb_matching(
                &WorldAabb::new(0.0, 60.0, 0.0, 16.0, 70.0, 16.0),
                |entity| entity.is_type::<AreaEffectCloudEntity>(),
            )
            .into_iter()
            .next()
            .expect("dragon fireball should spawn an area effect cloud");
        assert_eq!(cloud.position(), pig_pos);
    }

    #[test]
    fn hitting_its_own_owner_is_ignored() {
        init_vanilla_registry();
        let fixture = fresh_test_world("dragon_fireball_owner");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));

        let owner: SharedEntity = PigEntity::new(
            &vanilla_entities::PIG,
            next_entity_id(),
            DVec3::new(8.0, 65.0, 8.0),
            Arc::downgrade(world),
        );
        world
            .try_add_entity(Arc::clone(&owner))
            .expect("owner should attach");

        let fireball = DragonFireballEntity::new(
            &vanilla_entities::DRAGON_FIREBALL,
            next_entity_id(),
            DVec3::new(8.0, 65.0, 8.0),
            Arc::downgrade(world),
        );
        fireball.projectile().set_owner(Some(&owner));

        let hit = ProjectileHit::Entity(EntityHitResult {
            entity: owner,
            location: DVec3::new(8.0, 65.0, 8.0),
        });
        fireball.projectile().on_hit(&hit);

        assert!(!fireball.is_removed());
    }
}
