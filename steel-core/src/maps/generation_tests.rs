use std::{
    array,
    env::temp_dir,
    fs,
    future::{Future, poll_fn},
    io::Cursor,
    path::PathBuf,
    pin::pin,
    sync::{Arc, Weak},
    task::{Context, Poll, Waker},
    thread,
    time::{Duration, Instant},
};

use serde::Deserialize;
use simdnbt::{borrow::read_compound, owned::NbtTag};
use tokio::{
    runtime::{Builder, Runtime},
    time::{sleep, timeout},
};
use toml::map::Map;
use uuid::Uuid;

use steel_registry::{
    data_components::vanilla_components::{MAP_DECORATIONS, MAP_ID},
    item_stack::ItemStack,
    structure::StructureRef,
    vanilla_items, vanilla_map_decoration_types, vanilla_structures,
};
use steel_utils::{
    BlockPos, ChunkPos, Identifier,
    locks::SyncMutex,
    random::legacy_random::LegacyRandom,
    saved_data::names,
    threading::DEBUG_STACK_SIZE,
    types::{Difficulty, GameType},
};

use super::{MapStorage, PersistentMap};
use crate::maps::{MapItemSavedData, exploration::Exploration};
use crate::save::SaveDurability;
use crate::{
    behavior::items::MapItem,
    bootstrap::init_globals,
    chunk::status::ChunkStatus,
    entity::damage::DamageHistory,
    level_data::{GameTimeSource, WorldGenerationSettings},
    loot::{LootContext, name_tests::generate_named_map, vanilla_loot_tables},
    maps::{ExplorationSearch, chunk_io::MapChunk},
    server::jobs::ServerJobQueue,
    world::{World, WorldConfig, WorldStorageConfig},
    worldgen::WorldGeneratorRegistry,
};

#[path = "generation_tests/lookahead.rs"]
mod lookahead;

const ORIGIN_PLACEMENT_RADIUS: i32 = 0;

#[derive(Deserialize)]
struct VanillaFixture {
    seed: i64,
    overworld: DimensionFixture,
}

impl VanillaFixture {
    fn buried_treasure(&self) -> (&ChunkFixture, &StartFixture) {
        self.overworld
            .chunks
            .iter()
            .find_map(|chunk| {
                chunk
                    .starts
                    .iter()
                    .find(|start| {
                        start.structure == vanilla_structures::STRUCTURE_BURIED_TREASURE.key
                    })
                    .map(|start| (chunk, start))
            })
            .expect("extracted buried treasure")
    }
}
#[derive(Deserialize)]
struct DimensionFixture {
    chunks: Vec<ChunkFixture>,
}
#[derive(Deserialize)]
struct ChunkFixture {
    x: i32,
    z: i32,
    starts: Vec<StartFixture>,
}
#[derive(Deserialize)]
struct StartFixture {
    structure: Identifier,
    bounding_box: Bounds,
}
#[derive(Deserialize)]
struct Bounds {
    min_x: i32,
    min_y: i32,
    min_z: i32,
    max_x: i32,
    max_y: i32,
    max_z: i32,
}

impl Bounds {
    fn intersection(&self, other: &Self) -> Option<BlockPos> {
        let low = BlockPos::new(
            self.min_x.max(other.min_x),
            self.min_y.max(other.min_y),
            self.min_z.max(other.min_z),
        );
        (low.x() <= self.max_x.min(other.max_x)
            && low.y() <= self.max_y.min(other.max_y)
            && low.z() <= self.max_z.min(other.max_z))
        .then_some(low)
    }
}

struct MapWorld {
    world: Arc<World>,
    runtime: Arc<Runtime>,
    pool: Arc<rayon::ThreadPool>,
    config: WorldConfig,
    root: PathBuf,
    seed: i64,
    jobs: Arc<ServerJobQueue>,
}

