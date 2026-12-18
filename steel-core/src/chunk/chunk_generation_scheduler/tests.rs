use std::{
    io,
    sync::{
        Arc, Weak,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

use steel_utils::ChunkPos;

use super::{
    ChunkGenerationScheduler, JobOutcome, JobOutcomeKind, WorkerExitGuard,
    tile::{ReadyStep, spatial_color},
};
use crate::chunk::{
    Chunk,
    chunk_holder::ChunkHolder,
    chunk_request::{ChunkRequestState, ChunkTicketKind},
    chunk_ticket_manager::ChunkTicketLevel,
    light::LightWorkWindowGate,
    section::{ChunkSection, Sections},
    status::ChunkStatus,
};
use crate::test_support::fresh_test_world;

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

#[test]
fn features_and_light_spatial_coloring_separates_neighbors() {
    let f00 = spatial_color(ChunkPos::new(0, 0), ChunkStatus::Features);
    let f10 = spatial_color(ChunkPos::new(1, 0), ChunkStatus::Features);
    let f01 = spatial_color(ChunkPos::new(0, 1), ChunkStatus::Features);
    let f30 = spatial_color(ChunkPos::new(3, 0), ChunkStatus::Features);
    assert_ne!(f00, f10);
    assert_ne!(f00, f01);
    assert_eq!(f00, f30);

    let l00 = spatial_color(ChunkPos::new(0, 0), ChunkStatus::Light);
    let l44 = spatial_color(ChunkPos::new(4, 4), ChunkStatus::Light);
    let l50 = spatial_color(ChunkPos::new(5, 0), ChunkStatus::Light);
    assert_ne!(l00, l44);
    assert_eq!(l00, l50);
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
    assert!(map.generation_scheduler.tile_count_for_test() > 0);

    request.cancel();
    map.advance_scheduling();
    assert_eq!(
        map.generation_scheduler.tile_count_for_test(),
        0,
        "unloading all requested chunks must reclaim every RegionTile"
    );

    map.stop_generation_scheduler();
    map.task_tracker.close();
    map.chunk_runtime.block_on(map.task_tracker.wait());
}

#[test]
fn aborted_light_reservation_skips_release_callback_and_releases_window() {
    let gate = Arc::new(LightWorkWindowGate::new());
    let release_calls = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&release_calls);
    gate.init_on_release(move || {
        Box::new(move || {
            calls.fetch_add(1, Ordering::Relaxed);
        })
    });

    let reservation = gate
        .try_reserve_centered(ChunkPos::new(0, 0))
        .expect("window should reserve");
    reservation.abort();
    assert_eq!(
        release_calls.load(Ordering::Relaxed),
        0,
        "abort must release without invoking on_release while scheduler lock is held"
    );

    let next = gate
        .try_reserve_centered(ChunkPos::new(0, 0))
        .expect("aborted window must be reusable immediately");
    drop(next);
    assert_eq!(release_calls.load(Ordering::Relaxed), 1);
}

#[test]
fn revived_holder_keeps_in_flight_job_and_stale_completion_ignores_replacement() {
    let fixture = fresh_test_world("dag_revive_and_stale_completion");
    let map = &fixture.world.chunk_map;
    let scheduler = ChunkGenerationScheduler::new();
    let gate = Arc::new(LightWorkWindowGate::new());
    let pos = ChunkPos::new(0, 0);

    let holder_a = Arc::new(ChunkHolder::new(
        pos,
        ChunkTicketLevel::FULL_CHUNK,
        None,
        0,
        16,
    ));
    scheduler.register_or_update_chunk(pos, &holder_a, ChunkStatus::Full);

    let job_a = scheduler
        .pop_next_job_for_test(&gate)
        .expect("initial Empty job should pop");
    assert_eq!(job_a.status, ChunkStatus::Empty);

    // Unregister and revive the same holder while job_a is still in flight.
    scheduler.unregister_chunk(pos);
    scheduler.register_or_update_chunk(pos, &holder_a, ChunkStatus::Full);
    assert!(
        scheduler.pop_next_job_for_test(&gate).is_none(),
        "reviving a holder with an in-flight job must not schedule a duplicate worker"
    );

    // Replace with a brand-new holder at the same position before job_a completes.
    scheduler.unregister_chunk(pos);
    let holder_b = Arc::new(ChunkHolder::new(
        pos,
        ChunkTicketLevel::FULL_CHUNK,
        None,
        0,
        16,
    ));
    scheduler.register_or_update_chunk(pos, &holder_b, ChunkStatus::Full);

    let stale_outcome = JobOutcome {
        pos,
        job_id: job_a.job_id,
        holder: job_a.holder,
        center_save_dependency: job_a.center_save_dependency,
        kind: JobOutcomeKind::Published(ChunkStatus::Full),
    };
    let mut guard = WorkerExitGuard {
        scheduler: &scheduler,
        armed: false,
        _token: map.task_tracker.token(),
    };
    let popped = scheduler.complete_job_and_pop_next(map, stale_outcome, &mut guard);
    let popped_job = popped.expect("replacement holder must still run its own Empty step");
    assert!(Arc::ptr_eq(&popped_job.holder, &holder_b));
    assert_eq!(popped_job.status, ChunkStatus::Empty);
}

#[test]
fn workers_to_spawn_accounts_for_in_flight_jobs_alongside_queued_work() {
    let scheduler = ChunkGenerationScheduler::new();
    let gate = Arc::new(LightWorkWindowGate::new());

    for x in 0..4 {
        let pos = ChunkPos::new(x, 0);
        let holder = Arc::new(ChunkHolder::new(
            pos,
            ChunkTicketLevel::FULL_CHUNK,
            None,
            0,
            16,
        ));
        scheduler.register_or_update_chunk(pos, &holder, ChunkStatus::Full);
    }

    // Simulate 2 busy workers already popped and running.
    let _job_0 = scheduler.pop_next_job_for_test(&gate).expect("job 0");
    let _job_1 = scheduler.pop_next_job_for_test(&gate).expect("job 1");
    let to_spawn = {
        let mut state = scheduler.state.lock();
        state.active_workers = 2;
        // 2 in-flight + 2 ready = 4 total needed on an 8-thread pool -> must spawn 2 more.
        state.workers_to_spawn(8, false)
    };
    assert_eq!(to_spawn, 2);
}

#[test]
fn light_blocked_clears_across_stop_and_start() {
    let fixture = fresh_test_world("dag_light_blocked_resume");
    let map = &fixture.world.chunk_map;
    let scheduler = ChunkGenerationScheduler::new();
    let gate = Arc::new(LightWorkWindowGate::new());

    // Populate a 3x3 of InitializeLight chunks so center (0, 0) is Light-ready.
    for dx in -1..=1 {
        for dz in -1..=1 {
            let pos = ChunkPos::new(dx, dz);
            let holder = Arc::new(ChunkHolder::new(
                pos,
                ChunkTicketLevel::FULL_CHUNK,
                None,
                0,
                16,
            ));
            let sections = Sections::from_owned(vec![ChunkSection::new_empty()].into_boxed_slice());
            let chunk = Chunk::new(sections, pos, 0, 16, Weak::new());
            holder.insert_chunk(chunk, ChunkStatus::InitializeLight);
            scheduler.register_or_update_chunk(pos, &holder, ChunkStatus::Full);
        }
    }

    // Hold overlapping light reservation so popping marks light_blocked = true.
    let blocker = gate
        .try_reserve_centered(ChunkPos::new(1, 0))
        .expect("blocker window should reserve");
    assert!(scheduler.pop_next_job_for_test(&gate).is_none());
    assert!(scheduler.state.lock().light_blocked);

    // Stop scheduler, release window while stopped, then resume.
    scheduler.stop();
    drop(blocker);
    scheduler.on_light_window_released(map);
    assert!(
        !scheduler.state.lock().light_blocked,
        "releasing light window while stopped must clear light_blocked"
    );

    // Also verify start() itself clears light_blocked if it remained set.
    scheduler.state.lock().light_blocked = true;
    scheduler.start(map);
    assert!(!scheduler.state.lock().light_blocked);
    scheduler.stop();
}

#[test]
fn dependent_load_error_clears_when_failed_neighbor_unregisters() {
    let fixture = fresh_test_world("dag_dependent_load_error_clears");
    let map = &fixture.world.chunk_map;
    let scheduler = ChunkGenerationScheduler::new();
    let gate = Arc::new(LightWorkWindowGate::new());

    let failed_pos = ChunkPos::new(0, 0);
    let dependent_pos = ChunkPos::new(1, 0);
    let failed_holder = Arc::new(ChunkHolder::new(
        failed_pos,
        ChunkTicketLevel::FULL_CHUNK,
        None,
        0,
        16,
    ));
    let dependent_holder = Arc::new(ChunkHolder::new(
        dependent_pos,
        ChunkTicketLevel::FULL_CHUNK,
        None,
        0,
        16,
    ));
    scheduler.register_or_update_chunk(failed_pos, &failed_holder, ChunkStatus::Empty);
    scheduler.register_or_update_chunk(dependent_pos, &dependent_holder, ChunkStatus::Full);

    let job = scheduler
        .pop_next_job_for_test(&gate)
        .expect("failed chunk Empty job should pop");
    assert_eq!(job.pos, failed_pos);

    let outcome = JobOutcome {
        pos: failed_pos,
        job_id: job.job_id,
        holder: job.holder,
        center_save_dependency: job.center_save_dependency,
        kind: JobOutcomeKind::LoadError(Arc::new(io::Error::other("disk failure"))),
    };
    let mut guard = WorkerExitGuard {
        scheduler: &scheduler,
        armed: false,
        _token: map.task_tracker.token(),
    };
    let _ = scheduler.complete_job_and_pop_next(map, outcome, &mut guard);
    assert!(
        dependent_holder.generation_load_error().is_some(),
        "dependent holder must receive propagated neighbor load error"
    );

    scheduler.unregister_chunk(failed_pos);
    assert!(
        dependent_holder.generation_load_error().is_none(),
        "unregistering failed neighbor must clear stale propagated error on dependents"
    );
}
