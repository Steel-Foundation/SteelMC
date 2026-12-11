//! Love state shared by animals.

use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::{NbtCompound, NbtTag};
use uuid::Uuid;

use steel_utils::locks::SyncMutex;
use steel_utils::nbt::NbtValueInput as _;
use steel_utils::{DowncastType, DowncastTypeKey, UuidExt as _};

use super::Component;
use crate::entity::Entity;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(in crate::entity) struct LoveState {
    pub(in crate::entity) in_love: i32,
    pub(in crate::entity) love_cause: Option<Uuid>,
}

/// Love state of a vanilla `Animal`.
pub struct Breeding {
    pub(in crate::entity) state: SyncMutex<LoveState>,
}

impl Breeding {
    /// Not in love.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: SyncMutex::new(LoveState {
                in_love: 0,
                love_cause: None,
            }),
        }
    }
}

// SAFETY: This key is owned by Steel and uniquely identifies `Breeding`.
unsafe impl DowncastType for Breeding {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:entity_component/breeding");
}

impl Component for Breeding {
    fn save(&self, _owner: &dyn Entity, nbt: &mut NbtCompound) {
        let state = *self.state.lock();
        nbt.insert("InLove", state.in_love);
        if let Some(love_cause) = state.love_cause {
            nbt.insert(
                "LoveCause",
                NbtTag::IntArray(love_cause.to_int_array().to_vec()),
            );
        }
    }

    fn load(&self, _owner: &dyn Entity, nbt: BorrowedNbtCompoundView<'_, '_>) {
        let mut state = self.state.lock();
        state.in_love = nbt.int_value("InLove").unwrap_or(0);
        if let Some(love_cause) = nbt.int_array("LoveCause")
            && let Some(uuid) = Uuid::from_int_array(&love_cause)
        {
            state.love_cause = Some(uuid);
        }
    }
}