impl MapWorld {
    fn new(seed: i64, generation_threads: usize) -> Self {
        init_globals();
        let root = temp_dir().join(format!("steel-exploration-map-{}", Uuid::new_v4()));
        let runtime = Arc::new(
            Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime"),
        );
        let pool = Arc::new(
            rayon::ThreadPoolBuilder::new()
                .num_threads(generation_threads)
                .stack_size(DEBUG_STACK_SIZE)
                .build()
                .expect("generation pool"),
        );
        let registry = WorldGeneratorRegistry::new_with_builtins().expect("generators");
        let key = Identifier::vanilla_static("overworld");
        let config = toml::Value::Table(Map::new());
        let validated = registry
            .validate_config(&key, &config)
            .expect("overworld config");
        let generated = registry
            .create(Some(&root), &validated, seed, Arc::clone(&pool))
            .expect("vanilla generator");
        let dimension = generated.dimension_type;
        let config = WorldConfig {
            damage_history: Arc::new(DamageHistory::default()),
            game_time_source: GameTimeSource::Primary,
            storage: WorldStorageConfig::Disk {
                path: root.to_str().expect("test path").to_owned(),
            },
            level_data_path: Some(root.to_str().expect("level path").to_owned()),
            generation_settings: WorldGenerationSettings::from_generator_config(
                key,
                &generated.config,
                dimension.key.clone(),
                dimension.min_y,
                dimension.height,
            ),
            generator: Arc::new(generated.generator),
            view_distance: 2,
            simulation_distance: 2,
            max_chained_neighbor_updates: 1_000_000,
            compression: None,
            is_flat: generated.is_flat,
            sea_level: generated.sea_level,
            default_gamemode: GameType::Survival,
            difficulty: Difficulty::Normal,
        };
        let world = runtime
            .block_on(World::new_with_config(
                Arc::clone(&runtime),
                Identifier::new_static("map_test", "overworld"),
                dimension,
                seed,
                config.clone(),
                Arc::clone(&pool),
            ))
            .expect("world");
        let jobs = Arc::new(ServerJobQueue::new());
        *world.maps.read().jobs.write() = Arc::downgrade(&jobs);
        world.chunk_map.start_generation_scheduler();
        Self {
            world,
            runtime,
            pool,
            config,
            root,
            seed,
            jobs,
        }
    }

