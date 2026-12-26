//! Beehive block entity implementation.

use std::sync::Weak;

use simdnbt::{
    FromNbtTag, ToNbtTag,
    borrow::{BaseNbtCompound, NbtCompound as NbtCompoundView},
    owned::NbtCompound,
};

use steel_registry::{
    data_components::{
        CustomData, DataComponentMap,
        components::{BeehiveOccupant, Bees, EntityData},
        vanilla_components::BEES,
    },
    vanilla_block_entity_types, vanilla_entities,
};
use steel_utils::{BlockPos, BlockStateId, DowncastType, DowncastTypeKey, locks::SyncMutex};

use crate::block_entity::{BlockEntity, BlockEntityBase, ImplicitComponentGetter};
use crate::world::World;

/// Maximum number of occupants in a vanilla beehive.
pub const BEEHIVE_MAX_OCCUPANTS: usize = 3;
/// Minimum occupation time for bees without nectar.
pub const BEEHIVE_MIN_OCCUPATION_TICKS_NECTARLESS: i32 = 600;

/// Beehive and bee nest block entity.
///
/// Currently stores and persists occupants for worldgen bee nests. Full vanilla
/// occupant ticking/release is blocked on bee entity support.
pub struct BeehiveBlockEntity {
    base: BlockEntityBase,
    stored: SyncMutex<Bees>,
}

// SAFETY: This key is owned by Steel and uniquely identifies `BeehiveBlockEntity`.
unsafe impl DowncastType for BeehiveBlockEntity {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:block_entity/beehive");
}

impl BeehiveBlockEntity {
    /// Creates a new beehive block entity.
    #[must_use]
    pub fn new(level: Weak<World>, pos: BlockPos, state: BlockStateId) -> Self {
        Self {
            base: BlockEntityBase::new(&vanilla_block_entity_types::BEEHIVE, level, pos, state),
            stored: SyncMutex::new(Bees::empty()),
        }
    }

    /// Stores a vanilla worldgen bee occupant.
    ///
    /// Mirrors `BeehiveBlockEntity.Occupant.create(ticksInHive)`.
    pub fn store_worldgen_bee(&self, ticks_in_hive: i32) {
        {
            let mut stored = self.stored.lock();
            if stored.bees().len() >= BEEHIVE_MAX_OCCUPANTS {
                return;
            }
            stored.push(BeehiveOccupant::new(
                EntityData::new(&vanilla_entities::BEE, CustomData::default()),
                ticks_in_hive,
                BEEHIVE_MIN_OCCUPATION_TICKS_NECTARLESS,
            ));
        }
        BlockEntity::set_changed(self);
    }

    /// Returns the number of stored occupants.
    #[must_use]
    pub fn occupant_count(&self) -> usize {
        self.stored.lock().bees().len()
    }

    /// Returns whether the hive currently stores no occupants.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.stored.lock().bees().is_empty()
    }
}

impl BlockEntity for BeehiveBlockEntity {
    fn base(&self) -> &BlockEntityBase {
        &self.base
    }

    fn load_additional(&self, nbt: &BaseNbtCompound<'_>) {
        let nbt: NbtCompoundView<'_, '_> = nbt.into();
        let bees = nbt
            .get("bees")
            .and_then(Bees::from_nbt_tag)
            .unwrap_or_default();
        *self.stored.lock() = bees;
    }

    fn save_additional(&self, nbt: &mut NbtCompound) {
        nbt.insert("bees", (&*self.stored.lock()).to_nbt_tag());
    }

    fn apply_implicit_components(&self, components: &mut ImplicitComponentGetter<'_>) {
        *self.stored.lock() = components.get_or_default(BEES, Bees::empty());
    }

    fn collect_implicit_components(&self, components: &mut DataComponentMap) {
        components.set(BEES, Some(self.stored.lock().clone()));
    }
}
