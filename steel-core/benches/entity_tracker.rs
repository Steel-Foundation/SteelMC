//! Before/after benchmarks for `EntityTracker` player visibility refreshes and leave cleanup.
//!
//! Each group compares the pre-index HEAD full-scan algorithms (`baseline`) against the
//! indexed tracker (`optimized`) in the same Criterion binary, on distinct fixtures:
//! baseline fixtures reproduce HEAD state (no index maintenance, full scans, deep-cloned
//! sent-chunk snapshots), while optimized fixtures maintain the spatial and reverse-player
//! indexes and take the O(1) copy-on-write snapshot. Post-batch and leave setups reset
//! visibility outside the measured routine so every measured iteration performs real
//! spawns or teardowns instead of no-ops.
//!
//! Run with:
//! ```sh
//! cargo bench -p steel-core --features benchmark-support --bench entity_tracker
//! ```

use std::hint::black_box;

use criterion::{BatchSize, BenchmarkId, Criterion, criterion_group, criterion_main};

use steel_core::entity::entity_tracker_benchmark_support::EntityTrackerFixture;

const ENTITY_COUNTS: [usize; 3] = [1_000, 5_000, 10_000];

fn bench_entity_tracker(c: &mut Criterion) {
    let mut refresh_group = c.benchmark_group("entity_tracker_update_player");
    for count in ENTITY_COUNTS {
        // Steady-state movement refresh: no visibility transition, measures scan cost.
        let optimized = EntityTrackerFixture::distributed(count);
        refresh_group.bench_function(BenchmarkId::new("optimized", count), |b| {
            b.iter(|| optimized.refresh_player());
        });
        let baseline = EntityTrackerFixture::baseline_distributed(count);
        refresh_group.bench_function(BenchmarkId::new("baseline", count), |b| {
            b.iter(|| baseline.baseline_refresh_player());
        });
    }
    for count in ENTITY_COUNTS {
        let (optimized, baseline) = EntityTrackerFixture::dense_pair(count);
        refresh_group.bench_function(BenchmarkId::new("dense_indexed", count), |b| {
            b.iter(|| optimized.refresh_player());
        });
        refresh_group.bench_function(BenchmarkId::new("dense_baseline", count), |b| {
            b.iter(|| baseline.baseline_refresh_player());
        });
    }
    refresh_group.finish();

    let mut batch_group = c.benchmark_group("entity_tracker_chunk_batch");
    for count in ENTITY_COUNTS {
        // Post-batch refresh with real spawns: the unmeasured setup rotates the
        // newly-sent chunk batch and resets its visibility first.
        let optimized = EntityTrackerFixture::distributed(count);
        batch_group.bench_function(BenchmarkId::new("optimized", count), |b| {
            b.iter_batched(
                || optimized.prepare_batch_spawn(),
                |()| optimized.refresh_after_chunk_batch(),
                BatchSize::PerIteration,
            );
        });
        let baseline = EntityTrackerFixture::baseline_distributed(count);
        batch_group.bench_function(BenchmarkId::new("baseline", count), |b| {
            // HEAD's run loop re-ran the full-scan refresh after every committed batch.
            b.iter_batched(
                || baseline.baseline_prepare_batch_spawn(),
                |()| baseline.baseline_refresh_player(),
                BatchSize::PerIteration,
            );
        });
    }
    batch_group.finish();

    let mut leave_group = c.benchmark_group("entity_tracker_on_player_leave");
    for count in ENTITY_COUNTS {
        // The unmeasured setup re-populates the player's visibilities so every measured
        // leave tears down real pairings instead of no-oping after the first iteration.
        let optimized = EntityTrackerFixture::distributed(count);
        leave_group.bench_function(BenchmarkId::new("optimized", count), |b| {
            b.iter_batched(
                || optimized.refresh_player(),
                |()| black_box(optimized.leave_world()),
                BatchSize::PerIteration,
            );
        });
        let baseline = EntityTrackerFixture::baseline_distributed(count);
        leave_group.bench_function(BenchmarkId::new("baseline", count), |b| {
            b.iter_batched(
                || baseline.baseline_refresh_player(),
                |()| black_box(baseline.baseline_leave_world()),
                BatchSize::PerIteration,
            );
        });
    }
    leave_group.finish();
}

criterion_group!(benches, bench_entity_tracker);
criterion_main!(benches);