    async fn drive<T>(&self, future: impl Future<Output = T>) -> T {
        let mut future = pin!(future);
        timeout(Duration::from_secs(120), async {
            let mut tick = 0;
            loop {
                self.world.chunk_map.advance_scheduling();
                self.jobs.tick(Weak::new(), tick, false);
                if let Poll::Ready(result) = future
                    .as_mut()
                    .poll(&mut Context::from_waker(Waker::noop()))
                {
                    return result;
                }
                tick += 1;
                sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("generation must finish")
    }

    fn start_treasure_map(&self, origin: BlockPos) -> ItemStack {
        let mut random = LegacyRandom::from_seed(12345);
        let mut context = LootContext::new(&mut random)
            .with_world(&self.world)
            .with_origin(origin.get_center());
        let stack = vanilla_loot_tables::CHESTS_SHIPWRECK_MAP
            .get_random_items(&mut context)
            .expect("exploration loot")
            .into_iter()
            .find(|item| item.is(&vanilla_items::BURIED_TREASURE_MAP))
            .expect("generated treasure map");
        self.assert_blank(&stack);
        stack
    }

    fn assert_blank(&self, stack: &ItemStack) {
        assert!(
            stack
                .get(MAP_DECORATIONS)
                .is_none_or(|decorations| decorations.decorations().get("+").is_none())
        );
        let data = MapItem::get_saved_data(&self.world, stack).expect("map data");
        assert!(data.lock().awaits_target());
        assert!(data.lock().colors().iter().all(|color| *color == 0));
    }

    fn is_drawing(&self, stack: &ItemStack) -> bool {
        let data = MapItem::get_saved_data(&self.world, stack).expect("map data");
        matches!(data.lock().exploration, Some(Exploration::Drawing(_)))
    }

    /// Runs the scheduled searches until the map has a target but no preview.
    async fn wait_until_drawing(&self, stack: &ItemStack) {
        self.drive(poll_fn(|_| {
            if self.is_drawing(stack) {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        }))
        .await;
    }

    /// Runs the scheduled searches, then does what carrying the map would.
    async fn finish_map(&self, stack: &mut ItemStack) {
        self.drive(poll_fn(|_| {
            if self.jobs.is_empty() {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        }))
        .await;
        let data = MapItem::get_saved_data(&self.world, stack).expect("map data");
        assert!(data.lock().apply_exploration_result(stack));
    }

    async fn stop_generation(&self) {
        self.world.chunk_map.stop_generation_scheduler();
        self.world.chunk_map.task_tracker.close();
        self.world.chunk_map.task_tracker.wait().await;
    }

    #[expect(
        clippy::print_stdout,
        reason = "manual timing harness reports measurements under --nocapture"
    )]
    async fn profile_saved_structure_lookups(&mut self, origin: BlockPos, target: ChunkPos) {
        self.reopen().await;
        let count = self.world.chunk_map.chunks.len();
        let start = Instant::now();
        let found = self
            .drive(self.world.find_nearest_map_structure(
                &[&vanilla_structures::STRUCTURE_BURIED_TREASURE],
                origin,
                0,
                false,
            ))
            .await
            .expect("saved lookup")
            .expect("saved treasure");
        println!(
            "[map-profile] saved structure lookup: {:?}; active chunks: {}",
            start.elapsed(),
            self.world.chunk_map.chunks.len()
        );
        assert_eq!(self.world.chunk_map.chunks.len(), count);
        assert_eq!((found.x(), found.z()), (origin.x(), origin.z()));

        self.reopen().await;
        let start = Instant::now();
        let loaded = self
            .drive(MapChunk::load(
                &self.world,
                target,
                ChunkStatus::StructureStarts,
            ))
            .await
            .expect("full-load reference");
        assert!(
            loaded
                .holder
                .try_chunk(ChunkStatus::StructureStarts)
                .expect("starts")
                .structure_starts()
                .contains_key(&vanilla_structures::STRUCTURE_BURIED_TREASURE.key)
        );
        println!(
            "[map-profile] saved start full-load reference: {:?}; active chunks: {}",
            start.elapsed(),
            self.world.chunk_map.chunks.len()
        );
    }

    async fn reopen(&mut self) {
        self.stop_generation().await;
        self.world
            .chunk_map
            .save_all_chunks(SaveDurability::Synced)
            .await
            .expect("save generated starts");
        let maps = Arc::clone(&self.world.maps.read());
        maps.save(&self.world.saved_data)
            .await
            .expect("save map data");
        let world = World::new_with_config(
            Arc::clone(&self.runtime),
            self.world.key.clone(),
            self.world.dimension_type,
            self.seed,
            self.config.clone(),
            Arc::clone(&self.pool),
        )
        .await
        .expect("reopened world");
        let maps = MapStorage::load(&world.saved_data)
            .await
            .expect("reload maps");
        *maps.jobs.write() = Arc::downgrade(&self.jobs);
        *world.maps.write() = Arc::new(maps);
        self.world = world;
        self.world.chunk_map.start_generation_scheduler();
    }
}

#[test]
fn biome_preview_keeps_the_hint_in_pixel_order() {
    use steel_registry::{REGISTRY, TaggedRegistryExt, vanilla_biome_tags::BiomeTag};
    use steel_worldgen::biomes::{BiomeSourceKind, obfuscate_biome_seed};

    use crate::maps::{HALF_MAP_SIZE, MAP_SIZE};
    use crate::world::LevelReader;
    use crate::worldgen::biome_zoom::fuzzed_biome_quart_position;

    // This coastline has biome ties at repeated quart positions.
    const CENTER_X: i32 = 896;
    const CENTER_Z: i32 = -1024;
    let test = MapWorld::new(0, 1);
    let world = &test.world;
    let data = Arc::new(SyncMutex::new(MapItemSavedData::create_fresh(
        f64::from(CENTER_X),
        f64::from(CENTER_Z),
        0,
        true,
        true,
        world.key.clone(),
    )));

    let source = BiomeSourceKind::overworld(test.seed as u64);
    let mut sampler = source.chunk_sampler();
    let seed = obfuscate_biome_seed(test.seed);
    let mut watery = [false; MAP_SIZE * MAP_SIZE];
    for (pixel, is_watery) in watery.iter_mut().enumerate() {
        let pos = BlockPos::new(
            CENTER_X + (pixel % MAP_SIZE) as i32 - HALF_MAP_SIZE,
            world.sea_level(),
            CENTER_Z + (pixel / MAP_SIZE) as i32 - HALF_MAP_SIZE,
        );
        let quart = fuzzed_biome_quart_position(seed, pos);
        let biome = sampler.sample(quart.x, quart.y, quart.z);
        *is_watery = REGISTRY
            .biomes
            .is_in_tag(biome, BiomeTag::WATER_ON_MAP_OUTLINES);
    }
    let mut expected = [0; MAP_SIZE * MAP_SIZE];
    for (x, z, color) in MapItemSavedData::draw_biome_preview(&watery) {
        expected[usize::from(z) * MAP_SIZE + usize::from(x)] = color;
    }

    test.runtime.block_on(async {
        MapItemSavedData::render_biome_preview(&data, world)
            .await
            .expect("biome preview");
        test.stop_generation().await;
    });
    let root = test.root.clone();
    drop(test);
    fs::remove_dir_all(root).expect("remove preview test world");

    let different_pixel = data
        .lock()
        .colors()
        .iter()
        .zip(&expected)
        .position(|(actual, expected)| actual != expected);
    assert_eq!(
        different_pixel, None,
        "map must match serial biome sampling"
    );
}

#[test]
fn generated_exploration_map_and_structure_claims_survive_save_reload() {
    thread::Builder::new()
        .stack_size(DEBUG_STACK_SIZE)
        .spawn(run_generation_and_reload)
        .expect("map test thread")
        .join()
        .expect("map generation test");
}

#[test]
#[ignore = "manual timing harness; reports structure lookup and preview separately"]
#[expect(
    clippy::print_stdout,
    reason = "manual timing harness reports measurements under --nocapture"
)]
fn profile_exploration_map_stages() {
    thread::Builder::new()
        .stack_size(DEBUG_STACK_SIZE)
        .spawn(|| {
            let fixture: VanillaFixture =
                serde_json::from_str(include_str!("../../test_assets/structure_starts.json"))
                    .expect("vanilla structures");
            let (target_chunk, target) = fixture.buried_treasure();
            let origin = BlockPos::new(
                target.bounding_box.min_x,
                target.bounding_box.min_y,
                target.bounding_box.min_z,
            );
            let mut test = MapWorld::new(fixture.seed, 1);
            let runtime = Arc::clone(&test.runtime);
            runtime.block_on(async {
                let start = Instant::now();
                let target = test
                    .drive(test.world.find_nearest_map_structure(
                        &[&vanilla_structures::STRUCTURE_BURIED_TREASURE],
                        origin,
                        50,
                        false,
                    ))
                    .await
                    .expect("structure lookup")
                    .expect("treasure");
                println!(
                    "[map-profile] structure lookup: {:?}; active chunks: {}",
                    start.elapsed(),
                    test.world.chunk_map.chunks.len()
                );
                let data = Arc::new(SyncMutex::new(MapItemSavedData::create_fresh(
                    f64::from(target.x()),
                    f64::from(target.z()),
                    1,
                    true,
                    true,
                    test.world.key.clone(),
                )));
                let start = Instant::now();
                test.drive(MapItemSavedData::render_biome_preview(&data, &test.world))
                    .await
                    .expect("preview");
                println!(
                    "[map-profile] biome preview: {:?}; active chunks: {}",
                    start.elapsed(),
                    test.world.chunk_map.chunks.len()
                );
                assert!(data.lock().colors().iter().any(|color| *color != 0));
                test.profile_saved_structure_lookups(
                    origin,
                    ChunkPos::new(target_chunk.x, target_chunk.z),
                )
                .await;
                test.stop_generation().await;
            });
            let root = test.root.clone();
            drop(test);
            fs::remove_dir_all(root).expect("remove timing world");
        })
        .expect("profiling thread")
        .join()
        .expect("map profile");
}

#[expect(
    clippy::too_many_lines,
    reason = "Keeps generation, interruption, and reload assertions in one end-to-end scenario"
)]
fn run_generation_and_reload() {
    let fixture: VanillaFixture =
        serde_json::from_str(include_str!("../../test_assets/structure_starts.json"))
            .expect("extracted vanilla structures");
    let (target_chunk, target) = fixture.buried_treasure();
    let target_pos = BlockPos::new(
        target.bounding_box.min_x,
        target.bounding_box.min_y,
        target.bounding_box.min_z,
    );
    let mut test = MapWorld::new(fixture.seed, 1);
    let runtime = Arc::clone(&test.runtime);
    runtime.block_on(async {
        let mut stack = test.start_treasure_map(target_pos);
        test.finish_map(&mut stack).await;
        let id = *stack.get(MAP_ID).expect("saved map identity");
        let decorations = stack.get(MAP_DECORATIONS).expect("target marker");
        let marker = decorations
            .decorations()
            .get("+")
            .expect("exploration target");
        assert_eq!(
            (marker.x(), marker.z()),
            (f64::from(target_pos.x()), f64::from(target_pos.z()))
        );

        let data = test.world.get_map_data(id).expect("created map data");
        let (scale, pixels) = {
            let data = data.lock();
            (data.scale, data.colors().to_vec())
        };

        assert!(
            pixels.iter().any(|color| *color != 0),
            "coastal vanilla target must render a biome preview"
        );
        let target_start = test
            .drive(MapChunk::load(
                &test.world,
                ChunkPos::new(target_chunk.x, target_chunk.z),
                ChunkStatus::StructureStarts,
            ))
            .await
            .expect("target chunk");

        let origin =
            BlockPos::new(target_pos.x(), target.bounding_box.max_y, target_pos.z()).above();
        let mut reserved =
            reserve_destination_before_publishing(&test, origin, target_pos, scale).await;

        assert_eq!(
            target_start
                .holder
                .try_chunk(ChunkStatus::StructureStarts)
                .expect("starts")
                .structure_starts()[&vanilla_structures::STRUCTURE_BURIED_TREASURE.key]
                .references,
            1
        );
        drop(target_start);
        verify_overlapping_claims(&test, &fixture).await;
        let mut named_stack = generate_named_map(&test.world, target_pos);
        test.finish_map(&mut named_stack).await;
        let mut failed_stack = verify_failed_search_discards_the_map_stack(&test, &fixture).await;
        let mut undrawn = test.start_treasure_map(target_pos);
        test.wait_until_drawing(&undrawn).await;
        let mut unfinished = test.start_treasure_map(target_pos);
        test.jobs.cancel_all();
        let stacks = [stack, named_stack];
        let saved = stacks.iter().map(encode_stack).collect::<Vec<_>>();
        test.reopen().await;
        let failed_id = *failed_stack.get(MAP_ID).expect("failed map identity");
        let persisted = test
            .world
            .saved_data
            .load_wincode::<PersistentMap>(names::MAP_DATA.with_index(failed_id.id()))
            .await
            .expect("read failed map data")
            .expect("failed map entry");
        assert!(persisted.colors.is_empty());
        let failed_data = test
            .world
            .get_map_data(failed_id)
            .expect("reloaded failed map");
        assert!(failed_data.lock().colors.is_none());
        assert!(
            failed_data
                .lock()
                .apply_exploration_result(&mut failed_stack)
        );
        assert!(failed_stack.is_empty());
        verify_interrupted_preview_resumes(&test, &mut undrawn, &stacks[0], &pixels).await;
        verify_interrupted_search_resumes(&test, &mut unfinished, &stacks[0], &pixels).await;
        verify_interrupted_search_resumes(&test, &mut reserved, &stacks[0], &pixels).await;
        verify_saved_structure_fast_path(&test, target_chunk, target_pos).await;
        for (bytes, stack) in saved.iter().zip(&stacks) {
            let borrowed =
                read_compound(&mut Cursor::new(bytes.as_slice())).expect("saved map item");
            let restored =
                ItemStack::from_borrowed_compound(&(&borrowed).into()).expect("restored map stack");
            assert_eq!(restored, *stack);
            let map = test
                .world
                .get_map_data(*restored.get(MAP_ID).expect("restored identity"))
                .expect("reloaded pixels");
            assert_eq!(map.lock().colors().as_slice(), pixels);
        }
        let loaded = test
            .drive(MapChunk::load(
                &test.world,
                ChunkPos::new(target_chunk.x, target_chunk.z),
                ChunkStatus::StructureStarts,
            ))
            .await
            .expect("persisted start");
        assert_eq!(
            loaded
                .holder
                .try_chunk(ChunkStatus::StructureStarts)
                .expect("restored starts")
                .structure_starts()[&vanilla_structures::STRUCTURE_BURIED_TREASURE.key]
                .references,
            1
        );
        drop(loaded);
        test.stop_generation().await;
    });
    let root = test.root.clone();
    drop(test);
    fs::remove_dir_all(root).expect("remove generated test world");
}

