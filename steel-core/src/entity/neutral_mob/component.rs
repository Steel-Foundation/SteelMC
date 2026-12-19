//! Persistent anger state component shared by neutral mobs.

use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;

use steel_utils::locks::SyncMutex;
use steel_utils::nbt::NbtValueInput as _;
use steel_utils::{DowncastType, DowncastTypeKey};

use super::NO_ANGER_END_TIME;
use crate::entity::component::Component;
use crate::entity::prelude::*;
use crate::entity::{Entity, EntityReference, Living, Mob};

const LEGACY_ANGER_TIME_KEY: &str = "AngerTime";
const ANGER_END_TIME_KEY: &str = "anger_end_time";
const ANGRY_AT_KEY: &str = "angry_at";

/// Stored persistent-anger state for a neutral mob.
#[derive(Debug)]
pub struct NeutralMobBase {
    persistent_anger_end_time: SyncMutex<i64>,
    persistent_anger_target: SyncMutex<Option<EntityReference>>,
}

// SAFETY: The key is owned by Steel and uniquely identifies this component.
unsafe impl DowncastType for NeutralMobBase {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:entity_component/neutral_mob");
}

impl NeutralMobBase {
    /// Creates anger state for a newly spawned neutral mob.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            persistent_anger_end_time: SyncMutex::new(NO_ANGER_END_TIME),
            persistent_anger_target: SyncMutex::new(None),
        }
    }

    /// Returns the game time at which anger ends.
    #[must_use]
    pub(super) fn persistent_anger_end_time(&self) -> i64 {
        *self.persistent_anger_end_time.lock()
    }

    /// Sets the game time at which anger ends.
    pub(super) fn set_persistent_anger_end_time(&self, end_time: i64) {
        *self.persistent_anger_end_time.lock() = end_time;
    }

    /// Returns the entity this mob remains angry at.
    #[must_use]
    pub(super) fn persistent_anger_target(&self) -> Option<EntityReference> {
        self.persistent_anger_target.lock().clone()
    }

    /// Sets the entity this mob remains angry at.
    pub(super) fn set_persistent_anger_target(&self, target: Option<EntityReference>) {
        *self.persistent_anger_target.lock() = target;
    }
}

impl Default for NeutralMobBase {
    fn default() -> Self {
        Self::new()
    }
}

impl Component for NeutralMobBase {
    fn save(&self, _owner: &dyn Entity, nbt: &mut NbtCompound) {
        nbt.insert(ANGER_END_TIME_KEY, self.persistent_anger_end_time());
        if let Some(target) = self.persistent_anger_target() {
            target.store(nbt, ANGRY_AT_KEY);
        }
    }

    fn load(&self, owner: &dyn Entity, nbt: BorrowedNbtCompoundView<'_, '_>) {
        if let Some(end_time) = nbt.long_value(ANGER_END_TIME_KEY) {
            self.set_persistent_anger_end_time(end_time);
        } else if let Some(anger_time) = nbt.int_value(LEGACY_ANGER_TIME_KEY) {
            if let Some(world) = owner.level() {
                self.set_persistent_anger_end_time(world.game_time() + i64::from(anger_time));
            }
        } else {
            self.set_persistent_anger_end_time(NO_ANGER_END_TIME);
        }

        let target = EntityReference::read(&nbt, ANGRY_AT_KEY);
        if let (Some(world), Some(mob), Some(reference)) =
            (owner.level(), owner.cast::<Mob<'_>>(), target.as_ref())
        {
            let target_entity = reference
                .get_entity(world.as_ref())
                .filter(|entity| entity.is_type::<Living<'_>>());
            let _ = mob.set_target(target_entity.as_ref());
        }
        self.set_persistent_anger_target(target);
    }
}
