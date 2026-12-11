//! Runtime state shared by projectiles and their specializations.

mod arrow;
mod fireball_item;
mod hurting_projectile;
mod thrown_item;

use std::sync::Weak;

use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;
use simdnbt::{FromNbtTag as _, ToNbtTag as _};

use steel_registry::data_components::AdventureModePredicate;
use steel_utils::locks::SyncMutex;
use steel_utils::nbt::NbtValueInput as _;
use steel_utils::{DowncastType, DowncastTypeKey};

pub use self::arrow::ArrowBase;
pub(crate) use self::arrow::ArrowPickup;
pub(in crate::entity) use self::arrow::DEFAULT_BASE_DAMAGE;
pub use self::fireball_item::FireballItem;
pub use self::hurting_projectile::{HurtingProjectileBase, INITIAL_ACCELERATION_POWER};
pub use self::thrown_item::ThrownItem;
use super::Component;
use crate::entity::{Entity, EntityReference};

const CAN_BREAK_TAG: &str = "can_break";

pub(in crate::entity) struct ProjectileState {
    pub(in crate::entity) owner: Option<EntityReference>,
    pub(in crate::entity) left_owner: bool,
    pub(in crate::entity) left_owner_checked: bool,
    pub(in crate::entity) has_been_shot: bool,
    pub(in crate::entity) last_deflected_by: Option<Weak<dyn Entity>>,
    /// Blocks an adventure-restricted projectile may still break.
    pub(in crate::entity) can_break: Option<AdventureModePredicate>,
}

/// State of a vanilla `Projectile`: its owner and whether it has been shot
/// and has left its owner.
pub struct ProjectileBase {
    pub(in crate::entity) state: SyncMutex<ProjectileState>,
}

impl ProjectileBase {
    /// A projectile with no owner that has not been shot.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: SyncMutex::new(ProjectileState {
                owner: None,
                left_owner: false,
                left_owner_checked: false,
                has_been_shot: false,
                last_deflected_by: None,
                can_break: None,
            }),
        }
    }
}

impl Default for ProjectileBase {
    fn default() -> Self {
        Self::new()
    }
}

// SAFETY: This key is owned by Steel and uniquely identifies `ProjectileBase`.
unsafe impl DowncastType for ProjectileBase {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:entity_component/projectile");
}

impl Component for ProjectileBase {
    fn save(&self, _owner: &dyn Entity, nbt: &mut NbtCompound) {
        let state = self.state.lock();
        if let Some(owner) = &state.owner {
            owner.store(nbt, "Owner");
        }
        if state.left_owner {
            nbt.insert("LeftOwner", 1i8);
        }
        nbt.insert("HasBeenShot", i8::from(state.has_been_shot));
        if let Some(can_break) = &state.can_break {
            nbt.insert(CAN_BREAK_TAG, can_break.clone().to_nbt_tag());
        }
    }

    fn load(&self, _owner: &dyn Entity, nbt: BorrowedNbtCompoundView<'_, '_>) {
        let mut state = self.state.lock();
        state.owner = EntityReference::read(&nbt, "Owner");
        state.left_owner = nbt.byte_value("LeftOwner").is_some_and(|value| value != 0);
        state.has_been_shot = nbt
            .byte_value("HasBeenShot")
            .is_some_and(|value| value != 0);
        state.can_break = nbt
            .get(CAN_BREAK_TAG)
            .and_then(AdventureModePredicate::from_nbt_tag);
    }
}