async fn verify_interrupted_preview_resumes(
    test: &MapWorld,
    undrawn: &mut ItemStack,
    finished: &ItemStack,
    pixels: &[u8],
) {
    assert!(
        test.is_drawing(undrawn),
        "a chosen target must survive a restart"
    );
    verify_interrupted_search_resumes(test, undrawn, finished, pixels).await;
}

async fn verify_interrupted_search_resumes(
    test: &MapWorld,
    unfinished: &mut ItemStack,
    finished: &ItemStack,
    pixels: &[u8],
) {
    test.assert_blank(unfinished);
    let data = MapItem::get_saved_data(&test.world, unfinished).expect("unfinished map");
    MapItemSavedData::resume_exploration(&data, &test.world);
    test.finish_map(unfinished).await;
    assert_eq!(
        unfinished.get(MAP_DECORATIONS),
        finished.get(MAP_DECORATIONS)
    );
    assert_eq!(data.lock().colors().as_slice(), pixels);
}

async fn verify_failed_search_discards_the_map_stack(
    test: &MapWorld,
    fixture: &VanillaFixture,
) -> ItemStack {
    let empty = fixture
        .overworld
        .chunks
        .iter()
        .find(|chunk| chunk.starts.is_empty())
        .expect("chunk without structures");
    let mut stack = ItemStack::with_count(&vanilla_items::BURIED_TREASURE_MAP, 2);
    MapItemSavedData::start_exploration(
        &test.world,
        &mut stack,
        1,
        ExplorationSearch {
            destinations: [&*vanilla_structures::STRUCTURE_BURIED_TREASURE].into(),
            origin: BlockPos::new(empty.x * 16 + 8, 64, empty.z * 16 + 8),
            radius: 0,
            skip_known_structures: false,
            decoration: &vanilla_map_decoration_types::RED_X,
        },
    );
    test.assert_blank(&stack);
    let data = MapItem::get_saved_data(&test.world, &stack).expect("map data");
    data.lock().set_color(0, 0, 0);
    let late_copy = stack.clone();
    test.finish_map(&mut stack).await;
    assert!(stack.is_empty());
    assert!(data.lock().colors.is_none());
    late_copy
}

