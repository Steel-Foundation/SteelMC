#![expect(missing_docs, reason = "benchmarks")]

use criterion::{BatchSize, BenchmarkId, Criterion, criterion_group, criterion_main};

use steel_core::chunk::chunk_map::generation_queue::benchmark_support::{
    all_fit_queue_fixture, all_fit_queue_insertion_drain, all_fit_queue_priority_drain,
    all_fit_vec_drain, all_fit_vec_fixture, refill_baseline_vec, refill_incremental_queue,
    reprioritize_all,
};

/// Pending-queue sizes modelled after a busy chunk map during generation.
const QUEUE_SIZES: [usize; 4] = [64, 256, 1024, 4096];
/// Tasks started per refill, well below the queue size so the queue stays
/// contended and the previous full-sort refill is exercised.
const REFILL_BATCH: usize = 8;
/// Arrival/refill cycles per measurement.
const REFILL_ITERATIONS: usize = 64;

fn bench_refill(c: &mut Criterion) {
    let mut group = c.benchmark_group("generation_queue_refill");
    for size in QUEUE_SIZES {
        group.bench_with_input(BenchmarkId::new("baseline_vec", size), &size, |b, &size| {
            b.iter(|| refill_baseline_vec(size, REFILL_BATCH, REFILL_ITERATIONS));
        });
        group.bench_with_input(
            BenchmarkId::new("incremental_queue", size),
            &size,
            |b, &size| {
                b.iter(|| refill_incremental_queue(size, REFILL_BATCH, REFILL_ITERATIONS));
            },
        );
    }
    group.finish();
}

fn bench_reprioritize(c: &mut Criterion) {
    let mut group = c.benchmark_group("generation_queue_reprioritize");
    for size in QUEUE_SIZES {
        group.bench_with_input(
            BenchmarkId::new("reprioritize_all", size),
            &size,
            |b, &size| {
                b.iter(|| reprioritize_all(size));
            },
        );
    }
    group.finish();
}

/// All-fit refill (batch >= queue): every queued task starts, so the previous
/// code skipped the priority sort and drained in insertion order. Fixtures are
/// built in unmeasured setup so only the three drain strategies are compared.
fn bench_all_fit(c: &mut Criterion) {
    let mut group = c.benchmark_group("generation_queue_all_fit");
    for size in QUEUE_SIZES {
        group.bench_with_input(
            BenchmarkId::new("baseline_vec_insertion", size),
            &size,
            |b, &size| {
                b.iter_batched(
                    || all_fit_vec_fixture(size),
                    |mut fixture| all_fit_vec_drain(&mut fixture),
                    BatchSize::PerIteration,
                );
            },
        );
        group.bench_with_input(
            BenchmarkId::new("queue_priority", size),
            &size,
            |b, &size| {
                b.iter_batched(
                    || all_fit_queue_fixture(size),
                    |mut fixture| all_fit_queue_priority_drain(&mut fixture),
                    BatchSize::PerIteration,
                );
            },
        );
        group.bench_with_input(
            BenchmarkId::new("queue_insertion_order", size),
            &size,
            |b, &size| {
                b.iter_batched(
                    || all_fit_queue_fixture(size),
                    |mut fixture| all_fit_queue_insertion_drain(&mut fixture),
                    BatchSize::PerIteration,
                );
            },
        );
    }
    group.finish();
}

criterion_group!(benches, bench_refill, bench_reprioritize, bench_all_fit);
criterion_main!(benches);
