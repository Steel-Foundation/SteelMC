//! Vanilla `ThrownEgg`.

use std::sync::Arc;

use glam::DVec3;

use steel_macros::entity_behavior;
use steel_registry::data_components::vanilla_components::CHICKEN_VARIANT;
use steel_registry::entity_type::{EntityDimensions, EntityTypeRef};
use steel_registry::vanilla_entity_data::EggEntityData;
use steel_registry::{vanilla_entities, vanilla_items};
use steel_utils::entity_events::EntityStatus;
use steel_utils::locks::SyncMutex;

use crate::entity::EntityTable;
use crate::entity::ProjectileHit;
use crate::entity::SharedEntity;
use crate::entity::ageable::BABY_START_AGE;
use crate::entity::entities::ChickenEntity;
use crate::entity::prelude::*;
use crate::entity::projectile;
use crate::entity::projectile::ProjectileTable;
use crate::entity::projectile::throwable;
use crate::entity::projectile::throwable_item::ThrownItem;
use crate::entity::projectile::{ProjectileBase, ProjectileProps};
use crate::entity::variant::Variants as _;
use crate::entity::{Entity, EntityBase, EntityProps, RemovalReason, next_entity_id};
use crate::world::World;

/// The size a hatched chick grows from when it is fitted into the world.
const ZERO_SIZED_DIMENSIONS: EntityDimensions = EntityDimensions::new(0.0, 0.0, 0.0);

mod hatch {
    pub const CHANCE: u32 = 8;
    pub const QUAD_CHANCE: u32 = 32;
    pub const QUAD_COUNT: usize = 4;
}

/// A thrown egg, which may hatch chicks where it lands.
#[entity_behavior(class = "ThrownEgg")]
#[derive(Entity)]
pub struct ThrownEggEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    #[entity(component)]
    projectile: ProjectileBase,
    #[entity(component)]
    thrown_item: ThrownItem,
    entity_data: SyncMutex<EggEntityData>,
}

impl FromEntityBase for ThrownEggEntity {
    fn from_base(base: EntityBase, entity_type: EntityTypeRef) -> Self {
        let mut entity_data = EggEntityData::new();
        let thrown_item = ThrownItem::new(&vanilla_items::EGG, &mut entity_data);
        Self {
            base,
            entity_type,
            projectile: ProjectileBase::new(),
            thrown_item,
            entity_data: SyncMutex::new(entity_data),
        }
    }
}

impl EntityTable for ThrownEggEntity {
    type Layer = ThrowableLayer;
    const ENTITY: EntityProps<Self> = throwable::entity_props();
}

impl ThrownEggEntity {
    /// `ThrownEgg.onHit`: one in eight eggs hatch a chick, one in 32 of those
    /// hatch four; then the egg breaks.
    fn projectile_on_hit(&self, hit: &ProjectileHit) {
        projectile::on_hit(self, hit);
        let Some(world) = self.level() else {
            return;
        };
        if rand::random_range(0..hatch::CHANCE) == 0 {
            let count = if rand::random_range(0..hatch::QUAD_CHANCE) == 0 {
                hatch::QUAD_COUNT
            } else {
                1
            };
            for _ in 0..count {
                if !self.hatch_chick(&world) {
                    break;
                }
            }
        }
        // VANILLA CLIENT-LOCAL: entity event 3 shows the break particles.
        self.broadcast_entity_event(EntityStatus::Death);
        self.set_removed(RemovalReason::Discarded);
    }

    /// Hatches a chick where the egg is, with the egg's chicken variant.
    /// Returns `false` when the chick does not fit, which stops the hatching.
    fn hatch_chick(&self, world: &Arc<World>) -> bool {
        let chicken = ChickenEntity::new(
            &vanilla_entities::CHICKEN,
            next_entity_id(),
            self.position(),
            Arc::downgrade(world),
        );
        chicken.animal().set_age(BABY_START_AGE);
        chicken.set_rotation((self.rotation().0, 0.0));
        if let Some(variant) = self.throwable_item().item().get(CHICKEN_VARIANT) {
            chicken.set_variant(variant.value());
        }
        if !chicken.fudge_position_after_size_change(ZERO_SIZED_DIMENSIONS) {
            return false;
        }
        if let Err(error) = world.try_add_entity(chicken) {
            // Vanilla `addFreshEntity` drops the chick silently.
            log::debug!("failed to add hatched chick: {error}");
        }
        true
    }