async fn reserve_destination_before_publishing(
    test: &MapWorld,
    origin: BlockPos,
    target: BlockPos,
    scale: i8,
) -> ItemStack {
    let structures = [&*vanilla_structures::STRUCTURE_BURIED_TREASURE];
    let [(first, first_claim), (second, second_claim)] = array::from_fn(|_| {
        let mut stack = ItemStack::new(&vanilla_items::BURIED_TREASURE_MAP);

        MapItemSavedData::start_exploration(
            &test.world,
            &mut stack,
            scale,
            ExplorationSearch {
                destinations: structures.into(),
                origin,
                radius: ORIGIN_PLACEMENT_RADIUS,
                skip_known_structures: true,
                decoration: &vanilla_map_decoration_types::RED_X,
            },
        );

        let data = MapItem::get_saved_data(&test.world, &stack).expect("map data");
        let Some(Exploration::Searching(_, Some(claim))) = data.lock().exploration else {
            panic!("expected a pending exploration search with a reservation identity");
        };

        (stack, claim)
    });

    test.jobs.cancel_all();

    let search = |claim| {
        test.world.search_map_structures(
            test.world.plan_map_structure_search(&structures),
            origin,
            ORIGIN_PLACEMENT_RADIUS,
            true,
            Some(claim),
        )
    };

    let (a, b) = test
        .drive(async { tokio::join!(search(first_claim), search(second_claim)) })
        .await;

    let (stack, found) = match (a.expect("first search"), b.expect("second search")) {
        (Some(found), None) => (first, found),
        (None, Some(found)) => (second, found),
        _ => panic!("exactly one search should claim the structure"),
    };

    assert_eq!((found.x(), found.z()), (target.x(), target.z()));

    stack
}

