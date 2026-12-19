//! Enderman-specific goals.

mod freeze_when_looked_at;
mod leave_block;
mod take_block;

pub(super) use freeze_when_looked_at::EndermanFreezeWhenLookedAt;
pub(super) use leave_block::EndermanLeaveBlockGoal;
pub(super) use take_block::EndermanTakeBlockGoal;
