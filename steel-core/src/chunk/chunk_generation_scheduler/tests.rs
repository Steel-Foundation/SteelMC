use std::{
    io,
    sync::{Arc, Weak, mpsc},
    thread,
    time::Duration,
};

use steel_registry::init_vanilla_registry;
use steel_utils::ChunkPos;

use super::{ChunkGenerationScheduler, DispatchedJob, FinishedJob, ReadyStep};
use crate::chunk::{
    Chunk,
    chunk_holder::ChunkHolder,
    chunk_holder_cache::ChunkHolderCache,
    chunk_pyramid::GENERATION_PYRAMID,
    chunk_request::{ChunkRequestState, ChunkTicketKind},
    chunk_ticket_manager::ChunkTicketLevel,
    light::LightWorkWindowGate,
    section::{ChunkSection, Sections},
    status::ChunkStatus,
};
use crate::test_support::fresh_test_world;

impl DispatchedJob {
    pub(crate) fn pos(&self) -> ChunkPos {
        self.claim.holder().get_pos()
    }

    pub(crate) const fn status(&self) -> ChunkStatus {
        self.status
    }

    fn finish_with(self, result: Result<(), Arc<io::Error>>) -> FinishedJob {
        FinishedJob {
            claim: self.claim,
            result,
        }
    }
}

impl ChunkGenerationScheduler {
    pub(crate) fn pop_job(&self, light_gate: &Arc<LightWorkWindowGate>) -> Option<DispatchedJob> {
        self.state.lock().pop_next_job(light_gate)
    }

    pub(crate) fn build_cache(
        &self,
        pos: ChunkPos,
        status: ChunkStatus,
        holder: &ChunkHolder,
    ) -> Option<Arc<ChunkHolderCache>> {
        self.state
            .lock()
            .tiles()
            .build_step_cache(pos, status, holder)
    }

    pub(crate) fn tile_count(&self) -> usize {
        self.state.lock().tiles().len()
    }
}

fn test_gate() -> Arc<LightWorkWindowGate> {
    Arc::new(LightWorkWindowGate::new(|| {}))
}

fn test_holder(pos: ChunkPos) -> Arc<ChunkHolder> {
    Arc::new(ChunkHolder::new(
        pos,
        ChunkTicketLevel::FULL_CHUNK,
        None,
        0,
        16,
    ))
}

fn holder_at_status(pos: ChunkPos, status: ChunkStatus) -> Arc<ChunkHolder> {
    init_vanilla_registry();
    let holder = test_holder(pos);
    let sections = Sections::from_owned(vec![ChunkSection::new_empty()].into_boxed_slice());
    holder.insert_chunk(Chunk::new(sections, pos, 0, 16, Weak::new()), status);
    holder
}

#[test]
fn ready_step_prefers_simulation_then_deeper_status_then_load_level() {
    let pos = ChunkPos::new(0, 0);
    let simulated_empty = ReadyStep::new(
        pos,
        ChunkStatus::Empty,
        Some(ChunkTicketLevel::for_full_chunk_radius(1)),
        Some(ChunkTicketLevel::for_full_chunk_radius(1)),
    );
    let non_sim_full = ReadyStep::new(
        pos,
        ChunkStatus::Full,
        Some(ChunkTicketLevel::for_full_chunk_radius(8)),
        None,
    );
    assert!(simulated_empty < non_sim_full);

    // Deeper halo status must preempt shallower target work to prevent priority inversion.
    let halo_biomes = ReadyStep::new(pos, ChunkStatus::Biomes, Some(ChunkTicketLevel::MAX), None);
    let target_empty = ReadyStep::new(
        pos,
        ChunkStatus::Empty,
        Some(ChunkTicketLevel::FULL_CHUNK),
        None,
    );
    assert!(halo_biomes < target_empty);

    let stronger_load = ReadyStep::new(
        pos,
        ChunkStatus::Terrain,
        Some(ChunkTicketLevel::for_full_chunk_radius(4)),
        None,
    );
    let weaker_load = ReadyStep::new(
        pos,
        ChunkStatus::Terrain,
        Some(ChunkTicketLevel::for_full_chunk_radius(1)),
        None,
    );
    assert!(stronger_load < weaker_load);
}

