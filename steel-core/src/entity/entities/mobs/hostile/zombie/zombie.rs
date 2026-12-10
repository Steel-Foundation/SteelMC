//! Zombie, the base zombie variant.

use super::{
    Arc, BlockPos, BlockStateId, BorrowedNbtCompoundView, ConversionTracker, DEFAULT_STEP_HEIGHT,
    DROWNED_CONVERSION_TIME, DVec3, DamageSource, DifficultyInstance, DoorBreakingState, Entity,
    EntityBase, EntityBaseLoad, EntityDimensions, EntityEventSource, EntityPose, EntitySpawnReason,
    EntitySyncedData, EntityTypeRef, IN_WATER_TIME, ItemStack, LivingEntity, LivingEntityBase,
    MappedMutexGuard, Mob, MobBase, Monster, MutexGuard, NbtCompound, PathfinderMob, Player,
    SharedEntity, SoundEventRef, SoundSource, SpawnGroupData, SyncMutex, Weak, World, XP_REWARD,
    Zombie, ZombieEntityData, baby_dimensions, register_zombie_goals, vanilla_attributes,
};

const BABY_EYE_HEIGHT: f32 = 0.775;
const BABY_DIMENSIONS: EntityDimensions = baby_dimensions(BABY_EYE_HEIGHT);

/// Zombie, the base zombie variant.
#[steel_macros::entity_behavior(class = "Zombie")]
pub struct ZombieEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    living_base: LivingEntityBase,
    mob_base: MobBase,
    entity_data: SyncMutex<ZombieEntityData>,
    door_breaking: SyncMutex<DoorBreakingState>,
    conversion_tracker: SyncMutex<ConversionTracker>,
}

impl_zombie_constructor!(ZombieEntity, ZombieEntityData, "steel:entity/zombie");

// TODO(villager_infection): convert a killed Villager into a Zombie Villager
// on Normal or Hard once that entity exists.
// TODO(reinforcements): spawn backup zombies on Hard once SpawnPlacements
// and the entity AABB helpers exist.

impl_zombie_state!(ZombieEntity, BABY_DIMENSIONS, {});
impl_zombie_entity!(ZombieEntity, {});
impl_zombie_living!(ZombieEntity, {});
impl_zombie_mob!(ZombieEntity, {});

impl Monster for ZombieEntity {}

impl PathfinderMob for ZombieEntity {}
