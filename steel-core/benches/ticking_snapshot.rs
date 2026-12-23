//! Compare full and incremental publication with block and fluid deadlines.
//! Each timed iteration starts from a freshly restored membership set.

use std::hint::black_box;
use std::sync::Arc;

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use tokio::runtime::Runtime;
use toml::map::Map;

use steel_core::bootstrap::init_globals;
use steel_core::chunk::chunk_holder::ChunkHolder;
use steel_core::chunk::chunk_map::ChunkMap;
use steel_core::chunk::chunk_map::benchmark_support::{
    apply_ticking_snapshot_updates, demote_ticking_chunk, insert_ticking_chunk,
    promote_ticking_chunk, rebuild_ticking_snapshot,
};
use steel_core::entity::damage::DamageHistory;
use steel_core::level_data::{GameTimeSource, WorldGenerationSettings};
use steel_core::world::{World, WorldConfig, WorldStorageConfig};
use steel_core::worldgen::{ChunkGeneratorType, EmptyChunkGenerator};
use steel_registry::vanilla_dimension_types;
use steel_utils::types::{Difficulty, GameType};
use steel_utils::{ChunkPos, Identifier};
use steel_worldgen::density_functions::overworld::OverworldNoiseSettings;

const MEMBER_COUNT: usize = 2048;
const CHANGE_COUNTS: [usize; 4] = [1, 16, 256, MEMBER_COUNT / 2];

struct Fixture {
    _runtime: Arc<Runtime>,
    world: Arc<World>,
    holders: Vec<Arc<ChunkHolder>>,
    positions: Vec<ChunkPos>,
}

impl Fixture {
    fn chunk_map(&self) -> &ChunkMap {
        &self.world.chunk_map
    }

    fn dirty_positions(&self, count: usize) -> Vec<ChunkPos> {
        self.positions.iter().take(count).copied().collect()
    }

    fn set_membership(&self, count: usize, promote: bool) {
        for holder in self.holders.iter().take(count) {
            if promote {
                promote_ticking_chunk(holder);
            } else {
                demote_ticking_chunk(holder);
            }
        }
    }
}

fn build_fixture(key: &'static str) -> Fixture {
    init_globals();
    let runtime = Arc::new(Runtime::new().expect("bench runtime should initialize"));
    let generation_pool = Arc::new(
        rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .expect("bench generation pool should initialize"),
    );
    let dim = &vanilla_dimension_types::OVERWORLD;
    let generator = Arc::new(ChunkGeneratorType::Empty(EmptyChunkGenerator::new()));
    let generator_config = toml::Value::Table(Map::new());
    let generation_settings = WorldGenerationSettings::from_generator_config(
        Identifier::vanilla_static("empty"),
        &generator_config,
        dim.key.clone(),
        dim.min_y,
        dim.height,
    );
    let world = runtime
        .block_on(World::new_with_config(
            Arc::clone(&runtime),
            Identifier::new("bench", key),
            dim,
            0,
            WorldConfig {
                damage_history: Arc::new(DamageHistory::default()),
                game_time_source: GameTimeSource::Primary,
                storage: WorldStorageConfig::RamOnly,
                level_data_path: None,
                generator,
                generation_settings,
                view_distance: 10,
                simulation_distance: 10,
                max_chained_neighbor_updates: 1_000_000,
                compression: None,
                is_flat: false,
                sea_level: OverworldNoiseSettings::SEA_LEVEL,
                default_gamemode: GameType::Survival,
                difficulty: Difficulty::Normal,
            },
            generation_pool,
        ))
        .expect("bench world should initialize");

    let mut holders = Vec::with_capacity(MEMBER_COUNT);
    let mut positions = Vec::with_capacity(MEMBER_COUNT);
    for index in 0..MEMBER_COUNT {
        let pos = ChunkPos::new(index as i32, 0);
        positions.push(pos);
        holders.push(insert_ticking_chunk(&world, pos));
    }
    rebuild_ticking_snapshot(&world.chunk_map);

    Fixture {
        _runtime: runtime,
        world,
        holders,
        positions,
    }
}