/// Steps that skip far neighbors holding no referenced structure must still get the ones they
/// read other data from.
#[test]
fn step_caches_cover_the_neighbors_of_chunks_without_structure_references() {
    init_vanilla_registry();
    let scheduler = ChunkGenerationScheduler::new();
    let center = ChunkPos::new(0, 0);
    let radius = GENERATION_PYRAMID
        .get_step_to(ChunkStatus::Features)
        .direct_dependencies
        .get_radius() as i32;
    let mut center_holder = None;
    for x in -radius..=radius {
        for z in -radius..=radius {
            let pos = ChunkPos::new(x, z);
            let holder = holder_at_status(pos, ChunkStatus::Spawn);
            scheduler.register_or_update_chunk(pos, &holder, ChunkStatus::Full);
            if pos == center {
                center_holder = Some(holder);
            }
        }
    }
    let center_holder = center_holder.expect("the square contains its center");

    let mut status = Some(ChunkStatus::Empty);
    while let Some(current) = status {
        let cache = scheduler
            .build_cache(center, current, &center_holder)
            .expect("every neighbor is registered");
        let dependencies = &GENERATION_PYRAMID.get_step_to(current).direct_dependencies;
        for distance in 1..=dependencies.get_radius() {
            if dependencies
                .get(distance)
                .is_some_and(|required| required > ChunkStatus::StructureStarts)
            {
                assert!(
                    cache.try_get(distance as i32, 0).is_some(),
                    "{current:?} cannot access its neighbor at distance {distance}"
                );
            }
        }
        status = current.next();
    }
}

