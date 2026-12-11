//! Supporting block and survival timer shared by block-attached entities.

use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::{NbtCompound, NbtTag};

use steel_utils::locks::SyncMutex;
use steel_utils::{BlockPos, DowncastType, DowncastTypeKey};

use super::Component;
use crate::entity::Entity;

/// Ticks between two survival checks.
const CHECK_INTERVAL: u32 = 100;
/// A saved `block_pos` further than this from the entity is rejected.
const VALID_READ_DISTANCE: f64 = 16.0;

struct AttachmentState {
    ticks_since_last_check: u32,
    pos: BlockPos,
}

/// The block a vanilla `BlockAttachedEntity` hangs on.
pub struct BlockAttachment {
    state: SyncMutex<AttachmentState>,
}

impl BlockAttachment {
    /// Attached to `pos`.
    #[must_use]
    pub const fn new(pos: BlockPos) -> Self {
        Self {
            state: SyncMutex::new(AttachmentState {
                ticks_since_last_check: 0,
                pos,
            }),
        }
    }

    /// The block this entity is attached to (vanilla `getPos`).
    #[must_use]
    pub fn pos(&self) -> BlockPos {
        self.state.lock().pos
    }

    pub(in crate::entity) fn set_pos(&self, pos: BlockPos) {
        self.state.lock().pos = pos;
    }

    /// Advances the check timer, returning whether this tick checks survival.
    pub(in crate::entity) fn advance_check_timer(&self) -> bool {
        let mut state = self.state.lock();
        let due = state.ticks_since_last_check >= CHECK_INTERVAL;
        state.ticks_since_last_check = if due {
            0
        } else {
            state.ticks_since_last_check + 1
        };
        due
    }
}

// SAFETY: This key is owned by Steel and uniquely identifies `BlockAttachment`.
unsafe impl DowncastType for BlockAttachment {
    const TYPE_KEY: DowncastTypeKey =
        DowncastTypeKey::new("steel:entity_component/block_attachment");
}

impl Component for BlockAttachment {
    fn save(&self, _owner: &dyn Entity, nbt: &mut NbtCompound) {
        let pos = self.pos();
        nbt.insert(
            "block_pos",
            NbtTag::IntArray(vec![pos.x(), pos.y(), pos.z()]),
        );
    }

    fn load(&self, owner: &dyn Entity, nbt: BorrowedNbtCompoundView<'_, '_>) {
        let stored = nbt
            .int_array("block_pos")
            .filter(|pos| pos.len() == 3)
            .map(|pos| BlockPos::new(pos[0], pos[1], pos[2]));
        match stored {
            Some(pos) if pos.closer_than(owner.block_position(), VALID_READ_DISTANCE) => {
                self.set_pos(pos);
            }
            _ => log::error!("Block-attached entity at invalid position: {stored:?}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use steel_utils::BlockPos;

    use super::BlockAttachment;

    #[test]
    fn survival_is_checked_on_the_tick_after_the_interval() {
        let attachment = BlockAttachment::new(BlockPos::new(0, 0, 0));
        for _ in 0..100 {
            assert!(!attachment.advance_check_timer());
        }
        assert!(attachment.advance_check_timer());
        assert!(!attachment.advance_check_timer());
    }
}