async fn verify_saved_structure_fast_path(test: &MapWorld, chunk: &ChunkFixture, origin: BlockPos) {
    let count = test.world.chunk_map.chunks.len();
    let info = test
        .world
        .chunk_map
        .storage
        .read_structure_info(ChunkPos::new(chunk.x, chunk.z), &test.pool)
        .await
        .expect("saved start scan")
        .expect("completed saved starts");
    assert!(info.contains(&vanilla_structures::STRUCTURE_BURIED_TREASURE.key, false));
    assert!(!info.contains(&vanilla_structures::STRUCTURE_BURIED_TREASURE.key, true));
    assert!(!info.contains(&vanilla_structures::STRUCTURE_MONUMENT.key, false));
    let found = test
        .drive(test.world.find_nearest_map_structure(
            &[&vanilla_structures::STRUCTURE_BURIED_TREASURE],
            origin,
            0,
            false,
        ))
        .await
        .expect("saved structure lookup")
        .expect("saved treasure");
    assert_eq!((found.x(), found.z()), (origin.x(), origin.z()));
    assert_eq!(
        test.world.chunk_map.chunks.len(),
        count,
        "saved presence must not load gameplay chunks"
    );
}

fn encode_stack(stack: &ItemStack) -> Vec<u8> {
    let NbtTag::Compound(encoded) = stack.to_nbt_tag_ref() else {
        panic!("map stack NBT")
    };
    let mut bytes = Vec::new();
    encoded.write(&mut bytes);
    bytes
}

