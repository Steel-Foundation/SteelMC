//! Benchmarks concurrent multi-region chunk loading and saving in [`RegionManager`].
//!
//! Sample chunks are proto chunks of empty sections saved at [`BENCH_STATUS`], so no
//! live world is needed. Three scenarios are measured:
//! - `region_manager_concurrent_load`: regions stay acquired, concurrent `load_chunk`;
//! - `region_manager_concurrent_save`: regions stay acquired, concurrent `save_chunk_data`;
//! - `region_manager_unacquired_save`: no acquire, so every save runs the full
//!   claim → open → write chunk → write header → close cycle.
//!
//! Run with:
//! ```sh
//! cargo bench -p steel-core --features benchmark-support --bench region_manager
//! ```
//!
//! ## Baseline harness (isolated worktree)
//!
//! The bench only uses the public `RegionManager` API plus [`prepare_save`], whose
//! signatures are identical in the base revision, so the same harness measures both
//! revisions. To run a before/after comparison, apply the harness files onto an
//! isolated worktree checked out at the base revision (do not stash uncommitted
//! work): `steel-core/benches/region_manager.rs` (this file),
//! `steel-core/src/chunk_saver/benchmark_support.rs`, the
//! `#[cfg(feature = "benchmark-support")] pub mod benchmark_support;` declaration in
//! `steel-core/src/chunk_saver/mod.rs`, and the `[[bench]] name = "region_manager"`
//! entry in `steel-core/Cargo.toml`. Then run in each worktree:
//!
//! ```sh
//! cargo bench -p steel-core --features benchmark-support --bench region_manager -- --save-baseline <name>-before
//! cargo bench -p steel-core --features benchmark-support --bench region_manager -- --baseline <name>-before
//! ```
//!
//! ## Honest measurement notes
//!
//! - Benchmark directories prefer Cargo's `CARGO_TARGET_TMPDIR`, which sits on the same
//!   persistent filesystem as the build cache. The system temp directory is only a
//!   fallback: on many machines (including this one) `/tmp` is a tmpfs, where file I/O
//!   numbers say nothing about real deployments.
//! - Iterations reuse the same region files, so after warmup the OS page cache serves
//!   most reads and absorbs most writes. These numbers measure locking, encoding and
//!   page-cache I/O, not raw disk throughput. Sample chunks are empty sections and
//!   compress to a few hundred bytes, so per-chunk payloads are small.

use std::{
    env,
    hint::black_box,
    path::PathBuf,
    process,
    sync::{
        Arc, Weak,
        atomic::{AtomicU64, Ordering},
    },
};

