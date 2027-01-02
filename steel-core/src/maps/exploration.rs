//! Exploration maps whose structure is found after the loot that created them.
//!
//! Vanilla blocks the tick until the search ends. Steel hands out the map at once
//! and keeps the search in its saved data, so the map stays blank until then. The
//! item updates when the search finishes in its origin container, when viewed in a
//! menu, or the next time it is carried or framed. It is discarded if the search
//! finds no target.

use std::{
    borrow::Cow,
    io, slice,
    sync::{Arc, Weak},
};

use smallvec::SmallVec;
use text_components::{TextComponent, translation::TranslatedMessage};
use uuid::Uuid;

use steel_registry::{
    data_components::vanilla_components::{CUSTOM_NAME, ITEM_NAME, MAP_DECORATIONS, MAP_ID},
    item_stack::ItemStack,
    map_decoration_type::MapDecorationTypeRef,
    structure::StructureRef,
};
use steel_utils::{BlockPos, TICKS_PER_SECOND, locks::SyncMutex};
use steel_worldgen::structure::{StructureLocatePlan, start::ExplorationClaimId};

use super::{MAP_SIZE, MapItemSavedData, job::MapJob};
use crate::{
    inventory::lock::ContainerLockGuard,
    player::Player,
    server::jobs::{JobPoll, ServerJob, ServerJobContext},
    world::World,
};

const TARGET_MARKER_KEY: &str = "+";
// The translation key lets us remove the suffix without altering player-authored text.
const GENERATING_NAME_SUFFIX: TextComponent = TextComponent::translated(TranslatedMessage {
    key: Cow::Borrowed("steel.map.exploration.generating"),
    fallback: Some(Cow::Borrowed(" (Generating…)")),
    args: None,
});

/// Wait before the first retry of a failed search. Doubles with each further failure.
const INITIAL_RETRY_DELAY_TICKS: u32 = 5 * TICKS_PER_SECOND as u32;
const MAX_RETRY_DELAY_TICKS: u32 = 5 * 60 * TICKS_PER_SECOND as u32;
const INLINE_DESTINATION_CAPACITY: usize = 1;

pub(super) type ExplorationDestinations = SmallVec<[StructureRef; INLINE_DESTINATION_CAPACITY]>;

/// What an exploration map leads to, and where to look for it.
#[derive(Clone)]
pub struct ExplorationSearch {
    /// Structures the map may lead to.
    pub destinations: ExplorationDestinations,
    /// Position of the loot, where the search starts.
    pub origin: BlockPos,
    /// Search radius in structure placement steps, not blocks.
    pub radius: i32,
    /// Whether structures that another map already leads to are skipped.
    pub skip_known_structures: bool,
    /// Marker drawn at the structure.
    pub decoration: MapDecorationTypeRef,
}

/// The structure an exploration map leads to.
#[derive(Clone)]
pub(super) struct ExplorationTarget {
    pub pos: BlockPos,
    /// Position of the loot, whose container may still hold the map.
    pub origin: BlockPos,
    /// Marker drawn at the structure.
    pub decoration: MapDecorationTypeRef,
}

/// Progress of an exploration map's search.
#[derive(Clone)]
pub(super) enum Exploration {
    Searching(ExplorationSearch, Option<ExplorationClaimId>),
    /// The target is chosen, but the map around it is not drawn yet.
    ///
    /// persist the selected target so a resumed job can draw it directly
    Drawing(ExplorationTarget),
    Found {
        target: BlockPos,
        decoration: MapDecorationTypeRef,
    },
    NotFound,
}

impl Exploration {
    pub(super) fn searching(search: ExplorationSearch) -> Self {
        let claim = search
            .skip_known_structures
            .then(|| ExplorationClaimId(*Uuid::new_v4().as_bytes()));

        Self::Searching(search, claim)
    }
}

pub(crate) struct ExplorationFailureNotice;

impl ExplorationFailureNotice {
    #[expect(clippy::unused_self, reason = "Sending consumes the deferred notice")]
    pub(crate) fn send(self, player: &Player) {
        player.send_action_bar(TextComponent::const_plain(
            "No destination found for this exploration map.",
        ));
    }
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
        let Some(plan) = world.plan_map_structure_search(&search.destinations) else {
            return;
        };

        let mut data = Self::create_fresh(
            f64::from(search.origin.x()),
            f64::from(search.origin.z()),
            scale,
            true,
            true,
            world.key.clone(),
        );

        data.exploration = Some(Exploration::searching(search));

        let id = world.add_map_data(data);
        stack.set(MAP_ID, id);