#[test]
fn full_generation_request_drives_all_stages_and_reclaims_tiles_on_unload() {
    let fixture = fresh_test_world("dag_full_generation_roundtrip");
    let world = &fixture.world;
    let map = &world.chunk_map;

    let mut request = map.request_square(
        ChunkPos::new(0, 0),
        2,
        ChunkStatus::Full,
        ChunkTicketKind::Pregen,
    );

    let mut ready = false;
    for _ in 0..10_000 {
        map.advance_scheduling();
        if request
            .poll_incrementally()
            .expect("full generation must not fail with load error")
            == ChunkRequestState::Ready
        {
            ready = true;
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }
    assert!(ready, "5x5 Full square must complete via the DAG scheduler");
    assert!(map.generation_scheduler.tile_count() > 0);

    request.cancel();
    map.advance_scheduling();
    assert_eq!(
        map.generation_scheduler.tile_count(),
        0,
        "unloading all requested chunks must reclaim every RegionTile"
    );

    map.stop_generation_scheduler();
    map.task_tracker.close();
    map.chunk_runtime.block_on(map.task_tracker.wait());
}

/// The generation pool also serves other worlds and one-off scans, so a map with queued work
/// must not keep its threads until that work runs out.
#[test]
fn busy_workers_hand_their_thread_to_other_pool_users() {
    let fixture = fresh_test_world("dag_worker_slice");
    let map = &fixture.world.chunk_map;

    // Park every thread so the workers and the probe queue in a known order.
    let (parked_sender, parked) = mpsc::channel();
    let mut worker_blocks = Vec::new();
    for _ in 0..map.generation_pool.current_num_threads() {
        let (release, unblocked) = mpsc::channel::<()>();
        let parked_sender = parked_sender.clone();
        map.generation_pool.spawn(move || {
            let _ = parked_sender.send(());
            let _ = unblocked.recv();
        });
        worker_blocks.push(release);
    }
    for _ in 0..worker_blocks.len() {
        parked.recv().expect("every pool thread should park");
    }

    let request = map.request_square(
        ChunkPos::new(0, 0),
        2,
        ChunkStatus::Full,
        ChunkTicketKind::Pregen,
    );
    map.advance_scheduling();
    let (probe_sender, probe) = mpsc::channel();
    let probed_map = Arc::clone(map);
    map.generation_pool.spawn(move || {
        let _ = probe_sender.send(
            probed_map
                .generation_scheduler
                .state
                .lock()
                .has_available_work(),
        );
    });

    drop(worker_blocks.pop());
    let had_queued_work = probe.recv().expect("probe should run");
    drop(worker_blocks);
    map.stop_generation_scheduler();
    drop(request);
    map.task_tracker.close();
    map.chunk_runtime.block_on(map.task_tracker.wait());

    assert!(
        had_queued_work,
        "another pool user must run before the map drains its queue"
    );
}

#[test]
fn revived_holder_keeps_in_flight_job_and_stale_completion_ignores_replacement() {
    let scheduler = ChunkGenerationScheduler::new();
    let gate = test_gate();
    let pos = ChunkPos::new(0, 0);

    let original = test_holder(pos);
    scheduler.register_or_update_chunk(pos, &original, ChunkStatus::Full);
    let stale_job = scheduler
        .pop_job(&gate)
        .expect("initial Empty job should pop");
    assert_eq!(stale_job.status(), ChunkStatus::Empty);

    // Unregister and revive the same holder while its job is still in flight.
    scheduler.unregister_chunk(pos);
    scheduler.register_or_update_chunk(pos, &original, ChunkStatus::Full);
    assert!(
        scheduler.pop_job(&gate).is_none(),
        "reviving a holder with an in-flight job must not schedule a duplicate worker"
    );

    // Replace it with a new holder before the job completes.
    scheduler.unregister_chunk(pos);
    let replacement = test_holder(pos);
    scheduler.register_or_update_chunk(pos, &replacement, ChunkStatus::Full);
    let replacement_job = scheduler
        .pop_job(&gate)
        .expect("replacement holder must run its own Empty step");
    assert!(Arc::ptr_eq(replacement_job.claim.holder(), &replacement));

    scheduler
        .state
        .lock()
        .finish_job(&stale_job.finish_with(Ok(())));
    assert!(
        scheduler.pop_job(&gate).is_none(),
        "a stale completion must not release the replacement's job"
    );
}

#[test]
fn reserved_workers_account_for_in_flight_jobs_alongside_queued_work() {
    let scheduler = ChunkGenerationScheduler::new();
    let gate = test_gate();
    for x in 0..4 {
        let pos = ChunkPos::new(x, 0);
        scheduler.register_or_update_chunk(pos, &test_holder(pos), ChunkStatus::Full);
    }

    let _running = [scheduler.pop_job(&gate), scheduler.pop_job(&gate)];
    let mut state = scheduler.state.lock();
    state.active_workers = 2;
    // The two busy workers cannot also take the two queued steps.
    assert_eq!(state.reserve_workers(8), 2);
}

#[test]
fn blocked_light_step_runs_after_the_overlapping_window_is_released() {
    let scheduler = ChunkGenerationScheduler::new();
    let gate = test_gate();
    let center = ChunkPos::new(0, 0);
    for x in -1..=1 {
        for z in -1..=1 {
            let pos = ChunkPos::new(x, z);
            let holder = holder_at_status(pos, ChunkStatus::InitializeLight);
            scheduler.register_or_update_chunk(pos, &holder, ChunkStatus::Full);
        }
    }

    let blocker = gate
        .try_reserve_centered(ChunkPos::new(1, 0))
        .expect("blocker window should reserve");
    assert!(scheduler.pop_job(&gate).is_none());
    assert!(
        !scheduler.state.lock().has_available_work(),
        "workers must not spin on a Light step they cannot reserve"
    );

    drop(blocker);
    scheduler.state.lock().unblock_light();
    let job = scheduler
        .pop_job(&gate)
        .expect("released window should let the Light step run");
    assert_eq!((job.pos(), job.status()), (center, ChunkStatus::Light));
}

/// Fails the Empty step of a chunk that another chunk needs, returning both holders.
fn fail_dependency_load(
    scheduler: &ChunkGenerationScheduler,
    gate: &Arc<LightWorkWindowGate>,
    failed_pos: ChunkPos,
    dependent_pos: ChunkPos,
) -> (Arc<ChunkHolder>, Arc<ChunkHolder>) {
    let failed = test_holder(failed_pos);
    let dependent = test_holder(dependent_pos);
    scheduler.register_or_update_chunk(failed_pos, &failed, ChunkStatus::Empty);
    scheduler.register_or_update_chunk(dependent_pos, &dependent, ChunkStatus::Full);

    let job = scheduler
        .pop_job(gate)
        .expect("failed chunk Empty job should pop");
    assert_eq!(job.pos(), failed_pos);
    let error = Arc::new(io::Error::other("disk failure"));
    scheduler
        .state
        .lock()
        .finish_job(&job.finish_with(Err(error)));
    assert!(
        dependent.generation_load_error().is_some(),
        "dependent holder must receive the neighbor's load error"
    );
    (failed, dependent)
}

#[test]
fn dependent_load_error_clears_when_failed_neighbor_unregisters() {
    let scheduler = ChunkGenerationScheduler::new();
    let failed_pos = ChunkPos::new(0, 0);
    let (_, dependent) =
        fail_dependency_load(&scheduler, &test_gate(), failed_pos, ChunkPos::new(1, 0));

    scheduler.unregister_chunk(failed_pos);
    assert!(dependent.generation_load_error().is_none());
}

/// A transient storage error must not block a chunk and everything around it until it unloads.
#[test]
fn updating_a_dependent_chunk_retries_the_failed_load() {
    let scheduler = ChunkGenerationScheduler::new();
    let gate = test_gate();
    let failed_pos = ChunkPos::new(0, 0);
    let dependent_pos = ChunkPos::new(1, 0);
    let (failed, dependent) = fail_dependency_load(&scheduler, &gate, failed_pos, dependent_pos);
    let _dependent_job = scheduler.pop_job(&gate);
    assert!(
        scheduler.pop_job(&gate).is_none(),
        "a failed load must not retry on its own"
    );

    scheduler.register_or_update_chunk(dependent_pos, &dependent, ChunkStatus::Full);
    assert!(failed.generation_load_error().is_none());
    assert!(dependent.generation_load_error().is_none());
    let retried = scheduler
        .pop_job(&gate)
        .expect("the failed load should be queued again");
    assert_eq!(
        (retried.pos(), retried.status()),
        (failed_pos, ChunkStatus::Empty)
    );
}
