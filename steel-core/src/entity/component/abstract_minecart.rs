//! Runtime state and persistence shared by minecarts.

use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;

use steel_utils::locks::SyncMutex;
use steel_utils::nbt::NbtValueInput as _;
use steel_utils::{DowncastType, DowncastTypeKey};

use super::Component;
use crate::block_entity::block_state_nbt;
use crate::entity::Entity;
use crate::entity::entities::objects::vehicles::abstract_minecart::AbstractMinecart;

pub(in crate::entity) struct MinecartState {
    pub(in crate::entity) on_rails: bool,
    pub(in crate::entity) flipped: bool,
}

/// The vanilla `AbstractMinecart` fields without synced data: whether it is
/// on rails and whether its movement-facing rotation is flipped.
pub struct AbstractMinecartBase {
    pub(in crate::entity) state: SyncMutex<MinecartState>,
}

impl AbstractMinecartBase {
    /// A minecart off rails.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: SyncMutex::new(MinecartState {
                on_rails: false,
                flipped: false,
            }),
        }
    }
}

impl Default for AbstractMinecartBase {
    fn default() -> Self {
        Self::new()
    }
}

// SAFETY: This key is owned by Steel and uniquely identifies `AbstractMinecartBase`.
unsafe impl DowncastType for AbstractMinecartBase {
    const TYPE_KEY: DowncastTypeKey =
        DowncastTypeKey::new("steel:entity_component/abstract_minecart");
}

impl Component for AbstractMinecartBase {
    fn save(&self, owner: &dyn Entity, nbt: &mut NbtCompound) {
        let Some(minecart) = AbstractMinecart::of(owner) else {
            debug_assert!(
                false,
                "entity with AbstractMinecartBase component must implement AbstractMinecartTable"
            );
            return;
        };
        if let Some(display_state) = minecart.custom_display_block() {
            nbt.insert("DisplayState", block_state_nbt::save(display_state));
        }
        let display_offset = minecart.display_offset();
        if display_offset != minecart.default_display_offset() {
            nbt.insert("DisplayOffset", display_offset);
        }
        nbt.insert("FlippedRotation", i8::from(minecart.is_flipped()));
        nbt.insert("HasTicked", i8::from(owner.is_first_tick()));
    }

    fn load(&self, owner: &dyn Entity, nbt: BorrowedNbtCompoundView<'_, '_>) {
        let Some(minecart) = AbstractMinecart::of(owner) else {
            debug_assert!(
                false,
                "entity with AbstractMinecartBase component must implement AbstractMinecartTable"
            );
            return;
        };
        minecart.set_custom_display_block(nbt.get("DisplayState").and_then(block_state_nbt::load));
        minecart.set_display_offset(
            nbt.int_value("DisplayOffset")
                .unwrap_or_else(|| minecart.default_display_offset()),
        );
        minecart.set_flipped(
            nbt.byte_value("FlippedRotation")
                .is_some_and(|value| value != 0),
        );
        owner.set_first_tick(nbt.byte_value("HasTicked").is_some_and(|value| value != 0));
    }
}
