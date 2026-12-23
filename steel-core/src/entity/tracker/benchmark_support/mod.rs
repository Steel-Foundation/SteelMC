//! Fixtures for benchmarking [`EntityTracker`] player visibility refreshes and leave
//! cleanup, in a reproducible before/after setup.
//!
//! Each benchmark runs two fixture kinds in the same Criterion binary:
//!
//! - [`EntityTrackerFixture::distributed`] maintains the spatial (`entities_by_chunk`)
//!   and reverse-player (`player_seen_entities`) indexes and is driven through the
//!   indexed tracker methods (the optimized side).
//! - [`EntityTrackerFixture::baseline_distributed`] reproduces the pre-index HEAD
//!   state: entities are inserted without index maintenance and only the `baseline_*`
//!   methods may drive it (see `baseline`). The baseline therefore never pays index
//!   maintenance, and its unpopulated indexes cannot skew its setups.
//!
//! The two kinds must never be mixed on one fixture: the baseline routines deliberately
//! do not maintain the indexes, so indexed methods would read stale state.

use std::cell::Cell;
use std::sync::{
    Arc, Weak,
    atomic::{AtomicBool, Ordering},
};

use glam::DVec3;
use rustc_hash::FxHashSet;
use text_components::TextComponent;
use tokio::runtime::Builder;
use toml::map::Map;
use uuid::Uuid;

use steel_protocol::packet_traits::{CompressionInfo, EncodedPacket};
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::{vanilla_dimension_types, vanilla_entities};
use steel_utils::types::{Difficulty, GameType};
use steel_utils::{ChunkPos, Identifier};
use steel_worldgen::density_functions::overworld::OverworldNoiseSettings;

use super::EntityTracker;
use crate::bootstrap::init_globals;
use crate::chunk::player_chunk_view::PlayerChunkView;
use crate::config::RuntimeConfig;
use crate::entity::damage::DamageHistory;
use crate::entity::layer::EntityLayer;
use crate::entity::{Entity, EntityBase, EntityProps, EntityTable, SharedEntity, WeakSelf};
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

struct BenchEntity {
    base: EntityBase,
}

impl BenchEntity {
    fn shared(id: i32, position: DVec3) -> SharedEntity {
        WeakSelf::build(|this| Self {
            base: EntityBase::with_uuid(
                id,
                Uuid::from_u128(u128::try_from(id).expect("positive benchmark entity id") + 1),
                position,
                vanilla_entities::ITEM.dimensions,
                Weak::new(),
                this,
            ),
        })
    }
}

// SAFETY: The key is unique to this benchmark-only type.
unsafe impl steel_utils::DowncastType for BenchEntity {
    const TYPE_KEY: steel_utils::DowncastTypeKey =
        steel_utils::DowncastTypeKey::new("steel:bench/entity_tracker/BenchEntity");
}

impl Entity for BenchEntity {
    fn base(&self) -> &EntityBase {
        &self.base
    }

    fn entity_type(&self) -> EntityTypeRef {
        &vanilla_entities::ITEM
    }
}

impl EntityTable for BenchEntity {
    type Layer = EntityLayer;
    const ENTITY: EntityProps<Self> = EntityProps::new();
}

/// Which tracker algorithms a fixture is built and driven with.
#[derive(Clone, Copy)]
enum FixtureKind {
    /// Indexed tracker methods, maintaining the spatial and reverse-player indexes.
    Indexed,
    /// HEAD full-scan reproductions, without any index maintenance.
    Baseline,
}

/// Deterministic fixture holding a populated [`EntityTracker`] and a player at the origin.
///
/// Construct through [`EntityTrackerFixture::distributed`] (indexed) or
/// [`EntityTrackerFixture::baseline_distributed`] (HEAD baseline) and drive it only
/// through the matching method family.
pub struct EntityTrackerFixture {
    tracker: EntityTracker,
    player: Arc<Player>,
    view: PlayerChunkView,
    /// Every chunk of the player's view, in deterministic iteration order.
    view_chunks: Vec<ChunkPos>,
    /// Rotation of newly-sent chunk batches for the post-batch benchmark.
    batches: Vec<Vec<ChunkPos>>,
    /// Next batch to send; setup rotates it so consecutive measured iterations use
    /// different batches until the rotation wraps.
    next_batch: Cell<usize>,
    _entities: Vec<SharedEntity>,
}

impl EntityTrackerFixture {
    /// Builds an indexed tracker populated with `entity_count` entities distributed across a
    /// 100x100-chunk area and warms the player's initial tracking state.
    ///
    /// # Panics
    ///
    /// Panics if `entity_count` exceeds `i32::MAX` or the benchmark world fails to initialize.
    #[must_use]
    pub fn distributed(entity_count: usize) -> Self {
        Self::build(entity_count, FixtureKind::Indexed, WORLD_HALF_SPAN_CHUNKS)
    }

    /// Builds a baseline fixture reproducing the pre-index HEAD tracker state: entities
    /// are inserted without index maintenance and the initial tracking state is warmed
    /// with the HEAD full-scan refresh. Only drive it through `baseline_*` methods.
    ///
    /// # Panics
    ///
    /// Panics if `entity_count` exceeds `i32::MAX` or the benchmark world fails to initialize.
    #[must_use]
    pub fn baseline_distributed(entity_count: usize) -> Self {
        Self::build(entity_count, FixtureKind::Baseline, WORLD_HALF_SPAN_CHUNKS)
    }

