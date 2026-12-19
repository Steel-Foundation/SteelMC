#![expect(missing_docs, reason = "benchmarks")]

use criterion::{BatchSize, BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use rustc_hash::FxHashMap;

use steel_core::bootstrap::init_globals;
use steel_core::player::chunk_sender::benchmark_support::{
    PersistentEncodeCache, prepared_full_chunk,
};
use steel_core::player::chunk_sender::{ChunkSender, PreparedBatch};
use steel_utils::ChunkPos;

const BATCH_SIZES: [usize; 3] = [64, 500, 2000];

fn grid_positions(count: usize) -> Vec<ChunkPos> {
    let side = (count as f64).sqrt().ceil() as i32;
    (0..count)
        .map(|index| {
            let index = index as i32;
            ChunkPos::new(index % side - side / 2, index / side - side / 2)
        })
        .collect()
}

fn fixture(batch_size: usize) -> PreparedBatch {
    init_globals();
    PreparedBatch {
        chunks: grid_positions(batch_size)
            .into_iter()
            .map(prepared_full_chunk)
            .collect(),
        has_skylight: true,
        epoch_snapshot: 0,
    }
}

fn encoding_pool() -> rayon::ThreadPool {
    rayon::ThreadPoolBuilder::new()
        .num_threads(rayon::current_num_threads())
        .build()
        .expect("benchmark chunk encoding pool should initialize")
}

// Fixtures are built in setup. Returning caches and packets as the routine output
// keeps their destruction outside Criterion's timed region for every variant.
fn bench_persistent_encode(c: &mut Criterion) {
    let mut group = c.benchmark_group("chunk_encode_cache_persistent");
    for batch_size in BATCH_SIZES {
        group.throughput(Throughput::Elements(batch_size as u64));
        let batch = fixture(batch_size);
        let pool = encoding_pool();

        // HEAD path: a fresh per-tick local cache must encode every chunk.
        group.bench_with_input(
            BenchmarkId::new("local_cold", batch_size),
            &batch_size,
            |b, _| {
                b.iter_batched(
                    FxHashMap::default,
                    |mut cache| {
                        let encoded = ChunkSender::encode_batch(&batch, &mut cache, None, &pool);
                        (cache, encoded)
                    },
                    BatchSize::SmallInput,
                );
            },
        );

        // First use of a persistent cache: construction is setup, while lookup,
        // encode, compression, and insertion remain inside the measured routine.
        group.bench_with_input(
            BenchmarkId::new("persistent_cold", batch_size),
            &batch_size,
            |b, _| {
                b.iter_batched(
                    || (FxHashMap::default(), PersistentEncodeCache::production()),
                    |(mut cache, persistent)| {
                        let encoded = persistent.encode_batch(&batch, &mut cache, None, &pool);
                        (cache, persistent, encoded)
                    },
                    BatchSize::SmallInput,
                );
            },
        );

        // Cross-tick/connection hit: the persistent cache is warm, but every
        // iteration receives the fresh local cache that a new sending tick uses.
        let persistent = PersistentEncodeCache::production();
        let mut warmup_cache = FxHashMap::default();
        let warmed = persistent.encode_batch(&batch, &mut warmup_cache, None, &pool);
        assert_eq!(warmed.len(), batch_size);
        assert_eq!(
            persistent.entry_count(),
            batch_size,
            "the production budget must retain the whole warm fixture"
        );
        group.bench_with_input(
            BenchmarkId::new("persistent_warm", batch_size),
            &batch_size,
            |b, _| {
                b.iter_batched(
                    FxHashMap::default,
                    |mut cache| {
                        let encoded = persistent.encode_batch(&batch, &mut cache, None, &pool);
                        (cache, encoded)
                    },
                    BatchSize::SmallInput,
                );
            },
        );
    }
    group.finish();
}

criterion_group!(benches, bench_persistent_encode);
criterion_main!(benches);
