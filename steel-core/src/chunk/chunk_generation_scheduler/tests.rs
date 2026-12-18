use std::{
    sync::{
        Arc,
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
    chunk_holder::ChunkHolder,
    chunk_request::{ChunkRequestState, ChunkTicketKind},
    chunk_ticket_manager::ChunkTicketLevel,
    light::LightWorkWindowGate,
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
        if request.poll_incrementally() == ChunkRequestState::Ready {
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

    map.stop_generation_refill_loop();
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
