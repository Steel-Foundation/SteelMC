//! Age and growth state shared by ageable mobs.

use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;

use steel_utils::locks::SyncMutex;
use steel_utils::nbt::NbtValueInput as _;
use steel_utils::{DowncastType, DowncastTypeKey};

use super::Component;
use crate::entity::{Ageable, Entity};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(in crate::entity) struct AgeState {
    pub(in crate::entity) age: i32,
    pub(in crate::entity) forced_age: i32,
    pub(in crate::entity) forced_age_timer: i32,
    pub(in crate::entity) age_lock_particle_timer: i32,
}

/// Age state of a vanilla `AgeableMob`. The baby and age-locked flags are
/// synchronized data and live in the entity's generated synced data.
pub struct Age {
    pub(in crate::entity) state: SyncMutex<AgeState>,
}

impl Age {
    /// An adult with no forced growth.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: SyncMutex::new(AgeState {
                age: 0,
                forced_age: 0,
                forced_age_timer: 0,
                age_lock_particle_timer: 0,
            }),
        }
    }
}

// SAFETY: This key is owned by Steel and uniquely identifies `Age`.
unsafe impl DowncastType for Age {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:entity_component/age");
}

impl Component for Age {
    fn save(&self, owner: &dyn Entity, nbt: &mut NbtCompound) {
        let Some(ageable) = Ageable::of(owner) else {
            debug_assert!(
                false,
                "entity with Age component must implement AgeableTable"
            );
            return;
        };
        nbt.insert("Age", ageable.age());
        nbt.insert("ForcedAge", ageable.forced_age());
        nbt.insert("AgeLocked", i8::from(ageable.is_age_locked()));
    }

    fn load(&self, owner: &dyn Entity, nbt: BorrowedNbtCompoundView<'_, '_>) {
        let Some(ageable) = Ageable::of(owner) else {
            debug_assert!(
                false,
                "entity with Age component must implement AgeableTable"
            );
            return;
        };
        ageable.set_age(nbt.int_value("Age").unwrap_or(0));
        self.state.lock().forced_age = nbt.int_value("ForcedAge").unwrap_or(0);
        ageable.set_age_locked(nbt.byte_value("AgeLocked").is_some_and(|value| value != 0));
    }
}
