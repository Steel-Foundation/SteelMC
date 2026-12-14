//! Explosive fireball projectile entity (`LargeFireball`).

use std::sync::atomic::{AtomicI32, Ordering};

use glam::DVec3;
use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;

use steel_macros::entity_behavior;
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::vanilla_damage_types;
use steel_registry::vanilla_entity_data::FireballEntityData;
use steel_registry::vanilla_game_rules::MOB_GRIEFING;
use steel_utils::locks::SyncMutex;
use steel_utils::nbt::NbtValueInput as _;

use crate::enchantment_helper::{self, EnchantmentPostAttackContext};
use crate::entity::damage::DamageSource;
use crate::entity::prelude::*;
use crate::entity::projectile::fireball::{self, FireballItem};
use crate::entity::projectile::{self, ProjectileTable, hurting};
use crate::entity::{
    EntityBase, EntityProps, EntityTable, HurtingProjectileBase, ProjectileBase, ProjectileHit,
    ProjectileProps, RemovalReason, SharedEntity,
};
use crate::world::{ExplosionInteraction, ExplosionOptions};

const DEFAULT_EXPLOSION_POWER: i8 = 1;
const DIRECT_HIT_DAMAGE: f32 = 6.0;

/// An explosive fireball (e.g. fired by a ghast or summoned).
#[entity_behavior(class = "LargeFireball")]
#[derive(Entity)]
#[entity(save = Self::save_large_fireball, load = Self::load_large_fireball)]
pub struct LargeFireballEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    #[entity(component)]
    projectile: ProjectileBase,
    #[entity(component)]
    hurting_projectile: HurtingProjectileBase,
    #[entity(component)]
    fireball_item: FireballItem,
    explosion_power: AtomicI32,
    entity_data: SyncMutex<FireballEntityData>,
}

impl FromEntityBase for LargeFireballEntity {
    fn from_base(base: EntityBase, entity_type: EntityTypeRef) -> Self {
        Self {
            base,
            entity_type,
            projectile: ProjectileBase::new(),
            hurting_projectile: HurtingProjectileBase::default(),
            fireball_item: FireballItem,
            explosion_power: AtomicI32::new(i32::from(DEFAULT_EXPLOSION_POWER)),
            entity_data: SyncMutex::new(FireballEntityData::new()),
        }
    }
}

impl LargeFireballEntity {
    /// Returns this fireball's explosion power.
    #[must_use]
    pub fn explosion_power(&self) -> i32 {
        self.explosion_power.load(Ordering::Relaxed)
    }

    /// Sets this fireball's explosion power.
    pub fn set_explosion_power(&self, power: i32) {
        self.explosion_power.store(power, Ordering::Relaxed);
    }

    fn projectile_on_hit(&self, hit: &ProjectileHit) {
        projectile::on_hit(self, hit);
        if let Some(world) = self.level() {
            let grief = world.get_game_rule(&MOB_GRIEFING);
            let mut options = ExplosionOptions::new(
                self.position(),
                self.explosion_power() as f32,
                ExplosionInteraction::Mob,
            );
            options.source = self.shared();
            options.fire = grief;
            world.explode(options);
            self.set_removed(RemovalReason::Discarded);
        }
    }

    fn projectile_on_hit_entity(&self, target: &SharedEntity, location: DVec3) {
        projectile::on_hit_entity(self, target, location);
        let Some(world) = self.level() else {
            return;
        };
        let Some(fireball) = self.shared() else {
            return;
        };

        let source = match self.projectile().owner() {
            Some(owner) => DamageSource::environment(&vanilla_damage_types::FIREBALL)
                .with_direct_entity(fireball)
                .with_causing_entity(owner),
            None => DamageSource::direct(&vanilla_damage_types::UNATTRIBUTED_FIREBALL, fireball),
        };

        target.hurt(&world, &source, DIRECT_HIT_DAMAGE);
        let context = EnchantmentPostAttackContext::new(target, &source);
        enchantment_helper::do_post_attack_effects(&world, target.as_ref(), &context);
    }

    fn save_large_fireball(&self, nbt: &mut NbtCompound) {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "vanilla writes ExplosionPower with `(byte)this.explosionPower`"
        )]
        let power = self.explosion_power() as i8;
        nbt.insert("ExplosionPower", power);
    }

    fn load_large_fireball(&self, nbt: BorrowedNbtCompoundView<'_, '_>) {
        let power = nbt
            .byte_value("ExplosionPower")
            .unwrap_or(DEFAULT_EXPLOSION_POWER);
        self.set_explosion_power(i32::from(power));
    }
}

impl EntityTable for LargeFireballEntity {
    type Layer = FireballLayer;
    const ENTITY: EntityProps<Self> = fireball::entity_props();
}

impl ProjectileTable for LargeFireballEntity {
    const PROJECTILE: ProjectileProps<Self> = ProjectileProps {
        on_hit: Self::projectile_on_hit,
        on_hit_entity: Self::projectile_on_hit_entity,
        ..fireball::projectile_props()
    };
}

impl hurting::HurtingProjectile for LargeFireballEntity {}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use glam::DVec3;
    use simdnbt::owned::NbtCompound;

    use steel_registry::{init_vanilla_registry, vanilla_entities};
    use steel_utils::ChunkPos;

    use super::*;
    use crate::entity::entities::PigEntity;
    use crate::entity::next_entity_id;
    use crate::entity::projectile::EntityHitResult;
    use crate::test_support::{fresh_test_world, insert_ready_full_chunk, load_additional};

    #[test]
    fn hit_entity_deals_six_damage_explodes_and_discards() {
        init_vanilla_registry();
        let fixture = fresh_test_world("large_fireball_hit");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));

        let pig = PigEntity::new(
            &vanilla_entities::PIG,
            next_entity_id(),
            DVec3::new(8.0, 65.0, 8.0),
            Arc::downgrade(world),
        );
        let target: SharedEntity = Arc::<PigEntity>::clone(&pig);
        world
            .try_add_entity(Arc::clone(&target))
            .expect("target should attach");

        let fireball = LargeFireballEntity::new(
            &vanilla_entities::FIREBALL,
            next_entity_id(),
            DVec3::new(7.5, 65.5, 8.0),
            Arc::downgrade(world),
        );
        // Zero explosion power isolates the direct 6.0 fireball hit damage.
        fireball.set_explosion_power(0);
        world
            .try_add_entity(Arc::<LargeFireballEntity>::clone(&fireball))
            .expect("fireball should attach");

        let hit = ProjectileHit::Entity(EntityHitResult {
            entity: target,
            location: DVec3::new(8.0, 65.5, 8.0),
        });
        fireball.projectile().on_hit(&hit);

        assert_eq!(pig.living().health(), 4.0);
        assert!(fireball.is_removed());
    }

    #[test]
    fn explosion_power_persists_through_nbt() {
        init_vanilla_registry();
        let fixture = fresh_test_world("large_fireball_nbt");
        let fireball = LargeFireballEntity::new(
            &vanilla_entities::FIREBALL,
            next_entity_id(),
            DVec3::ZERO,
            Arc::downgrade(&fixture.world),
        );
        fireball.set_explosion_power(4);

        let mut saved = NbtCompound::new();
        fireball.save_additional(&mut saved);

        let loaded = LargeFireballEntity::new(
            &vanilla_entities::FIREBALL,
            next_entity_id(),
            DVec3::ZERO,
            Arc::downgrade(&fixture.world),
        );
        load_additional(&*loaded, &saved);

        assert_eq!(loaded.explosion_power(), 4);
    }
}
