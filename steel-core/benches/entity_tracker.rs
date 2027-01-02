//! Entity tracking benchmarks.

use criterion::{BatchSize, BenchmarkId, Criterion, criterion_group, criterion_main};

use steel_core::entity::entity_tracker_benchmark_support::EntityTrackerFixture;

const ENTITY_COUNTS: [usize; 3] = [1_000, 5_000, 10_000];

fn bench_entity_tracker(c: &mut Criterion) {
    let mut movement = c.benchmark_group("entity_tracker_update_player");
    for count in ENTITY_COUNTS {
        let distributed = EntityTrackerFixture::distributed(count);
        movement.bench_function(BenchmarkId::new("optimized", count), |b| {
            b.iter(|| distributed.refresh_player());
        });
        drop(distributed);

        let dense = EntityTrackerFixture::dense(count);
        movement.bench_function(BenchmarkId::new("dense_indexed", count), |b| {
            b.iter(|| dense.refresh_player());
        });
    }
    movement.finish();

    let mut batch = c.benchmark_group("entity_tracker_chunk_batch");
    for count in ENTITY_COUNTS {
        let fixture = EntityTrackerFixture::distributed(count);
        batch.bench_function(BenchmarkId::new("optimized", count), |b| {
            b.iter_batched(
                || fixture.prepare_batch_spawn(),
                |()| fixture.refresh_player(),
                BatchSize::PerIteration,
            );
        });
    }
    batch.finish();

    let mut leave = c.benchmark_group("entity_tracker_on_player_leave");
    for count in ENTITY_COUNTS {
        let fixture = EntityTrackerFixture::distributed(count);
        leave.bench_function(BenchmarkId::new("optimized", count), |b| {
            b.iter_batched(
                || fixture.refresh_player(),
                |()| fixture.leave_world(),
                BatchSize::PerIteration,
            );
        });
    }
    leave.finish();
}

criterion_group!(benches, bench_entity_tracker);
criterion_main!(benches);
