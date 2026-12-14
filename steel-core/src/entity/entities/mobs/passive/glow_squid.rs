//! Vanilla `GlowSquid`.

use std::sync::Arc;

use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;

use steel_macros::entity_behavior;
use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::entity_data::ParticleData;
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::sound_event::SoundEventRef;
use steel_registry::vanilla_entity_data::GlowSquidEntityData;
use steel_registry::{sound_events, vanilla_blocks, vanilla_entities, vanilla_particle_types};
use steel_utils::locks::SyncMutex;
use steel_utils::nbt::NbtValueInput as _;

use super::squid::{self, Squid, SquidSwimming};
use crate::entity::ageable::{Age, AgeableProps, AgeableTable};
use crate::entity::damage::DamageSource;
use crate::entity::prelude::*;
use crate::entity::{
    EntityBase, EntityProps, EntityTable, LivingEntityBase, LivingProps, LivingTable, MobBase,
    MobProps, MobTable, SharedEntity, SpawnRule, next_entity_id,
};
use crate::physics::MoveResult;
use crate::world::World;

const DEFAULT_DARK_TICKS_REMAINING: i32 = 0;
const HURT_DARK_TICKS: i32 = 100;
/// Maximum Y below sea level where glow squids can naturally spawn.
const SPAWN_BELOW_SEA_LEVEL: i32 = 33;

/// A glow squid: a luminescent subterranean squid.
#[entity_behavior(class = "GlowSquid", spawn_rule)]
#[derive(Entity)]
#[entity(save = Self::save_glow_squid, load = Self::load_glow_squid)]
pub struct GlowSquidEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    #[entity(component)]
    living_base: LivingEntityBase,
    #[entity(component)]
    mob_base: MobBase,
    #[entity(component)]
    age: Age,
    #[entity(component)]
    swimming: SquidSwimming,
    entity_data: SyncMutex<GlowSquidEntityData>,
}

impl FromEntityBase for GlowSquidEntity {
    fn from_base(base: EntityBase, entity_type: EntityTypeRef) -> Self {
        let mut entity_data = GlowSquidEntityData::new();
        let living_base = LivingEntityBase::new(entity_type, &mut entity_data);
        Self {
            base,
            entity_type,
            living_base,
            mob_base: MobBase::new(squid::construct),
            age: Age::new(),
            swimming: SquidSwimming::new(),
            entity_data: SyncMutex::new(entity_data),
        }
    }
}

impl Squid for GlowSquidEntity {
    fn ink_particle(&self) -> ParticleData {
        ParticleData::simple(&vanilla_particle_types::GLOW_SQUID_INK)
    }

    fn squirt_sound(&self) -> SoundEventRef {
        &sound_events::ENTITY_GLOW_SQUID_SQUIRT
    }
}

impl GlowSquidEntity {
    /// Vanilla `GlowSquid.checkGlowSquidSpawnRules`.
    pub(crate) const SPAWN_RULE: SpawnRule = |_, level, _, pos, _| {
        pos.y() <= level.sea_level() - SPAWN_BELOW_SEA_LEVEL
            && level.raw_brightness(pos, 0) == 0
            && level.get_block_state(pos).get_block() == &vanilla_blocks::WATER
    };

    /// Returns the remaining ticks the glow squid stays dark after being hurt.
    #[must_use]
    pub fn dark_ticks_remaining(&self) -> i32 {
        *self.entity_data.lock().dark_ticks_remaining.get()
    }

    fn set_dark_ticks(&self, ticks: i32) {
        self.entity_data.lock().dark_ticks_remaining.set(ticks);
    }

    fn entity_hurt(&self, world: &World, source: &DamageSource, amount: f32) -> bool {
        let hurt = squid::hurt(self, world, source, amount);
        if hurt {
            self.set_dark_ticks(HURT_DARK_TICKS);
        }
        hurt
    }

    fn living_ai_step(&self) -> Option<MoveResult> {
        let movement = squid::ai_step(self);
        let dark_ticks = self.dark_ticks_remaining();
        if dark_ticks > 0 {
            self.set_dark_ticks(dark_ticks - 1);
        }
        // VANILLA CLIENT-LOCAL: `ParticleTypes.GLOW` is emitted on clients.
        movement
    }

    fn save_glow_squid(&self, nbt: &mut NbtCompound) {
        nbt.insert("DarkTicksRemaining", self.dark_ticks_remaining());
    }

    fn load_glow_squid(&self, nbt: BorrowedNbtCompoundView<'_, '_>) {
        let dark_ticks = nbt
            .int_value("DarkTicksRemaining")
            .unwrap_or(DEFAULT_DARK_TICKS_REMAINING);
        self.set_dark_ticks(dark_ticks);
    }
}

impl EntityTable for GlowSquidEntity {
    type Layer = SquidLayer;
    const ENTITY: EntityProps<Self> = EntityProps {
        hurt: Self::entity_hurt,
        ..squid::entity_props()
    };
}

impl AgeableTable for GlowSquidEntity {
    const AGEABLE: AgeableProps<Self> = AgeableProps {
        breed_offspring: |parent, world, _| {
            let child: SharedEntity = GlowSquidEntity::new(
                &vanilla_entities::GLOW_SQUID,
                next_entity_id(),
                parent.position(),
                Arc::downgrade(world),
            );
            Some(child)
        },
        ..squid::ageable_props()
    };
}

impl MobTable for GlowSquidEntity {
    const MOB: MobProps<Self> = MobProps {
        ambient_sound: |_| Some(&sound_events::ENTITY_GLOW_SQUID_AMBIENT),
        ..squid::mob_props()
    };
}

impl LivingTable for GlowSquidEntity {
    const LIVING: LivingProps<Self> = LivingProps {
        hurt_sound: |_, _| Some(&sound_events::ENTITY_GLOW_SQUID_HURT),
        death_sound: |_| Some(&sound_events::ENTITY_GLOW_SQUID_DEATH),
        ai_step: Self::living_ai_step,
        ..squid::living_props()
    };
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use glam::DVec3;

    use steel_registry::{init_vanilla_registry, vanilla_damage_types, vanilla_entities};
    use steel_utils::ChunkPos;

    use super::*;
    use crate::entity::entities::PigEntity;
    use crate::test_support::{fresh_test_world, insert_ready_full_chunk};

    #[test]
    fn being_hurt_by_mob_sets_dark_ticks_and_ai_step_counts_down() {
        init_vanilla_registry();
        let fixture = fresh_test_world("glow_squid_dark_ticks");
        let world = &fixture.world;
        insert_ready_full_chunk(world, ChunkPos::new(0, 0));

        let attacker: SharedEntity = PigEntity::new(
            &vanilla_entities::PIG,
            next_entity_id(),
            DVec3::new(8.0, 65.0, 8.0),
            Arc::downgrade(world),
        );
        let glow_squid = GlowSquidEntity::new(
            &vanilla_entities::GLOW_SQUID,
            next_entity_id(),
            DVec3::new(8.0, 65.0, 8.0),
            Arc::downgrade(world),
        );
        let source = DamageSource::direct(&vanilla_damage_types::MOB_ATTACK, attacker);

        assert!(glow_squid.hurt(world, &source, 1.0));
        assert_eq!(glow_squid.dark_ticks_remaining(), HURT_DARK_TICKS);

        glow_squid.living_ai_step();
        assert_eq!(glow_squid.dark_ticks_remaining(), HURT_DARK_TICKS - 1);
    }
}
