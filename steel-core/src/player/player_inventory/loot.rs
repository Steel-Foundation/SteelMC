use crate::{block_entity::SharedBlockEntity, player::Player};

impl Player {
    /// Generates the unopened loot of every container half with this player as
    /// its opener. Returns false when the menu must stay closed.
    pub(crate) fn unpack_container_loot(&self, owners: &[SharedBlockEntity]) -> bool {
        for owner in owners {
            let Some(randomizable) = owner.as_randomizable_container() else {
                continue;
            };
            if let Err(error) = randomizable.unpack_loot_table(Some(self)) {
                log::error!(
                    "Could not prepare container menu at {:?}: {error}",
                    owner.get_block_pos()
                );
                return false;
            }
        }
        true
    }
}