    /// Builds both trackers with all entities in the four chunks around the player.
    #[must_use]
    pub fn dense_pair(entity_count: usize) -> (Self, Self) {
        (
            Self::build(entity_count, FixtureKind::Indexed, 1),
            Self::build(entity_count, FixtureKind::Baseline, 1),
        )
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
        // Mark every chunk in view as sent.
        player
            .chunk_sender()
            .lock()
            .replace_sent_chunks_for_bench(view_chunks.iter().copied().collect());

        let batches: Vec<Vec<ChunkPos>> = view_chunks
            .chunks(BATCH_CHUNK_COUNT)
            .map(<[ChunkPos]>::to_vec)
            .collect();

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
            match kind {
                FixtureKind::Indexed => {
                    tracker.add(&entity, |_| Vec::new(), |_| None);
                }
                FixtureKind::Baseline => {
                    tracker.baseline_add(&entity, |_| Vec::new(), |_| None);
                }
            }
            entities.push(entity);
        }

        let fixture = Self {
            tracker,
            player,
            view,
            view_chunks,
            batches,
            next_batch: Cell::new(0),
            _entities: entities,
        };
        // Warm initial seen_by pairings so steady-state refreshes match live movement.
        match kind {
            FixtureKind::Indexed => {
                fixture.refresh_player();
            }
            FixtureKind::Baseline => {
                fixture.baseline_refresh_player();
            }
        }
        fixture
    }

    /// Snapshot of the player's sent chunks for the optimized paths: the O(1)
    /// copy-on-write `Arc` snapshot the indexed call sites take.
    fn sent_chunks(&self) -> Arc<FxHashSet<ChunkPos>> {
        self.player.chunk_sender().lock().sent_chunks_snapshot()
    }

    /// Snapshot of the player's sent chunks for the baseline paths: HEAD's
    /// `sent_chunks_snapshot` deep-cloned the set on every call, and the baseline
    /// must pay that copy cost inside the measured routine, like every HEAD call
    /// site did before invoking the full-scan refresh.
    fn baseline_sent_chunks(&self) -> FxHashSet<ChunkPos> {
        self.player
            .chunk_sender()
            .lock()
            .sent_chunks_snapshot()
            .as_ref()
            .clone()
    }

    fn replace_sent_chunks(&self, sent: FxHashSet<ChunkPos>) {
        self.player
            .chunk_sender()
            .lock()
            .replace_sent_chunks_for_bench(sent);
    }

    fn all_view_chunks(&self) -> FxHashSet<ChunkPos> {
        self.view_chunks.iter().copied().collect()
    }

    fn view_chunks_outside(&self, excluded: &[ChunkPos]) -> FxHashSet<ChunkPos> {
        self.view_chunks
            .iter()
            .copied()
            .filter(|chunk| !excluded.contains(chunk))
            .collect()
    }

    /// Returns the next chunk batch in the rotation, advancing the rotation so
    /// consecutive measured iterations use different batches until the rotation wraps.
    fn rotate_batch(&self) -> Vec<ChunkPos> {
        let index = self.next_batch.get();
        self.next_batch.set((index + 1) % self.batches.len());
        self.batches[index].clone()
    }

    /// Runs the player-movement tracker refresh path (steady state).
    pub fn refresh_player(&self) {
        let sent_chunks = self.sent_chunks();
        self.tracker
            .update_player_with_sent_chunks(&self.player, &self.view, &sent_chunks);
    }

    /// Runs `on_player_leave` and returns the number of entities left tracked.
    #[must_use]
    pub fn leave_world(&self) -> usize {
        self.tracker.on_player_leave(&self.player);
        self.tracker.count()
    }

    /// Unmeasured setup for the post-batch benchmark: rotates to the next chunk batch,
    /// clears the player's pairings, and re-warms visibility with the batch chunks still
    /// unsent, so the measured refresh performs real spawns instead of no-ops.
    pub fn prepare_batch_spawn(&self) {
        let batch = self.rotate_batch();
        self.tracker.on_player_leave(&self.player);
        self.replace_sent_chunks(self.view_chunks_outside(&batch));
        self.refresh_player();
        self.replace_sent_chunks(self.all_view_chunks());
    }

    /// Measured post-batch refresh after [`EntityTrackerFixture::prepare_batch_spawn`]
    /// reset the batch's visibility. Like HEAD, this re-evaluates every candidate in
    /// the sent view plus already-seen entities, not only entities in the new batch.
    pub fn refresh_after_chunk_batch(&self) {
        let sent_chunks = self.sent_chunks();
        self.tracker
            .update_player_with_sent_chunks(&self.player, &self.view, &sent_chunks);
    }

    /// Runs the HEAD full-scan player-movement refresh (steady state), including the
    /// deep-cloned sent-chunk snapshot every HEAD call site took before the scan.
    pub fn baseline_refresh_player(&self) {
        let sent_chunks = self.baseline_sent_chunks();
        self.tracker
            .baseline_update_player_full_scan(&self.player, &self.view, |chunk| {
                sent_chunks.contains(&chunk)
            });
    }

    /// Runs the HEAD full-scan `on_player_leave` and returns the tracked entity count.
    #[must_use]
    pub fn baseline_leave_world(&self) -> usize {
        self.tracker
            .baseline_on_player_leave_full_scan(&self.player);
        self.tracker.count()
    }

    /// Unmeasured setup mirroring [`EntityTrackerFixture::prepare_batch_spawn`] with the
    /// HEAD full-scan routines, so the measured HEAD post-batch refresh (which re-ran
    /// the full scan after every committed batch) performs real spawns.
    pub fn baseline_prepare_batch_spawn(&self) {
        let batch = self.rotate_batch();
        self.tracker
            .baseline_on_player_leave_full_scan(&self.player);
        self.replace_sent_chunks(self.view_chunks_outside(&batch));
        self.baseline_refresh_player();
        self.replace_sent_chunks(self.all_view_chunks());
    }
}

mod baseline;