    fn projectile_on_hit_entity(&self, target: &SharedEntity, location: DVec3) {
        projectile::on_hit_entity(self, target, location);
        if let Some(world) = target.level()
            && let Some(source) = self.projectile().thrown_damage()
        {
            target.hurt(&world, &source, 0.0);
        }
    }
}

impl ProjectileTable for ThrownEggEntity {
    const PROJECTILE: ProjectileProps<Self> = ProjectileProps {
        on_hit: Self::projectile_on_hit,
        on_hit_entity: Self::projectile_on_hit_entity,
        ..throwable::projectile_props()
    };
}

#[cfg(test)]
mod tests {
    use glam::DVec3;

    use steel_registry::item_stack::ItemStack;
    use steel_registry::{
        RegistryReference, init_vanilla_registry, vanilla_blocks, vanilla_chicken_variants,
    };
    use steel_utils::types::UpdateFlags;
    use steel_utils::{BlockPos, ChunkPos, Downcast as _, WorldAabb};

    use super::*;
    use crate::behavior::init_behaviors;
    use crate::entity::SharedEntity;
    use crate::test_support::{fresh_loaded_test_world, fresh_test_world, insert_ready_full_chunk};

    fn egg(world: &Arc<World>, pos: DVec3) -> Arc<ThrownEggEntity> {
        ThrownEggEntity::new(
            &vanilla_entities::EGG,
            next_entity_id(),
            pos,
            Arc::downgrade(world),
        )
    }

    fn chicks_near(world: &World, pos: DVec3) -> Vec<SharedEntity> {
        world
            .get_entities_in_aabb(&WorldAabb::of_size(pos, 1.0, 2.0, 1.0))
            .into_iter()
            .filter(|entity| entity.entity_type() == &vanilla_entities::CHICKEN)
            .collect()
    }

    #[test]
    fn hatched_chick_is_a_baby_with_the_egg_variant() {
        init_vanilla_registry();
        let world_fixture = fresh_test_world("thrown_egg_hatchling");
        let world = &world_fixture.world;
        let pos = DVec3::new(0.5, 80.0, 0.5);
        insert_ready_full_chunk(world, ChunkPos::from_entity_pos(pos));
        let egg = egg(world, pos);
        let mut stack = ItemStack::new(&vanilla_items::EGG);
        stack.set(
            CHICKEN_VARIANT,
            RegistryReference::new(&vanilla_chicken_variants::COLD),
        );
        egg.throwable_item().set_item(&stack);

        assert!(egg.hatch_chick(world));

        let chicks = chicks_near(world, pos);
        let chick = chicks
            .first()
            .and_then(|chick| chick.downcast_ref::<ChickenEntity>())
            .expect("hatched chick should be in the world");
        assert!(chick.animal().is_baby());
        assert_eq!(chick.variant().key, vanilla_chicken_variants::COLD.key);
    }

    #[test]
    fn chick_enclosed_in_a_block_does_not_hatch() {
        init_vanilla_registry();
        init_behaviors();
        let world_fixture = fresh_loaded_test_world("thrown_egg_enclosed");
        let world = &world_fixture.world;
        assert!(world.set_block(
            BlockPos::new(0, 80, 0),
            vanilla_blocks::STONE.default_state(),
            UpdateFlags::UPDATE_NONE,
        ));

        let inside = DVec3::new(0.5, 80.5, 0.5);
        assert!(!egg(world, inside).hatch_chick(world));
        assert!(chicks_near(world, inside).is_empty());

        let on_top = DVec3::new(0.5, 81.0, 0.5);
        assert!(egg(world, on_top).hatch_chick(world));
        assert!(!chicks_near(world, on_top).is_empty());
    }
}
