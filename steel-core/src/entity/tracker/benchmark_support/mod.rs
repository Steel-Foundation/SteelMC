//! Both fixtures use the same unmeasured setup. The baseline discards the
//! indexes before warming visibility and runs the original full scans.

use std::cell::Cell;
use std::sync::{
    Arc, Weak,
    atomic::{AtomicBool, Ordering},
};

use glam::DVec3;
use rustc_hash::{FxHashMap, FxHashSet};
use text_components::TextComponent;
use tokio::runtime::Builder;
use toml::map::Map;
use uuid::Uuid;

use steel_protocol::packet_traits::{CompressionInfo, EncodedPacket};
use steel_registry::vanilla_dimension_types;
use steel_utils::types::{Difficulty, GameType};
use steel_utils::{ChunkPos, Identifier};
use steel_worldgen::density_functions::overworld::OverworldNoiseSettings;

use super::EntityTracker;
use crate::bootstrap::init_globals;
use crate::chunk::player_chunk_view::PlayerChunkView;
use crate::config::RuntimeConfig;
use crate::entity::SharedEntity;
use crate::entity::damage::DamageHistory;
use crate::entity::entity_manager_benchmark_support::BenchEntity;
use crate::level_data::{GameTimeSource, WorldGenerationSettings};
use crate::player::connection::NetworkConnection;
use crate::player::{ClientInformation, GameProfile, Player, PlayerConnection, PlayerSession};
use crate::world::{World, WorldConfig, WorldStorageConfig};
use crate::worldgen::{ChunkGeneratorType, EmptyChunkGenerator};

const CHUNK_WIDTH: i32 = 16;
const ENTITY_Y: f64 = 64.0;
const BLOCK_CENTER: f64 = 0.5;
const WORLD_HALF_SPAN_CHUNKS: i32 = 50;
const VIEW_DISTANCE: u8 = 10;
const BATCH_CHUNK_COUNT: usize = 9;

#[derive(Default)]
struct BenchConnection {
    closed: AtomicBool,
}

impl NetworkConnection for BenchConnection {
    fn compression(&self) -> Option<CompressionInfo> {
        None
    }

    fn send_encoded(&self, _packet: EncodedPacket) {}

    fn send_encoded_bundle(&self, _packets: Vec<EncodedPacket>) {}

    fn disconnect_with_reason(&self, _reason: TextComponent) {
        self.close();
    }

    fn tick(&self) {}

    fn latency(&self) -> i32 {
        0
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Release);
    }

    fn closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }
}

#[derive(Clone, Copy)]
enum FixtureKind {
    Indexed,
    Baseline,
}

/// A tracker and a single player at the origin. Both variants use the same setup.
pub struct EntityTrackerFixture {
    kind: FixtureKind,
    tracker: EntityTracker,
    player: Arc<Player>,
    view: PlayerChunkView,
    view_chunks: Vec<ChunkPos>,
    batches: Vec<Vec<ChunkPos>>,
    next_batch: Cell<usize>,
    _entities: Vec<SharedEntity>,
}

