//! Block entity registry for creating block entity instances.

use std::ops::Deref;
use std::sync::{Arc, OnceLock, Weak};

use simdnbt::borrow::BaseNbtCompound as BorrowedNbtCompound;
use simdnbt::owned::NbtCompound;

use steel_macros::register_block_entities;
use steel_registry::block_entity_type::BlockEntityTypeRef;
use steel_registry::{REGISTRY, RegistryEntry, RegistryExt};
use steel_utils::{BlockPos, BlockStateId};

use super::SharedBlockEntity;
#[cfg_attr(
    not(test),
    expect(
        clippy::wildcard_imports,
        reason = "the registry intentionally imports every block entity implementation"
    )
)]
use super::entities::*;
use crate::world::World;

/// Factory function type for creating block entities.
///
/// Takes the world, position and block state, returns a new block entity instance.
pub type BlockEntityFactory = fn(Weak<World>, BlockPos, BlockStateId) -> SharedBlockEntity;

/// Registry entry for a block entity type.
struct BlockEntityEntry {
    /// Factory function to create instances.
    factory: Option<BlockEntityFactory>,
}

/// Registry for block entity factories.
///
/// Maps `BlockEntityType` to factory functions that can create block entity instances.
/// This is used when loading block entities from disk or when blocks with entities
/// are placed.
pub struct BlockEntityRegistry {
    entries: Vec<BlockEntityEntry>,
}

impl BlockEntityRegistry {
    /// Creates a new empty registry with entries for all block entity types.
    #[must_use]
    pub fn new() -> Self {
        let count = REGISTRY.block_entity_types.len();
        let entries = (0..count)
            .map(|_| BlockEntityEntry { factory: None })
            .collect();

        Self { entries }
    }

    /// Registers a factory function for a block entity type.
    pub fn register(&mut self, block_entity_type: BlockEntityTypeRef, factory: BlockEntityFactory) {
        let id = block_entity_type.id();
        self.entries[id].factory = Some(factory);
    }

    /// Creates a new block entity instance.
    ///
    /// Returns `None` if no factory is registered for the given type.
    #[must_use]
    pub fn create(
        &self,
        block_entity_type: BlockEntityTypeRef,
        level: Weak<World>,
        pos: BlockPos,
        state: BlockStateId,
    ) -> Option<SharedBlockEntity> {
        let id = block_entity_type.id();
        self.entries.get(id)?.factory.map(|f| f(level, pos, state))
    }

    /// Creates a block entity, falling back to an NBT-preserving unimplemented entity.
    ///
    /// Use this for disk/worldgen paths where an unimplemented block entity type must still
    /// survive save/load. Gameplay paths that require concrete behavior should call
    /// [`Self::create`] and handle `None`.
    #[must_use]
    pub fn create_or_unimplemented(
        &self,
        block_entity_type: BlockEntityTypeRef,
        level: Weak<World>,
        pos: BlockPos,
        state: BlockStateId,
    ) -> SharedBlockEntity {
        let id = block_entity_type.id();
        if let Some(factory) = self.entries.get(id).and_then(|entry| entry.factory) {
            factory(level, pos, state)
        } else {
            Arc::new(UnimplementedBlockEntity::new(
                block_entity_type,
                level,
                pos,
                state,
            ))
        }
    }

    /// Creates and loads a block entity, falling back to an unimplemented entity.
    #[must_use]
    pub fn create_and_load_or_unimplemented(
        &self,
        block_entity_type: BlockEntityTypeRef,
        level: Weak<World>,
        pos: BlockPos,
        state: BlockStateId,
        nbt: &BorrowedNbtCompound<'_>,
    ) -> SharedBlockEntity {
        let entity = self.create_or_unimplemented(block_entity_type, level, pos, state);
        entity.load_with_components(nbt);
        entity
    }