/// Floor cost of a publish that changes no membership, if one were invoked.
///
/// Production never reaches either path without a reported membership delta:
/// the full rebuild runs only on error recovery, and the incremental update
/// runs only when a delta was pushed. The only no-op incremental publishes are
/// net-zero delta chains (offsetting changes within one boundary), and those
/// early-return before the store. This group keeps that floor visible so an
/// invoked no-op publish cannot silently regress.
fn bench_noop_publish_floor(c: &mut Criterion) {
    let mut group = c.benchmark_group("noop_publish_floor");
    group.bench_function("full_rebuild", |b| {
        let fixture = build_fixture("noop_floor_full");
        b.iter(|| black_box(rebuild_ticking_snapshot(black_box(fixture.chunk_map()))));
    });
    group.bench_function("incremental", |b| {
        let fixture = build_fixture("noop_floor_incremental");
        let dirty = fixture.dirty_positions(1);
        b.iter(|| {
            black_box(apply_ticking_snapshot_updates(
                black_box(fixture.chunk_map()),
                black_box(&dirty),
            ))
        });
    });
    group.finish();
}

/// Removing `count` members: full rebuild versus incremental update.
fn bench_removal(c: &mut Criterion) {
    let mut group = c.benchmark_group("membership_removal");
    for count in CHANGE_COUNTS {
        group.bench_with_input(
            BenchmarkId::new("full_rebuild", count),
            &count,
            |b, &count| {
                let fixture = build_fixture("removal_full");
                b.iter_batched(
                    || {
                        fixture.set_membership(count, true);
                        rebuild_ticking_snapshot(fixture.chunk_map());
                        fixture.dirty_positions(count)
                    },
                    |dirty| {
                        fixture.set_membership(count, false);
                        black_box(rebuild_ticking_snapshot(black_box(fixture.chunk_map())));
                        black_box(dirty);
                    },
                    criterion::BatchSize::PerIteration,
                );
            },
        );
        group.bench_with_input(
            BenchmarkId::new("incremental", count),
            &count,
            |b, &count| {
                let fixture = build_fixture("removal_incremental");
                b.iter_batched(
                    || {
                        fixture.set_membership(count, true);
                        rebuild_ticking_snapshot(fixture.chunk_map());
                        fixture.dirty_positions(count)
                    },
                    |dirty| {
                        fixture.set_membership(count, false);
                        black_box(apply_ticking_snapshot_updates(
                            black_box(fixture.chunk_map()),
                            black_box(&dirty),
                        ));
                    },
                    criterion::BatchSize::PerIteration,
                );
            },
        );
    }
    group.finish();
}

/// Appending `count` rejoined members: full rebuild versus incremental update.
fn bench_append(c: &mut Criterion) {
    let mut group = c.benchmark_group("membership_append");
    for count in CHANGE_COUNTS {
        group.bench_with_input(
            BenchmarkId::new("full_rebuild", count),
            &count,
            |b, &count| {
                let fixture = build_fixture("append_full");
                b.iter_batched(
                    || {
                        fixture.set_membership(count, false);
                        rebuild_ticking_snapshot(fixture.chunk_map());
                        fixture.dirty_positions(count)
                    },
                    |dirty| {
                        fixture.set_membership(count, true);
                        black_box(rebuild_ticking_snapshot(black_box(fixture.chunk_map())));
                        black_box(dirty);
                    },
                    criterion::BatchSize::PerIteration,
                );
            },
        );
        group.bench_with_input(
            BenchmarkId::new("incremental", count),
            &count,
            |b, &count| {
                let fixture = build_fixture("append_incremental");
                b.iter_batched(
                    || {
                        fixture.set_membership(count, false);
                        rebuild_ticking_snapshot(fixture.chunk_map());
                        fixture.dirty_positions(count)
                    },
                    |dirty| {
                        fixture.set_membership(count, true);
                        black_box(apply_ticking_snapshot_updates(
                            black_box(fixture.chunk_map()),
                            black_box(&dirty),
                        ));
                    },
                    criterion::BatchSize::PerIteration,
                );
            },
        );
    }
    group.finish();
}

criterion_group!(
    benches,
    bench_noop_publish_floor,
    bench_removal,
    bench_append
);
criterion_main!(benches);