use criterion::{BatchSize, BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use futures::future::try_join_all;
use rayon::{ThreadPool, ThreadPoolBuilder};
use tokio::{
    fs,
    runtime::{Builder, Runtime},
};

use steel_core::bootstrap::init_globals;
use steel_core::chunk::{
    Chunk,
    section::{ChunkSection, Sections},
    status::ChunkStatus,
};
use steel_core::chunk_saver::benchmark_support::prepare_save;
use steel_core::chunk_saver::{REGION_SIZE, RegionManager, SECTION_SIZE};
use steel_utils::ChunkPos;

const REGION_COUNTS: [usize; 4] = [1, 4, 8, 16];
const CHUNKS_PER_REGION: i32 = 8;
const BENCH_MIN_Y: i32 = -64;
const BENCH_HEIGHT: i32 = 384;
const BENCH_STATUS: ChunkStatus = ChunkStatus::Terrain;
const WORKER_THREADS: usize = 4;

static NEXT_BENCH_DIR: AtomicU64 = AtomicU64::new(0);

/// Directory for benchmark region files, on persistent storage when possible.
fn bench_dir(label: &str) -> PathBuf {
    let seq = NEXT_BENCH_DIR.fetch_add(1, Ordering::Relaxed);
    let base = env::var_os("CARGO_TARGET_TMPDIR").map_or_else(env::temp_dir, PathBuf::from);
    base.join(format!(
        "steel-bench-region-manager-{label}-{}-{seq}",
        process::id()
    ))
}

/// Chunk positions spread over `region_count` distinct regions, `CHUNKS_PER_REGION` each.
fn bench_positions(region_count: usize) -> Vec<ChunkPos> {
    (0..region_count as i32)
        .flat_map(|region| {
            (0..CHUNKS_PER_REGION)
                .map(move |chunk| ChunkPos::new(region * REGION_SIZE as i32 + chunk, 0))
        })
        .collect()
}

/// Builds a proto chunk of empty sections covering the benchmark world height.
fn sample_chunk(pos: ChunkPos) -> Chunk {
    let section_count = (BENCH_HEIGHT / SECTION_SIZE as i32) as usize;
    let sections = Sections::from_owned(
        (0..section_count)
            .map(|_| ChunkSection::new_empty())
            .collect::<Vec<_>>()
            .into_boxed_slice(),
    );
    Chunk::new(sections, pos, BENCH_MIN_Y, BENCH_HEIGHT, Weak::new())
}

fn bench_region_manager(c: &mut Criterion) {
    init_globals();

    let runtime = Builder::new_multi_thread()
        .worker_threads(WORKER_THREADS)
        .enable_all()
        .build()
        .expect("benchmark tokio runtime should build");
    let pool = Arc::new(
        ThreadPoolBuilder::new()
            .num_threads(WORKER_THREADS)
            .build()
            .expect("benchmark rayon pool should build"),
    );

    bench_concurrent_load(c, &runtime, &pool);
    bench_concurrent_save(c, &runtime, &pool);
    bench_unacquired_save(c, &runtime, &pool);
}

fn bench_concurrent_load(c: &mut Criterion, runtime: &Runtime, pool: &Arc<ThreadPool>) {
    let mut load_group = c.benchmark_group("region_manager_concurrent_load");
    for region_count in REGION_COUNTS {
        let dir = bench_dir(&format!("load-{region_count}"));
        let manager = Arc::new(RegionManager::new(&dir));
        let positions = bench_positions(region_count);

        // Populate the regions and keep them acquired so loads hit open region handles.
        runtime.block_on(async {
            for &pos in &positions {
                manager.acquire_chunk(pos).await.expect("acquire");
                let prepared = prepare_save(&sample_chunk(pos), BENCH_STATUS);
                manager.save_chunk_data(prepared, pool).await.expect("save");
            }
            manager.flush_all().await.expect("flush");
        });

        load_group.throughput(Throughput::Elements(positions.len() as u64));
        load_group.bench_with_input(
            BenchmarkId::from_parameter(region_count),
            &region_count,
            |b, _| {
                b.iter(|| {
                    let manager = Arc::clone(&manager);
                    let pool = Arc::clone(pool);
                    let positions = &positions;
                    runtime.block_on(async move {
                        let loaded = try_join_all(positions.iter().copied().map(|pos| {
                            let manager = Arc::clone(&manager);
                            let pool = Arc::clone(&pool);
                            async move {
                                manager
                                    .load_chunk(pos, BENCH_MIN_Y, BENCH_HEIGHT, Weak::new(), &pool)
                                    .await
                            }
                        }))
                        .await
                        .expect("concurrent loads should succeed");
                        black_box(loaded.len())
                    })
                });
            },
        );

        runtime.block_on(async {
            for &pos in &positions {
                manager.release_chunk(pos).await.expect("release");
            }
            manager.close_all().await.expect("close");
            let _ = fs::remove_dir_all(&dir).await;
        });
    }
    load_group.finish();
}

fn bench_concurrent_save(c: &mut Criterion, runtime: &Runtime, pool: &Arc<ThreadPool>) {
    let mut save_group = c.benchmark_group("region_manager_concurrent_save");
    for region_count in REGION_COUNTS {
        let dir = bench_dir(&format!("save-{region_count}"));
        let manager = Arc::new(RegionManager::new(&dir));
        let positions = bench_positions(region_count);

        // Keep the regions acquired so saves hit open region handles.
        runtime.block_on(async {
            for &pos in &positions {
                manager.acquire_chunk(pos).await.expect("acquire");
            }
        });

        save_group.throughput(Throughput::Elements(positions.len() as u64));
        save_group.bench_with_input(
            BenchmarkId::from_parameter(region_count),
            &region_count,
            |b, _| {
                // Snapshot preparation is setup, not part of the measured save.
                b.iter_batched(
                    || {
                        positions
                            .iter()
                            .map(|&pos| prepare_save(&sample_chunk(pos), BENCH_STATUS))
                            .collect::<Vec<_>>()
                    },
                    |prepared| {
                        let manager = Arc::clone(&manager);
                        let pool = Arc::clone(pool);
                        runtime.block_on(async move {
                            let saved = try_join_all(prepared.into_iter().map(|prepared| {
                                let manager = Arc::clone(&manager);
                                let pool = Arc::clone(&pool);
                                async move { manager.save_chunk_data(prepared, &pool).await }
                            }))
                            .await
                            .expect("concurrent saves should succeed");
                            black_box(saved.len())
                        })
                    },
                    BatchSize::SmallInput,
                );
            },
        );

        runtime.block_on(async {
            for &pos in &positions {
                manager.release_chunk(pos).await.expect("release");
            }
            manager.close_all().await.expect("close");
            let _ = fs::remove_dir_all(&dir).await;
        });
    }
    save_group.finish();
}

fn bench_unacquired_save(c: &mut Criterion, runtime: &Runtime, pool: &Arc<ThreadPool>) {
    let mut unacquired_group = c.benchmark_group("region_manager_unacquired_save");
    for region_count in REGION_COUNTS {
        let dir = bench_dir(&format!("unacquired-{region_count}"));
        let manager = Arc::new(RegionManager::new(&dir));
        let positions = bench_positions(region_count);

        unacquired_group.throughput(Throughput::Elements(positions.len() as u64));
        unacquired_group.bench_with_input(
            BenchmarkId::from_parameter(region_count),
            &region_count,
            |b, _| {
                // No acquire: every save claims the region, opens it, writes the chunk
                // and the header, then closes it again.
                b.iter_batched(
                    || {
                        positions
                            .iter()
                            .map(|&pos| prepare_save(&sample_chunk(pos), BENCH_STATUS))
                            .collect::<Vec<_>>()
                    },
                    |prepared| {
                        let manager = Arc::clone(&manager);
                        let pool = Arc::clone(pool);
                        runtime.block_on(async move {
                            let saved = try_join_all(prepared.into_iter().map(|prepared| {
                                let manager = Arc::clone(&manager);
                                let pool = Arc::clone(&pool);
                                async move { manager.save_chunk_data(prepared, &pool).await }
                            }))
                            .await
                            .expect("concurrent unacquired saves should succeed");
                            black_box(saved.len())
                        })
                    },
                    BatchSize::SmallInput,
                );
            },
        );

        runtime.block_on(async {
            manager.close_all().await.expect("close");
            let _ = fs::remove_dir_all(&dir).await;
        });
    }
    unacquired_group.finish();
}

criterion_group!(benches, bench_region_manager);
criterion_main!(benches);