    /// Creates and loads owned block entity NBT, falling back to an unimplemented entity.
    #[must_use]
    pub fn create_and_load_owned_or_unimplemented(
        &self,
        block_entity_type: BlockEntityTypeRef,
        level: Weak<World>,
        pos: BlockPos,
        state: BlockStateId,
        nbt: NbtCompound,
    ) -> SharedBlockEntity {
        let entity = self.create_or_unimplemented(block_entity_type, level, pos, state);
        if let Err(error) = entity.load_with_owned_components(&nbt) {
            log::warn!(
                "failed to reborrow owned NBT for block entity {}: {error}",
                block_entity_type.key()
            );
        }
        entity
    }

    /// Returns whether a factory is registered for the given type.
    #[must_use]
    pub fn has_factory(&self, block_entity_type: BlockEntityTypeRef) -> bool {
        let id = block_entity_type.id();
        self.entries.get(id).is_some_and(|e| e.factory.is_some())
    }
}

impl Default for BlockEntityRegistry {
    fn default() -> Self {
        Self::new()
    }
}

/// Wrapper for the global block entity registry that implements `Deref`.
pub struct BlockEntityRegistryLock(OnceLock<BlockEntityRegistry>);

impl Deref for BlockEntityRegistryLock {
    type Target = BlockEntityRegistry;

    fn deref(&self) -> &Self::Target {
        self.0.get().expect("Block entity registry not initialized")
    }
}

impl BlockEntityRegistryLock {
    /// Sets the registry. Returns `Err` if already initialized.
    pub fn set(&self, registry: BlockEntityRegistry) -> Result<(), BlockEntityRegistry> {
        self.0.set(registry)
    }

    fn get_or_init(&self, init: impl FnOnce() -> BlockEntityRegistry) -> &BlockEntityRegistry {
        self.0.get_or_init(init)
    }
}

/// Global block entity registry.
///
/// Access via deref: `BLOCK_ENTITIES.create(type, pos, state)`
pub static BLOCK_ENTITIES: BlockEntityRegistryLock = BlockEntityRegistryLock(OnceLock::new());

/// Initializes the global block entity registry.
///
/// This should be called after the main registry is frozen. Repeated calls are a no-op.
#[expect(
    clippy::too_many_lines,
    reason = "one flat registration per vanilla block entity type"
)]
pub fn init_block_entities() {
    BLOCK_ENTITIES.get_or_init(|| {
        let mut registry = BlockEntityRegistry::new();

        register_block_entities!(
            registry,
            SIGN => SignBlockEntity::new,
            HANGING_SIGN => SignBlockEntity::new_hanging,
            CHEST => ChestBlockEntity::new_chest,
            BARREL => BarrelBlockEntity::new,
            BREWING_STAND => BrewingStandBlockEntity::new,
            BEACON => BeaconBlockEntity::new,
            CONDUIT => ConduitBlockEntity::new,
            FURNACE => FurnaceBlockEntity::new,
            BLAST_FURNACE => BlastFurnaceBlockEntity::new,
            SMOKER => SmokerBlockEntity::new,
            CAMPFIRE => CampfireBlockEntity::new,
            CHISELED_BOOKSHELF => ChiseledBookShelfBlockEntity::new,
            JUKEBOX => JukeboxBlockEntity::new,
            DECORATED_POT => DecoratedPotBlockEntity::new,
            BEEHIVE => BeehiveBlockEntity::new,
            BELL => BellBlockEntity::new,
            COMPARATOR => ComparatorBlockEntity::new,
            DAYLIGHT_DETECTOR => DaylightDetectorBlockEntity::new,
            PISTON => PistonMovingBlockEntity::new,
            BRUSHABLE_BLOCK => BrushableBlockEntity::new,
            END_GATEWAY => EndGatewayBlockEntity::new,
            END_PORTAL => EndPortalBlockEntity::new,
            ENDER_CHEST => EnderChestBlockEntity::new,
            BANNER => BannerBlockEntity::from_state,
            ENCHANTING_TABLE => EnchantingTableBlockEntity::new,
            POTENT_SULFUR => PotentSulfurBlockEntity::new,
            SHULKER_BOX => ShulkerBoxBlockEntity::new,
            MOB_SPAWNER => SpawnerBlockEntity::new,
            SKULL => SkullBlockEntity::new,
            HOPPER => HopperBlockEntity::new,
            TRAPPED_CHEST => ChestBlockEntity::new_trapped,
        );

        registry
    });
}
