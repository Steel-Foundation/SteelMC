use smallvec::SmallVec;

use steel_registry::vanilla_menu_types;
use steel_utils::{Downcast as _, DowncastType, DowncastTypeKey};

use super::generic_9x_menu::menu_type_for_rows;
use crate::behavior::blocks::DOUBLE_CHEST_HALVES;
use crate::{
    block_entity::{
        SharedBlockEntity,
        entities::{CHEST_SLOTS, JukeboxBlockEntity},
    },
    inventory::{
        menu::{GRID_WIDTH, OpenedContainers},
        prelude::*,
    },
    player::player_inventory::PlayerInventory,
};

/// Builds single/double chests over their original independently locked inventories.
pub(crate) fn block_chest(
    inventory: Shared<PlayerInventory>,
    container_id: u8,
    owners: SmallVec<SharedBlockEntity, DOUBLE_CHEST_HALVES>,
    containers: SmallVec<ContainerRef, DOUBLE_CHEST_HALVES>,
    slots_per_container: usize,
) -> Menu {
    build_chest_menu(
        inventory,
        container_id,
        owners,
        containers,
        slots_per_container,
        None,
    )
}

/// Builds the playlist screen over the single chest above the jukebox.
pub(crate) fn jukebox_chest(
    inventory: Shared<PlayerInventory>,
    container_id: u8,
    owners: SmallVec<SharedBlockEntity, DOUBLE_CHEST_HALVES>,
    containers: SmallVec<ContainerRef, DOUBLE_CHEST_HALVES>,
    jukebox: SharedBlockEntity,
) -> Menu {
    build_chest_menu(
        inventory,
        container_id,
        owners,
        containers,
        CHEST_SLOTS,
        Some(jukebox),
    )
}

fn build_chest_menu(
    inventory: Shared<PlayerInventory>,
    container_id: u8,
    owners: SmallVec<SharedBlockEntity, DOUBLE_CHEST_HALVES>,
    containers: SmallVec<ContainerRef, DOUBLE_CHEST_HALVES>,
    slots_per_container: usize,
    jukebox: Option<SharedBlockEntity>,
) -> Menu {
    let playlist_position = jukebox
        .as_ref()
        .and_then(|entity| entity.downcast_ref::<JukeboxBlockEntity>())
        .map(JukeboxBlockEntity::playlist_menu_position);
    let menu_type = if playlist_position.is_some() {
        &vanilla_menu_types::JUKEBOX
    } else {
        menu_type_for_rows(containers.len() * slots_per_container / GRID_WIDTH)
    };

    let mut builder = MenuBuilder::new(menu_type, container_id);
    let jukebox_playlist = jukebox.zip(playlist_position.map(|initial| builder.data_slot(initial)));

    let mut sections = containers
        .iter()
        .map(|container| builder.section(container, slots_per_container));
    let Some(first) = sections.next() else {
        unreachable!("chest row count was already validated");
    };
    let chest = sections.fold(first, Section::join);
    let player = builder.player_inventory(&inventory);
    builder.route(chest, player.all(), FillDirection::Backward);
    builder.route(player.all(), chest, FillDirection::Forward);
    builder.build(BlockChestKind {
        owners,
        containers,
        jukebox_playlist,
        opened: false,
    })
}

struct BlockChestKind {
    owners: SmallVec<SharedBlockEntity, DOUBLE_CHEST_HALVES>,
    containers: SmallVec<ContainerRef, DOUBLE_CHEST_HALVES>,
    jukebox_playlist: Option<(SharedBlockEntity, DataSlot)>,
    opened: bool,
}

// SAFETY: This Steel-owned key uniquely identifies this concrete chest menu kind.
unsafe impl DowncastType for BlockChestKind {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:menu/block_chest");
}

impl MenuKind for BlockChestKind {
    fn opened_containers(&self) -> OpenedContainers {
        self.containers
            .iter()
            .map(ContainerRef::container_id)
            .collect()
    }

    fn still_valid(&self, _behavior: &MenuBehavior, player: &Player) -> bool {
        self.containers
            .iter()
            .all(|container| container.still_valid(player))
    }

    fn start_open(&mut self, player: &Player) {
        self.opened = true;
        for owner in &self.owners {
            owner.start_open(player);
        }
    }

    fn on_tick(
        &mut self,
        behavior: &mut MenuBehavior,
        _guard: &mut ContainerLockGuard,
        _player: &Player,
    ) {
        if let Some((entity, slot)) = &self.jukebox_playlist
            && let Some(jukebox) = entity.downcast_ref::<JukeboxBlockEntity>()
        {
            slot.set(behavior, jukebox.playlist_menu_position());
        }
    }

    fn removed(&mut self, _behavior: &mut MenuBehavior, player: &Player) {
        if !self.opened {
            return;
        }
        self.opened = false;
        for owner in &self.owners {
            owner.stop_open(player);
        }
    }
}