        if let Some(data) = world.get_map_data(id) {
            Self::spawn_exploration(&data, world, INITIAL_RETRY_DELAY_TICKS, Some(plan));
        }
    }

    /// Schedules the remaining work of a map that is still waiting for its target or preview.
    pub(super) fn resume_exploration(data: &Arc<SyncMutex<Self>>, world: &Arc<World>) {
        Self::spawn_exploration(data, world, INITIAL_RETRY_DELAY_TICKS, None);
    }

    fn spawn_exploration(
        data: &Arc<SyncMutex<Self>>,
        world: &Arc<World>,
        retry_delay_ticks: u32,
        plan: Option<StructureLocatePlan>,
    ) {
        let exploration = match &data.lock().exploration {
            Some(exploration @ (Exploration::Searching(..) | Exploration::Drawing(_))) => {
                exploration.clone()
            }
            Some(Exploration::Found { .. } | Exploration::NotFound) | None => return,
        };
        let Some(jobs) = world.maps.read().jobs.read().upgrade() else {
            log::error!("Exploration map search has no server job scheduler");
            return;
        };
        let retry_jobs = Arc::downgrade(&jobs);
        let data = Arc::clone(data);
        let world = Arc::clone(world);
        jobs.spawn(MapJob::new(async move {
            match exploration {
                Exploration::Searching(search, claim) => {
                    let origin = search.origin;

                    if let Err(error) = search.run(&world, &data, claim, plan).await {
                        log::error!(
                            "Exploration map search from {origin:?} failed, retrying in {} seconds: {error}",
                            retry_delay_ticks / TICKS_PER_SECOND as u32
                        );
                        if let Some(jobs) = retry_jobs.upgrade() {
                            jobs.spawn(ExplorationRetry {
                                data,
                                world,
                                remaining_ticks: retry_delay_ticks,
                                delay_ticks: retry_delay_ticks,
                            });
                        }
                    }
                }
                Exploration::Drawing(target) => target.draw(&world, &data).await,
                Exploration::Found { .. } | Exploration::NotFound => {}
            }
            Ok(())
        }));
    }

    /// Whether the map has no known position yet, so nothing may be drawn on it.
    pub(super) const fn awaits_target(&self) -> bool {
        matches!(
            self.exploration,
            Some(Exploration::Searching(..) | Exploration::Drawing(_) | Exploration::NotFound)
        )
    }

    /// Brings a stack up to date and returns a failure notice for its viewer, if any.
    /// Send the notice after releasing the stack's container lock.
    pub(crate) fn refresh_exploration_stack(
        world: &World,
        stack: &mut ItemStack,
        viewer: Option<&Player>,
    ) -> (bool, Option<ExplorationFailureNotice>) {
        if stack.is_empty() {
            return (false, None);
        }
        let Some(id) = stack.get(MAP_ID).copied() else {
            return (false, None);
        };
        let Some(data) = world.get_map_data(id) else {
            return (false, None);
        };
        let mut data = data.lock();
        let notice = viewer.and_then(|viewer| data.track_exploration_viewer(viewer));
        (data.apply_exploration_result(stack), notice)
    }

    fn track_exploration_viewer(&mut self, player: &Player) -> Option<ExplorationFailureNotice> {
        let failed = match self.exploration {
            Some(Exploration::Searching(..) | Exploration::Drawing(_)) => false,
            Some(Exploration::NotFound) => true,
            Some(Exploration::Found { .. }) | None => return None,
        };
        let session = Arc::downgrade(&player.session);
        self.exploration_viewers
            .retain(|viewer| viewer.strong_count() > 0);
        if self
            .exploration_viewers
            .iter()
            .any(|viewer| viewer.ptr_eq(&session))
        {
            return None;
        }
        // Viewers registered before the result get the notice from the search job.
        self.exploration_viewers.push(session);
        failed.then_some(ExplorationFailureNotice)
    }

    fn finish_without_target(data: &SyncMutex<Self>) {
        let sessions = {
            let mut data = data.lock();
            data.set_exploration(Exploration::NotFound);
            data.exploration_viewers
                .iter()
                .filter_map(Weak::upgrade)
                .collect::<Vec<_>>()
        };
        for session in sessions {
            if let Some(player) = session.current_player() {
                ExplorationFailureNotice.send(&player);
            }
        }
    }

    /// Brings a stack of this map up to date with its search. Returns whether the
    /// stack changed.
    pub(crate) fn apply_exploration_result(&self, stack: &mut ItemStack) -> bool {
        if stack.is_empty() {
            return false;
        }
        match &self.exploration {
            Some(Exploration::Found { target, decoration }) => {
                let name_changed = Self::clear_generating_name(stack);
                let is_marked = stack.get(MAP_DECORATIONS).is_some_and(|decorations| {
                    decorations.decorations().get(TARGET_MARKER_KEY).is_some()
                });
                if is_marked {
                    return name_changed;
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
            Some(Exploration::Searching(..) | Exploration::Drawing(_)) => {
                Self::show_generating_name(stack)
            }
            None => false,
        }
    }

    fn show_generating_name(stack: &mut ItemStack) -> bool {
        let (component, name) = match stack.get(CUSTOM_NAME) {
            Some(name) => (CUSTOM_NAME, Some(name)),
            None => (ITEM_NAME, stack.get(ITEM_NAME)),
        };
        let Some(name) = name else {
            return false;
        };
        if name.children.last() == Some(&GENERATING_NAME_SUFFIX) {
            return false;
        }
        let mut name = name.clone();
        name.children.push(GENERATING_NAME_SUFFIX);
        stack.set(component, name);
        true
    }

    fn clear_generating_name(stack: &mut ItemStack) -> bool {
        let original = |name: &TextComponent| {
            if name.children.last() != Some(&GENERATING_NAME_SUFFIX) {
                return None;
            }
            let mut name = name.clone();
            name.children.pop();
            Some(name)
        };
        let item_name = stack.get(ITEM_NAME).and_then(original);
        let custom_name = stack.get(CUSTOM_NAME).and_then(original);
        let changed = item_name.is_some() || custom_name.is_some();
        if let Some(name) = item_name {
            stack.set(ITEM_NAME, name);
        }
        if let Some(name) = custom_name {
            stack.set(CUSTOM_NAME, name);
        }
        changed
    }

    fn finish_exploration(&mut self, preview: &Self, target: &ExplorationTarget) {
        self.center_x = preview.center_x;
        self.center_z = preview.center_z;

        for (index, &color) in preview.colors().iter().enumerate() {
            self.update_color((index % MAP_SIZE) as u8, (index / MAP_SIZE) as u8, color);
        }

        self.set_exploration(Exploration::Found {
            target: target.pos,
            decoration: target.decoration,
        });
        self.exploration_viewers = Vec::new();
    }

    fn set_exploration(&mut self, exploration: Exploration) {
        if matches!(exploration, Exploration::NotFound) {
            self.colors = None;
        }

        self.exploration = Some(exploration);
        self.mark_dirty();
    }

    /// Updates copies of the map that are still in the container it was generated in.
    fn refresh_origin_container(data: &Arc<SyncMutex<Self>>, origin: BlockPos, world: &World) {
        let Some(entity) = world.get_block_entity(origin) else {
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

/// Restarts a failed search after a delay.
///
/// Shutdown may drop it, because the map keeps its search and resumes it with the server.
struct ExplorationRetry {
    data: Arc<SyncMutex<MapItemSavedData>>,
    world: Arc<World>,
    remaining_ticks: u32,
    delay_ticks: u32,
}

impl ServerJob for ExplorationRetry {
    fn poll(&mut self, _: &mut ServerJobContext) -> JobPoll {
        if self.remaining_ticks > 0 {
            self.remaining_ticks -= 1;
            return JobPoll::Pending;
        }

        let next_delay = (self.delay_ticks * 2).min(MAX_RETRY_DELAY_TICKS);
        MapItemSavedData::spawn_exploration(&self.data, &self.world, next_delay, None);

        JobPoll::Finished
    }
}

impl ExplorationSearch {
    /// Finds the target and draws the map. On an error the map keeps its search, so it can be
    /// retried.
    async fn run(
        self,
        world: &Arc<World>,
        data: &Arc<SyncMutex<MapItemSavedData>>,
        claim: Option<ExplorationClaimId>,
        plan: Option<StructureLocatePlan>,
    ) -> io::Result<()> {
        if self.skip_known_structures {
            world
                .claim_map_structure_at(&self.destinations, self.origin)
                .await?;
        }

        let target = world
            .search_map_structures(
                plan.or_else(|| world.plan_map_structure_search(&self.destinations)),
                self.origin,
                self.radius,
                self.skip_known_structures,
                claim,
            )
            .await?;

        let Some(target) = target else {
            MapItemSavedData::finish_without_target(data);
            MapItemSavedData::refresh_origin_container(data, self.origin, world);
            return Ok(());
        };
        let target = ExplorationTarget {
            pos: target,
            origin: self.origin,
            decoration: self.decoration,
        };
        data.lock()
            .set_exploration(Exploration::Drawing(target.clone()));
        target.draw(world, data).await;
        Ok(())
    }
}

impl ExplorationTarget {
    /// Draws the map around the target and completes the search.
    async fn draw(self, world: &Arc<World>, data: &Arc<SyncMutex<MapItemSavedData>>) {
        // Drawn on a separate map so that a save never sees a half-finished one.
        let scale = data.lock().scale;
        let preview = Arc::new(SyncMutex::new(MapItemSavedData::create_fresh(
            f64::from(self.pos.x()),
            f64::from(self.pos.z()),
            scale,
            true,
            true,
            world.key.clone(),
        )));
        // The structure may already be claimed, so a missing preview must not lose the target.
        if let Err(error) = MapItemSavedData::render_biome_preview(&preview, world).await {
            log::error!("Failed to draw the preview of an exploration map: {error}");
        }
        data.lock().finish_exploration(&preview.lock(), &self);
        MapItemSavedData::refresh_origin_container(data, self.origin, world);
    }
}
