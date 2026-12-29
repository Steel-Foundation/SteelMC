//! Exploration maps whose structure is found after the loot that created them.
//!
//! Vanilla blocks the tick until the search ends. Steel hands out the map at once
//! and keeps the search in its saved data, so the map stays blank until then. The
//! item updates when the search finishes in its origin container, when viewed in a
//! menu, or the next time it is carried or framed, and is discarded when no target
//! was found.

use std::{io, slice, sync::Arc};

use steel_registry::{
    data_components::vanilla_components::{MAP_DECORATIONS, MAP_ID},
    item_stack::ItemStack,
    map_decoration_type::MapDecorationTypeRef,
    structure::StructureRef,
};
use steel_utils::{BlockPos, locks::SyncMutex};

use super::{MAP_SIZE, MapItemSavedData, job::MapJob};
use crate::{inventory::lock::ContainerLockGuard, world::World};

const TARGET_MARKER_KEY: &str = "+";

/// What an exploration map leads to, and where to look for it.
#[derive(Clone)]
pub struct ExplorationSearch {
    /// Structures the map may lead to.
    pub destinations: Vec<StructureRef>,
    /// Position of the loot, where the search starts.
    pub origin: BlockPos,
    /// Search radius in structure placement steps, not blocks.
    pub radius: i32,
    /// Whether structures that another map already leads to are skipped.
    pub skip_known_structures: bool,
    /// Marker drawn at the structure.
    pub decoration: MapDecorationTypeRef,
}

/// Progress of an exploration map's search.
pub(super) enum Exploration {
    Searching(ExplorationSearch),
    Found {
        target: BlockPos,
        decoration: MapDecorationTypeRef,
    },
    NotFound,
}

impl MapItemSavedData {
    /// Turns the stack into a blank map and searches for its structure in the
    /// background. Leaves the stack unchanged when the world cannot generate any
    /// of the destinations.
    pub(crate) fn start_exploration(
        world: &Arc<World>,
        stack: &mut ItemStack,
        scale: i8,
        search: ExplorationSearch,
    ) {
        if !world.can_locate_map_structures(&search.destinations) {
            return;
        }
        let mut data = Self::create_fresh(
            f64::from(search.origin.x()),
            f64::from(search.origin.z()),
            scale,
            true,
            true,
            world.key.clone(),
        );
        data.exploration = Some(Exploration::Searching(search));
        let id = world.add_map_data(data);
        stack.set(MAP_ID, id);
        if let Some(data) = world.get_map_data(id) {
            Self::resume_exploration(&data, world);
        }
    }

    /// Schedules the search of a map that is still waiting for one.
    pub(super) fn resume_exploration(data: &Arc<SyncMutex<Self>>, world: &Arc<World>) {
        let search = match &data.lock().exploration {
            Some(Exploration::Searching(search)) => search.clone(),
            _ => return,
        };
        let Some(jobs) = world.maps.read().jobs.read().upgrade() else {
            log::error!("Exploration map search has no server job scheduler");
            return;
        };
        let data = Arc::clone(data);
        let world = Arc::clone(world);
        jobs.spawn(MapJob::new(async move { search.run(&world, &data).await }));
    }

    /// Whether the map has no known position yet, so nothing may be drawn on it.
    pub(super) const fn awaits_target(&self) -> bool {
        matches!(
            self.exploration,
            Some(Exploration::Searching(_) | Exploration::NotFound)
        )
    }

    /// Brings a stack up to date if it refers to a completed exploration map.
    /// Returns whether the stack changed.
    pub(crate) fn refresh_exploration_stack(world: &World, stack: &mut ItemStack) -> bool {
        let Some(id) = stack.get(MAP_ID).copied() else {
            return false;
        };
        let Some(data) = world.get_map_data(id) else {
            return false;
        };
        data.lock().apply_exploration_result(stack)
    }

    /// Brings a stack of this map up to date with its search. Returns whether the
    /// stack changed.
    pub(crate) fn apply_exploration_result(&self, stack: &mut ItemStack) -> bool {
        match &self.exploration {
            Some(Exploration::Found { target, decoration }) => {
                let is_marked = stack.get(MAP_DECORATIONS).is_some_and(|decorations| {
                    decorations.decorations().get(TARGET_MARKER_KEY).is_some()
                });
                if is_marked {
                    return false;
                }
                Self::add_target_decoration(
                    stack,
                    *target,
                    TARGET_MARKER_KEY.to_owned(),
                    decoration,
                );
                true
            }
            Some(Exploration::NotFound) => {
                *stack = ItemStack::empty();
                true
            }
            Some(Exploration::Searching(_)) | None => false,
        }
    }

    fn finish_exploration(&mut self, target: BlockPos, preview: &Self, search: &ExplorationSearch) {
        self.center_x = preview.center_x;
        self.center_z = preview.center_z;
        for (index, &color) in preview.colors.iter().enumerate() {
            self.update_color((index % MAP_SIZE) as u8, (index / MAP_SIZE) as u8, color);
        }
        self.exploration = Some(Exploration::Found {
            target,
            decoration: search.decoration,
        });
        self.mark_dirty();
    }
}

impl ExplorationSearch {
    /// Finds the target and draws the map. On an error the map keeps its search, which starts
    /// again with the server.
    async fn run(
        self,
        world: &Arc<World>,
        data: &Arc<SyncMutex<MapItemSavedData>>,
    ) -> io::Result<()> {
        if self.skip_known_structures {
            world
                .claim_map_structure_at(&self.destinations, self.origin)
                .await?;
        }
        let target = world
            .find_nearest_map_structure(
                &self.destinations,
                self.origin,
                self.radius,
                self.skip_known_structures,
            )
            .await?;
        let Some(target) = target else {
            {
                let mut data = data.lock();
                data.exploration = Some(Exploration::NotFound);
                data.mark_dirty();
            }
            self.refresh_origin_container(world, data);
            return Ok(());
        };
        // Drawn on a separate map so that a save never sees a half-finished one.
        let scale = data.lock().scale;
        let preview = Arc::new(SyncMutex::new(MapItemSavedData::create_fresh(
            f64::from(target.x()),
            f64::from(target.z()),
            scale,
            true,
            true,
            world.key.clone(),
        )));
        // The structure is already claimed, so a missing preview must not lose the target.
        if let Err(error) = MapItemSavedData::render_biome_preview(&preview, world).await {
            log::error!("Failed to draw the preview of an exploration map: {error}");
        }
        data.lock()
            .finish_exploration(target, &preview.lock(), &self);
        self.refresh_origin_container(world, data);
        Ok(())
    }

    fn refresh_origin_container(&self, world: &World, data: &Arc<SyncMutex<MapItemSavedData>>) {
        let Some(entity) = world.get_block_entity(self.origin) else {
            return;
        };
        if entity
            .as_randomizable_container()
            .is_some_and(|container| container.loot_table().is_some())
        {
            return;
        }
        let Some(container_ref) = entity.container_ref() else {
            return;
        };
        let Ok(mut guard) = ContainerLockGuard::lock_all(slice::from_ref(&container_ref)) else {
            return;
        };
        let container_id = container_ref.container_id();
        let Some(container) = guard.get_mut(container_id) else {
            return;
        };
        let mut changed = false;
        for item in container.items_mut() {
            if let Some(id) = item.get(MAP_ID).copied()
                && world
                    .get_map_data(id)
                    .is_some_and(|candidate| Arc::ptr_eq(&candidate, data))
                && data.lock().apply_exploration_result(item)
            {
                changed = true;
            }
        }
        if changed {
            guard.set_changed(container_id);
        }
    }
}