impl EntityTrackerFixture {
    /// Compare trackers across a 100×100 chunk area.
    #[must_use]
    pub fn distributed(count: usize) -> [(&'static str, Self); 2] {
        let [indexed, baseline] = Self::pair(count, WORLD_HALF_SPAN_CHUNKS);
        [("optimized", indexed), ("baseline", baseline)]
    }

    /// Compare trackers with all entities in the four chunks around the player.
    #[must_use]
    pub fn dense(count: usize) -> [(&'static str, Self); 2] {
        let [indexed, baseline] = Self::pair(count, 1);
        [("dense_indexed", indexed), ("dense_baseline", baseline)]
    }

    fn pair(count: usize, half_span: i32) -> [Self; 2] {
        let mut indexed = Self::build(count, FixtureKind::Indexed, half_span);
        let mut baseline = Self::build(count, FixtureKind::Baseline, half_span);
        let expected = baseline.visible_entities();
        assert!(!expected.is_empty(), "fixture needs visible entities");
        assert_eq!(indexed.visible_entities(), expected);
        let visible: FxHashSet<_> = expected.values().copied().collect();
        for fixture in [&mut indexed, &mut baseline] {
            fixture.leave_world();
            assert!(fixture.visible_entities().is_empty());
            // Only time batches that restore at least one visible entity.
            fixture.batches = fixture
                .view_chunks
                .chunks(BATCH_CHUNK_COUNT)
                .filter(|batch| batch.iter().any(|pos| visible.contains(pos)))
                .map(<[ChunkPos]>::to_vec)
                .collect();
            for _ in &fixture.batches {
                fixture.prepare_batch_spawn();
                assert!(fixture.visible_entities().len() < expected.len());
                fixture.refresh_player();
                assert_eq!(fixture.visible_entities(), expected);
            }
        }
        [indexed, baseline]
    }

    fn visible_entities(&self) -> FxHashMap<i32, ChunkPos> {
        let mut visible = FxHashMap::default();
        self.tracker.entities.iter_sync(|id, tracked| {
            if !tracked.seen_by.read().is_empty() {
                visible.insert(*id, tracked.registered_chunk);
            }
            true
        });
        visible
    }

    fn build_player() -> Arc<Player> {
        init_globals();

        let runtime = Arc::new(
            Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("benchmark runtime should build"),
        );
        let generation_pool = Arc::new(
            rayon::ThreadPoolBuilder::new()
                .num_threads(1)
                .build()
                .expect("benchmark generation pool should build"),
        );
        let dimension_type = &vanilla_dimension_types::OVERWORLD;
        let generator = Arc::new(ChunkGeneratorType::Empty(EmptyChunkGenerator::new()));
        let generator_config = toml::Value::Table(Map::new());
        let generation_settings = WorldGenerationSettings::from_generator_config(
            Identifier::vanilla_static("empty"),
            &generator_config,
            dimension_type.key.clone(),
            dimension_type.min_y,
            dimension_type.height,
        );
        let world = runtime
            .block_on(World::new_with_config(
                Arc::clone(&runtime),
                Identifier::vanilla_static("bench_entity_tracker"),
                dimension_type,
                0,
                WorldConfig {
                    damage_history: Arc::new(DamageHistory::default()),
                    game_time_source: GameTimeSource::Primary,
                    storage: WorldStorageConfig::RamOnly,
                    level_data_path: None,
                    generator,
                    generation_settings,
                    view_distance: VIEW_DISTANCE,
                    simulation_distance: VIEW_DISTANCE,
                    max_chained_neighbor_updates: 1_000_000,
                    compression: None,
                    is_flat: false,
                    sea_level: OverworldNoiseSettings::SEA_LEVEL,
                    default_gamemode: GameType::Survival,
                    difficulty: Difficulty::Normal,
                },
                generation_pool,
            ))
            .expect("benchmark world should initialize");

        let config = Arc::new(RuntimeConfig {
            view_distance: VIEW_DISTANCE,
            simulation_distance: VIEW_DISTANCE,
            ..RuntimeConfig::default()
        });
        let session = Arc::new(PlayerSession::new(
            config.chat_spam_threshold_seconds,
            config.command_spam_threshold_seconds,
            ClientInformation::default(),
        ));
        let player = Player::new(
            GameProfile::new(Uuid::from_u128(1), "BenchPlayer".to_owned(), Vec::new())
                .expect("benchmark profile should be valid"),
            Arc::new(PlayerConnection::Other(
                Box::new(BenchConnection::default()),
            )),
            Arc::clone(&session),
            world,
            Weak::new(),
            config,
            1,
        );
        assert!(session.bind_initial_player(&player));
        player
    }

    fn build(entity_count: usize, kind: FixtureKind, half_span: i32) -> Self {
        let player = Self::build_player();
        let view = PlayerChunkView::new(ChunkPos::new(0, 0), VIEW_DISTANCE);
        let mut view_chunks = Vec::new();
        view.for_each(|pos| view_chunks.push(pos));
        let tracker = EntityTracker::new();
        let span = half_span * 2;
        let mut entities = Vec::with_capacity(entity_count);
        for index in 0..entity_count {
            let id = i32::try_from(index + 2).expect("entity id fits in i32");
            let hash = (index as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
            let chunk_x = ((hash >> 32) as i32).rem_euclid(span) - half_span;
            let chunk_z = ((hash >> 16) as i32).rem_euclid(span) - half_span;
            let entity = BenchEntity::shared(
                id,
                DVec3::new(
                    f64::from(chunk_x * CHUNK_WIDTH) + BLOCK_CENTER,
                    ENTITY_Y,
                    f64::from(chunk_z * CHUNK_WIDTH) + BLOCK_CENTER,
                ),
            );
            tracker.add(&entity, |_| Vec::new(), |_| None);
            entities.push(entity);
        }

        if matches!(kind, FixtureKind::Baseline) {
            tracker.entities_by_chunk.write().clear();
        }
        let fixture = Self {
            kind,
            tracker,
            player,
            view,
            view_chunks,
            batches: Vec::new(),
            next_batch: Cell::new(0),
            _entities: entities,
        };
        fixture.send_view_except(&[]);
        fixture.refresh_player();

        fixture
    }

    fn send_view_except(&self, excluded: &[ChunkPos]) {
        let sent = self
            .view_chunks
            .iter()
            .copied()
            .filter(|pos| !excluded.contains(pos))
            .collect();
        self.player
            .chunk_sender()
            .lock()
            .replace_sent_chunks_for_bench(sent);
    }

    /// Refresh visibility with the snapshot cost of the corresponding implementation.
    pub fn refresh_player(&self) {
        let sent = self.player.chunk_sender().lock().sent_chunks_snapshot();
        match self.kind {
            FixtureKind::Indexed => {
                self.tracker
                    .update_player_with_sent_chunks(&self.player, &self.view, &sent);
            }
            FixtureKind::Baseline => {
                let sent = sent.as_ref().clone();
                self.tracker
                    .baseline_update_player_full_scan(&self.player, &self.view, |pos| {
                        sent.contains(&pos)
                    });
            }
        }
    }

    /// Remove all pairings for this player.
    pub fn leave_world(&self) {
        match self.kind {
            FixtureKind::Indexed => self.tracker.on_player_leave(&self.player),
            FixtureKind::Baseline => self
                .tracker
                .baseline_on_player_leave_full_scan(&self.player),
        }
    }

    /// Restore visibility outside the next batch before timing the newly sent chunks.
    pub fn prepare_batch_spawn(&self) {
        let index = self.next_batch.get();
        self.next_batch.set((index + 1) % self.batches.len());
        self.leave_world();
        self.send_view_except(&self.batches[index]);
        self.refresh_player();
        self.send_view_except(&[]);
    }
}

mod baseline;