async fn verify_overlapping_claims(test: &MapWorld, fixture: &VanillaFixture) {
    let starts = fixture
        .overworld
        .chunks
        .iter()
        .flat_map(|chunk| chunk.starts.iter().map(move |start| (chunk, start)))
        .collect::<Vec<_>>();
    let (first, second, origin) = starts
        .iter()
        .find_map(|first| {
            starts.iter().find_map(|second| {
                if first.1.structure == second.1.structure {
                    return None;
                }
                first
                    .1
                    .bounding_box
                    .intersection(&second.1.bounding_box)
                    .map(|origin| (*first, *second, origin))
            })
        })
        .expect("overlapping vanilla starts");
    let structures: [StructureRef; 2] = [
        &vanilla_structures::STRUCTURE_MINESHAFT,
        &vanilla_structures::STRUCTURE_TRIAL_CHAMBERS,
    ];
    assert!(
        structures
            .iter()
            .any(|structure| structure.key == first.1.structure)
    );
    assert!(
        structures
            .iter()
            .any(|structure| structure.key == second.1.structure)
    );
    let origin_chunk = test
        .drive(MapChunk::load(
            &test.world,
            ChunkPos::from_block_pos(origin),
            ChunkStatus::StructureReferences,
        ))
        .await
        .expect("origin references");
    test.drive(test.world.claim_map_structure_at(&structures, origin))
        .await
        .expect("first claim");
    test.drive(test.world.claim_map_structure_at(&structures, origin))
        .await
        .expect("already claimed origin");
    let mut references = 0;
    for (chunk, start) in [first, second] {
        let loaded = test
            .drive(MapChunk::load(
                &test.world,
                ChunkPos::new(chunk.x, chunk.z),
                ChunkStatus::StructureStarts,
            ))
            .await
            .expect("overlapping start");
        references += loaded
            .holder
            .try_chunk(ChunkStatus::StructureStarts)
            .expect("starts")
            .structure_starts()[&start.structure]
            .references;
    }
    assert_eq!(
        references, 1,
        "repeated claims must stop at the same first containing start"
    );
    drop(origin_chunk);
}
