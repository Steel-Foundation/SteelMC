//! This module contains the `World` struct, which represents a world.

use std::{
    io, mem,
    ops::ControlFlow,
    path::Path,
    sync::{
        Arc, LazyLock, Weak,
        atomic::{AtomicBool, AtomicI8, AtomicU64, Ordering},
    },
    time::Duration,
};

use glam::DVec3;
use rustc_hash::{FxHashMap, FxHashSet};
use simdnbt::owned::NbtCompound;
use tokio::{runtime::Runtime, time::Instant};

use steel_protocol::packets::game::{
    CBlockDestruction, CChangeDifficulty, CGameEvent, CInitializeBorder, CLevelEvent,
    CLevelParticles, CPlayerChat, CSetBorderCenter, CSetBorderLerpSize, CSetBorderSize,
    CSetBorderWarningDelay, CSetBorderWarningDistance, CSetEntityData, CSetEntityLink,
    CSetEquipment, CSound, CSystemChat, CUpdateAttributes, GameEventType, RandomizationType,
    SoundSource,
};
use steel_protocol::utils::ConnectionProtocol;
use steel_protocol::{
    packet_traits::{ClientPacket, CompressionInfo, EncodedPacket},
    packets::game::CSetTime,
};
use steel_registry::biome::{BiomeRef, TemperatureModifier};
use steel_registry::blocks::block_state_ext::BlockStateExt;
use steel_registry::blocks::properties::{Axis, BlockStateProperties, Direction};
use steel_registry::blocks::shapes::{
    BooleanOp, OffsetVoxelShape, SupportType, VoxelShape, is_offset_face_full, is_shape_full_block,
    join_is_not_empty,
};
use steel_registry::fluid::{FluidRef, FluidState};
use steel_registry::game_events::GameEventRef;
use steel_registry::game_rules::{ErasedGameRuleRef, GameRule, GameRuleValue, GameRuleValueType};
use steel_registry::item_stack::ItemStack;
use steel_registry::level_events;
use steel_registry::particle_type::ParticleData;
use steel_registry::sound_event::SoundEventRef;
use steel_registry::vanilla_game_rules::{BLOCK_DROPS, GLOBAL_SOUND_EVENTS, RANDOM_TICK_SPEED};
use steel_registry::{
    REGISTRY, RegistryEntry, RegistryExt, dimension_type::DimensionTypeRef, poi::PoiTypeRef,
};
use steel_registry::{block_entity_type::BlockEntityTypeRef, vanilla_dimension_types};
use steel_registry::{
    blocks::BlockRef, vanilla_game_rules::ADVANCE_TIME, vanilla_game_rules::ADVANCE_WEATHER,
};
use steel_registry::{vanilla_blocks, vanilla_entities, vanilla_game_events, vanilla_poi_types};
use steel_utils::block_util::FoundRectangle;
use steel_utils::saved_data::{SavedDataManager, names as saved_data_names};
use steel_utils::{
    BlockLocalAabb, BlockPos, BlockStateId, ChunkPos, Identifier, PackedBlockPos, SectionPos,
    WorldAabb,
    types::{Difficulty, GameType, UpdateFlags},
};
use steel_utils::{
    Downcast as _,
    locks::{AsyncMutex, AsyncNotify, SyncMutex, SyncRwLock},
    random::{Random as _, RandomSource, legacy_random::LegacyRandom},
};
use steel_worldgen::{biomes::obfuscate_biome_seed, noise::PerlinSimplexNoise};

use crate::chunk::chunk_map::CapturedChunkSaves;
use crate::chunk::chunk_ticket_storage::ChunkTicketStorage;
use crate::chunk::full_chunk::{FullChunkBlockSetResult, FullChunkRef};
use crate::chunk::gameplay_chunk_lookup_cache::GameplayChunkLookupCacheScope;
use crate::chunk::light::{
    LightLayer, LightSectionEmptinessChange, MAX_LIGHT_LEVEL, has_different_light_properties,
};
use crate::chunk::status::ChunkStatus;
use crate::entity::EntityMethods as _;
use crate::entity::ai::path::PathTypeCache;
use crate::entity::damage::DamageHistory;
use crate::loot::{LootContext, LootLifecycle, RandomStream, random_sequences::RandomSequences};
use crate::maps::MapStorage;
use crate::poi::OccupationStatus;
use crate::portal::WorldChangeRequest;
use crate::save::{SaveDurability, SaveOutcome};
use crate::server::jobs::ServerJobQueue;
use crate::world::game_event::{
    GameEventContext, GameEventDispatcher, GameEventListenerCount, GameEventListenerStorage,
    SharedGameEventListener,
};
use crate::{
    ChunkMap,
    behavior::{BLOCK_BEHAVIORS, BlockCollisionContext, BlockLootContext, FLUID_BEHAVIORS},
    block_entity::{BlockEntity, SharedBlockEntity, entities::EndGatewayBlockEntity},
    chunk::{heightmap::HeightmapType, player_chunk_view::PlayerChunkView},
    chunk_saver::{ChunkStorage, PersistentEntity, RamOnlyStorage, RegionManager},
    entity::{
        AddEntityError, Entity, EntityChangeSenders, EntityChunkCallback, EntityChunkSaveAction,
        EntityLifecycleChanges, EntityMovementSyncPacket, EntityOwnership, EntityTracker,
        EntityVisibility, Living, MobEffectSyncPacket, NullEntityCallback, PartEntity,
        RemovalReason, SharedEntity, WorldEntityManager,
        entities::{ExperienceOrbEntity, ItemEntity},
        entity_loot_ref,
        persistence::EntityColumnStorage,
    },
    fluid::{FluidStateExt as _, fluid_state_to_block},
    level_data::{
        GameTime, GameTimeSource, LevelDataManager, RespawnData, WorldGenerationSettings,
    },
    player::{Player, connection::NetworkConnection},
    poi::{PoiStorage, PointOfInterestStorage, persistence::PersistentPoiColumn},
};
use crate::{chunk::chunk_map::ChunkMapGameTickTimings, world::weather::Weather};

mod block_entity_ticker;
mod block_event;
mod block_region;
mod block_updates;
mod border;
mod broadcasts;
pub(crate) mod clock;
mod difficulty;
mod domain_entity_directory;
mod entity_management;
mod environment;
mod events;
pub mod explosion;
/// Vanilla game-event contexts, listeners, and dispatch storage.
pub mod game_event;
mod level_effects;
mod level_reader;
mod player_index;
pub(crate) mod player_spawn_finder;
mod portals;
mod properties;
mod raycast;
mod redstone;
mod signal_getter;
mod sleep;
mod sleep_status;
mod spawn;
pub mod tick_scheduler;
mod weather;
mod world_entities;

#[cfg(test)]
mod entity_persistence_tests;
#[cfg(test)]
mod tests;

pub use crate::config::WorldStorageConfig;
use crate::worldgen::biome_zoom::fuzzed_biome_quart_position;
use crate::worldgen::{ChunkGenerator, ChunkGeneratorType};
use block_event::BlockEventQueue;
pub(crate) use block_region::{BlockRegionBounds, BlockRegionRead, MAX_BLOCK_REGION_WORKSET_SLOTS};
use block_updates::CollectingNeighborUpdater;
pub use border::WorldBorderError;
pub(crate) use border::{MAX_CENTER_COORDINATE, MAX_SIZE};
use border::{WorldBorder, WorldBorderSnapshot};
pub use difficulty::DifficultyInstance;
pub(crate) use domain_entity_directory::DomainEntityDirectory;
#[cfg(test)]
use entity_management::nearest_player_distance_in_range;
use entity_management::{EntityLoadQueue, NavigatingMobTracker};
pub use explosion::{
    BlockInteraction, DefaultExplosionDamageCalculator, EntityBasedExplosionDamageCalculator,
    Explosion, ExplosionDamageCalculator, ExplosionInteraction, ExplosionOptions, ExplosionOutcome,
    SimpleExplosionDamageCalculator,
};
pub(crate) use explosion::{ExplosionBlockReader, ImmutableExplosionBlockCalculator};
#[cfg(test)]
use level_effects::sound_is_within_range;
pub use level_reader::{LevelAccessor, LevelReader, ScheduledTickAccess};
pub use player_index::{PlayerAreaMap, PlayerMap};
#[cfg(test)]
use portals::{
    closest_portal_candidate, nether_portal_creation_scan_origin, nether_portal_frame_offset_pos,
};
pub use raycast::{ClipBlockShape, ClipFluid, ClipHitResult, RaytraceAction};
#[cfg(test)]
pub(crate) use signal_getter::get_best_neighbor_signal;
pub use signal_getter::{SignalGetter, SignalQueryContext};
pub(crate) use signal_getter::{get_control_input_signal, get_signal, is_redstone_conductor};
pub use tick_scheduler::ScheduledTick;

const fn initialize_border_packet(snapshot: WorldBorderSnapshot) -> CInitializeBorder {
    CInitializeBorder {
        new_center_x: snapshot.center_x,
        new_center_z: snapshot.center_z,
        old_size: snapshot.old_size,
        new_size: snapshot.new_size,
        lerp_time: snapshot.lerp_time,
        new_absolute_max_size: snapshot.absolute_max_size,
        warning_blocks: snapshot.warning_blocks,
        warning_time: snapshot.warning_time,
    }
}

/// A world's live state captured together on the tick thread for `/save-all`.
///
/// Captured entity columns wait in the entity store until they are flushed.
pub(crate) struct CapturedWorldSave {
    pub(crate) chunks: CapturedChunkSaves,
    /// Whether every entity column could be captured.
    pub(crate) entities_complete: bool,
}

/// Timing information for a world game tick.
#[derive(Debug)]
pub struct WorldGameTickTimings {
    /// Total time for this world's tick.
    pub elapsed: Duration,
    /// Chunk map game tick timings.
    pub chunk_map: ChunkMapGameTickTimings,
    /// Time spent ticking entities.
    pub entity_tick: Duration,
}

/// Result of replacing a block only when its current state still matches a prior read.
#[must_use]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConditionalBlockSetResult {
    /// The expected state was claimed and replaced.
    Changed,
    /// The expected state already equals the requested state, so no callbacks ran.
    Unchanged,
    /// The current state did not match the caller's expected state.
    Stale(BlockStateId),
    /// The position is invalid, the chunk is unavailable, or the update limit was exhausted.
    Unavailable,
}

/// Configuration for creating a new world.
#[derive(Clone)]
pub struct WorldConfig {
    /// Server-owned history; the caller retains it while the world runs.
    pub damage_history: Arc<DamageHistory>,
    /// Domain game-time authority, bound during construction.
    pub game_time_source: GameTimeSource,
    /// Storage configuration for chunk persistence.
    pub storage: WorldStorageConfig,
    /// Directory for level data. `None` means level data is ephemeral.
    pub level_data_path: Option<String>,
    /// World generator.
    pub generator: Arc<ChunkGeneratorType>,
    /// Generator metadata persisted for startup compatibility checks.
    pub generation_settings: WorldGenerationSettings,
    /// Server view distance (maximum chunk radius).
    pub view_distance: u8,
    /// Server simulation distance.
    pub simulation_distance: u8,
    /// Maximum queued neighbor-update tasks in one chained run; negative means unlimited.
    pub max_chained_neighbor_updates: i32,
    /// Compression settings for encoding broadcast packets.
    pub compression: Option<CompressionInfo>,
    /// Whether the world should be marked as flat in login/respawn packets.
    pub is_flat: bool,
    /// Sea level sent in login/respawn packets.
    pub sea_level: i32,
    /// Default game mode for first-visit player data.
    pub default_gamemode: GameType,
    /// Difficulty used when creating new level data.
    pub difficulty: Difficulty,
}

/// A struct that represents a world.
pub struct World {
    pub(crate) damage_history: Weak<DamageHistory>,
    /// The chunk map of the world.
    pub chunk_map: Arc<ChunkMap>,
    /// All players in the world with dual indexing by UUID and entity ID.
    pub players: PlayerMap,
    /// Spatial index for player proximity queries.
    pub player_area_map: PlayerAreaMap,
    /// Loaded world identifier (`domain:world`).
    pub key: Identifier,
    /// Vanilla dimension type for this loaded world.
    ///
    /// Vanilla often calls loaded worlds "dimensions". In Steel, `World` is the
    /// loaded world instance and `dimension_type` is the vanilla registry entry
    /// controlling height, skylight, ceiling, water evaporation, etc.
    pub dimension_type: DimensionTypeRef,
    /// Level data manager for persistent world state.
    pub level_data: SyncRwLock<LevelDataManager>,
    pub(crate) game_time: Arc<GameTime>,
    /// Per-world saved data storage.
    pub(crate) saved_data: SavedDataManager,
    pub(crate) random_sequences: SyncRwLock<Option<Arc<RandomSequences>>>,
    pub(crate) loot_random: Arc<RandomStream>,
    pub(crate) loot_lifecycle: SyncRwLock<Arc<LootLifecycle>>,
    pub(crate) maps: SyncRwLock<Arc<MapStorage>>,
    pub(crate) loot_jobs: SyncRwLock<Weak<ServerJobQueue>>,
    /// Runtime world border state.
    world_border: SyncMutex<WorldBorder>,
    /// Vanilla sleeping player counts for night-skip checks.
    sleep_status: SyncMutex<sleep_status::SleepStatus>,
    /// Server view distance (maximum chunk radius).
    pub view_distance: u8,
    /// Server simulation distance.
    pub simulation_distance: u8,
    /// Compression settings for encoding broadcast packets.
    pub compression: Option<CompressionInfo>,
    /// Whether the world should be marked as flat in login/respawn packets.
    pub is_flat: bool,
    /// Sea level sent in login/respawn packets.
    pub sea_level: i32,
    /// Default game mode for first-visit player data.
    default_gamemode: AtomicI8,
    /// Whether the tick rate is running normally (not frozen/paused).
    /// When false, movement validation checks are skipped.
    tick_runs_normally: AtomicBool,
    /// Whether vanilla's scheduled/chunk/block-event tick phase is active.
    handling_tick: AtomicBool,
    /// Ordered, duplicate-suppressing server block events awaiting execution.
    block_events: SyncMutex<BlockEventQueue>,
    /// Vanilla collecting neighbor updater shared by all live block mutations.
    neighbor_updater: CollectingNeighborUpdater,
    /// Central runtime entity ownership and lookup.
    entity_manager: WorldEntityManager,
    /// Dedicated region store for runtime entity columns.
    pub entity_store: Arc<EntityColumnStorage>,
    /// Entity columns waiting to be read from disk.
    entity_load_queue: SyncMutex<EntityLoadQueue>,
    /// Completed async entity column loads waiting to be drained on the tick thread.
    pending_entity_loads: SyncMutex<Vec<(ChunkPos, Vec<PersistentEntity>)>>,
    /// Signals `save_all_entities` whenever an async entity load pushes to `pending_entity_loads`.
    entity_load_notify: AsyncNotify,
    domain_entity_directory: SyncRwLock<Option<Arc<DomainEntityDirectory>>>,
    /// World-global ordered block-entity ticker phase.
    block_entity_tickers: block_entity_ticker::WorldBlockEntityTickers,
    /// Physical entries retained by this world's chunk-owned game-event registries.
    game_event_listener_count: Arc<GameEventListenerCount>,
    /// Entity tracker for managing which players can see which entities.
    entity_tracker: EntityTracker,
    /// Runtime IDs for pathfinder mobs currently visible to the active world.
    navigating_mobs: NavigatingMobTracker,
    /// Block path types shared by every mob pathfinding in this world.
    pub(crate) path_type_cache: SyncMutex<PathTypeCache>,
    /// Weather Data needed for animating starting and stopping of rain clientside
    pub weather: SyncMutex<Weather>,
    /// Per-level recent toggle history used by vanilla redstone-torch burnout.
    redstone_torch_toggles: SyncMutex<redstone::RedstoneTorchToggleTracker>,
    /// World registration and sparse head index for chunk-owned scheduled ticks.
    scheduled_ticks: tick_scheduler::WorldTickScheduler,
    /// Published block batch used by `willTickThisTick` queries during callbacks.
    scheduled_block_ticks_this_tick:
        SyncMutex<Option<Arc<tick_scheduler::ScheduledTickRunBatch<BlockRef>>>>,
    /// Published fluid batch used by `willTickThisTick` queries during callbacks.
    scheduled_fluid_ticks_this_tick:
        SyncMutex<Option<Arc<tick_scheduler::ScheduledTickRunBatch<FluidRef>>>>,
    /// Point of interest storage for efficient spatial queries of special blocks.
    pub poi_storage: SyncMutex<PointOfInterestStorage>,
    /// Persistent POI columns, stored independently from chunks.
    pub poi_store: PoiStorage,
    /// Serializes POI column writes so the newest snapshot always wins.
    poi_save_lock: AsyncMutex<()>,
    /// World-change requests queued by world-local ticks for server safe-point processing.
    pending_world_changes: SyncMutex<Vec<(SharedEntity, WorldChangeRequest)>>,
    /// Live multipart sub-entities by session ID (vanilla `ServerLevel.dragonParts`), kept
    /// out of the entity manager.
    entity_parts: SyncMutex<FxHashMap<i32, Arc<dyn PartEntity>>>,
}

fn create_world_storage(
    config: &WorldConfig,
) -> io::Result<(Arc<ChunkStorage>, PoiStorage, Arc<EntityColumnStorage>)> {
    let storage = match &config.storage {
        WorldStorageConfig::Disk { path } => {
            Arc::new(ChunkStorage::Disk(RegionManager::new(path.clone())))
        }
        WorldStorageConfig::RamOnly => {
            Arc::new(ChunkStorage::RamOnly(RamOnlyStorage::empty_world()))
        }
    };
    let (poi_store, entity_store) = match &config.storage {
        WorldStorageConfig::Disk { .. } => {
            let Some(level_data_path) = config.level_data_path.as_deref() else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "disk-backed worlds require a level data directory for POI and entity storage",
                ));
            };
            let base = Path::new(level_data_path);
            (
                PoiStorage::disk(base.join("poi")),
                Arc::new(EntityColumnStorage::disk(base.join("entities"))),
            )
        }
        WorldStorageConfig::RamOnly => (
            PoiStorage::ram_only(),
            Arc::new(EntityColumnStorage::ram_only()),
        ),
    };
    Ok((storage, poi_store, entity_store))
}

impl World {
    /// Creates a new world with custom configuration.
    ///
    /// This allows specifying storage backend (disk or RAM-only) and other options.
    /// Uses `Arc::new_cyclic` to create a cyclic reference between
    /// the World and its `ChunkMap`'s `WorldGenContext`.
    ///
    /// # Arguments
    /// * `chunk_runtime` - The Tokio runtime for chunk operations
    /// * `dimension_type` - Vanilla dimension type (overworld, nether, end)
    /// * `seed` - The world seed
    /// * `config` - World configuration including storage options
    pub async fn new_with_config(
        chunk_runtime: Arc<Runtime>,
        key: Identifier,
        dimension_type: DimensionTypeRef,
        seed: i64,
        config: WorldConfig,
        generation_pool: Arc<rayon::ThreadPool>,
    ) -> io::Result<Arc<Self>> {
        let chunk_encoding_pool = Arc::clone(&generation_pool);
        Self::new_with_config_and_encoding_pool(
            chunk_runtime,
            key,
            dimension_type,
            seed,
            config,
            generation_pool,
            chunk_encoding_pool,
        )
        .await
    }

    pub(crate) async fn new_with_config_and_encoding_pool(
        chunk_runtime: Arc<Runtime>,
        key: Identifier,
        dimension_type: DimensionTypeRef,
        seed: i64,
        config: WorldConfig,
        generation_pool: Arc<rayon::ThreadPool>,
        chunk_encoding_pool: Arc<rayon::ThreadPool>,
    ) -> io::Result<Arc<Self>> {
        // Create storage backend based on config
        let (storage, poi_store, entity_store) = create_world_storage(&config)?;

        // Create or skip level data based on config

        let path = config.level_data_path.as_deref().map(Path::new);
        let saved_data = SavedDataManager::new(path);
        let mut level_data = LevelDataManager::new(
            path,
            seed,
            config.difficulty,
            config.generation_settings,
            config.game_time_source,
        )
        .await?;
        if level_data.is_dirty() {
            level_data.save().await?;
        }
        let ticket_storage = ChunkTicketStorage::load(&saved_data, &key).await;
        let world_border = WorldBorder::new(level_data.data().world_border)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        // let generator = Arc::new(ChunkGeneratorType::Flat(FlatChunkGenerator::new(
        //     REGISTRY
        //         .blocks
        //         .get_default_state_id(vanilla_blocks::BEDROCK), // Bedrock
        //     REGISTRY.blocks.get_default_state_id(vanilla_blocks::DIRT), // Dirt
        //     REGISTRY
        //         .blocks
        //         .get_default_state_id(vanilla_blocks::GRASS_BLOCK), // Grass Block
        // )));

        let mut weather = Weather::default();
        if level_data.is_raining() {
            weather.rain_level = 1.0;
            if level_data.is_thundering() {
                weather.thunder_level = 1.0;
            }
        }

        Ok(Arc::new_cyclic(|weak_self: &Weak<World>| {
            let chunk_map = ChunkMap::new_with_storage_and_ticket_storage(
                chunk_runtime,
                Weak::clone(weak_self),
                dimension_type,
                config.sea_level,
                storage,
                config.generator,
                generation_pool,
                chunk_encoding_pool,
                config.view_distance,
                config.simulation_distance,
                ticket_storage,
            );
            chunk_map.start_generation_scheduler();

            Self {
                damage_history: Arc::downgrade(&config.damage_history),
                chunk_map,
                players: PlayerMap::new(),
                player_area_map: PlayerAreaMap::new(),
                key,
                dimension_type,
                game_time: level_data.game_time_handle(),
                level_data: SyncRwLock::new(level_data),
                saved_data,
                random_sequences: SyncRwLock::new(None),
                loot_random: Arc::new(RandomStream::new(
                    RandomSource::Legacy(LegacyRandom::from_seed(rand::random())),
                    Arc::new(AtomicU64::new(0)),
                )),
                loot_lifecycle: SyncRwLock::new(Arc::new(LootLifecycle::default())),
                maps: SyncRwLock::new(Arc::new(MapStorage::default())),
                loot_jobs: SyncRwLock::new(Weak::new()),
                world_border: SyncMutex::new(world_border),
                sleep_status: SyncMutex::new(sleep_status::SleepStatus::default()),
                view_distance: config.view_distance,
                simulation_distance: config.simulation_distance,
                compression: config.compression,
                is_flat: config.is_flat,
                sea_level: config.sea_level,
                default_gamemode: AtomicI8::new(config.default_gamemode.into()),
                tick_runs_normally: AtomicBool::new(true),
                handling_tick: AtomicBool::new(false),
                block_events: SyncMutex::new(BlockEventQueue::default()),
                neighbor_updater: CollectingNeighborUpdater::new(
                    config.max_chained_neighbor_updates,
                ),
                entity_manager: WorldEntityManager::new(),
                entity_store,
                entity_load_queue: SyncMutex::new(EntityLoadQueue::default()),
                pending_entity_loads: SyncMutex::new(Vec::new()),
                entity_load_notify: AsyncNotify::new(),
                domain_entity_directory: SyncRwLock::new(None),
                block_entity_tickers: block_entity_ticker::WorldBlockEntityTickers::new(),
                game_event_listener_count: GameEventListenerCount::shared(),
                entity_tracker: EntityTracker::new(),
                navigating_mobs: NavigatingMobTracker::new(),
                path_type_cache: SyncMutex::new(PathTypeCache::new()),
                weather: SyncMutex::new(weather),
                redstone_torch_toggles: SyncMutex::new(
                    redstone::RedstoneTorchToggleTracker::default(),
                ),
                scheduled_ticks: tick_scheduler::WorldTickScheduler::new(),
                scheduled_block_ticks_this_tick: SyncMutex::new(None),
                scheduled_fluid_ticks_this_tick: SyncMutex::new(None),
                poi_storage: SyncMutex::new(PointOfInterestStorage::new()),
                poi_store,
                poi_save_lock: AsyncMutex::new(()),
                pending_world_changes: SyncMutex::new(Vec::new()),
                entity_parts: SyncMutex::new(FxHashMap::default()),
            }
        }))
    }

    /// Persists level data without holding the level-data lock across disk I/O.
    pub async fn save_level_data(&self) -> io::Result<()> {
        self.sync_world_border_to_level_data();
        let snapshot = self.level_data.write().take_save_snapshot()?;
        let Some((revision, path, content)) = snapshot else {
            return Ok(());
        };
        LevelDataManager::write_save_snapshot(&path, &content).await?;
        self.level_data.write().mark_saved(revision);
        Ok(())
    }

    /// Saves all persistent state for this world while keeping region handles open.
    ///
    /// Intended for shutdown and direct tests where the game tick loop is not concurrently
    /// mutating entities.
    pub async fn save_all(self: &Arc<Self>, durability: SaveDurability) -> SaveOutcome {
        let key = &self.key;
        let mut outcome = self.save_level_data_and_tickets().await;

        let chunks = self.chunk_map.save_all_chunks(durability).await;
        outcome.record(format_args!("world {key} chunks"), chunks);

        let entities = self.save_all_entities(durability).await;
        if let Some(count) = outcome.record(format_args!("world {key} entity columns"), entities) {
            log::debug!("World {key} saved {count} entity columns");
        }

        outcome.merge(self.save_poi(durability).await);
        outcome
    }

    /// Saves all persistent state for this world, using the chunks in `captured` and the entity
    /// columns snapshotted with them on the tick thread.
    pub(crate) async fn save_captured(
        self: &Arc<Self>,
        captured: CapturedWorldSave,
        durability: SaveDurability,
    ) -> SaveOutcome {
        let key = &self.key;
        let mut outcome = self.save_level_data_and_tickets().await;

        let chunks = self
            .chunk_map
            .write_captured_chunks(captured.chunks, durability)
            .await;
        outcome.record(format_args!("world {key} chunks"), chunks);

        if !captured.entities_complete {
            outcome.mark_failed();
        }
        let entities = self.flush_prepared_entities(durability).await;
        outcome.record(format_args!("world {key} entity columns"), entities);

        outcome.merge(self.save_poi(durability).await);
        outcome
    }

    async fn save_level_data_and_tickets(&self) -> SaveOutcome {
        let key = &self.key;
        let mut outcome = SaveOutcome::default();

        let level_data = self.save_level_data().await;
        outcome.record(format_args!("world {key} level data"), level_data);

        let chunk_tickets = self.chunk_map.persistent_chunk_tickets();
        let chunk_tickets = self
            .saved_data
            .save(saved_data_names::CHUNK_TICKETS, &chunk_tickets)
            .await;
        outcome.record(format_args!("world {key} chunk tickets"), chunk_tickets);
        outcome
    }

    async fn save_poi(&self, durability: SaveDurability) -> SaveOutcome {
        let key = &self.key;
        let mut outcome = SaveOutcome::default();
        let poi = self.save_all_poi_columns(durability).await;
        if let Some(count) = outcome.record(format_args!("world {key} POI columns"), poi) {
            log::debug!("World {key} saved {count} POI columns");
        }
        outcome
    }

    /// Closes every region file handle. Call only after the final [`Self::save_all`].
    pub async fn close_storage(&self) -> SaveOutcome {
        let key = &self.key;
        let mut outcome = SaveOutcome::default();
        let chunks = self.chunk_map.close_storage().await;
        outcome.record(format_args!("world {key} chunk storage"), chunks);
        let entities = self.entity_store.close_all().await;
        outcome.record(format_args!("world {key} entity storage"), entities);
        let poi = self.poi_store.close_all().await;
        outcome.record(format_args!("world {key} POI storage"), poi);
        outcome
    }

    /// Returns the domain this loaded world belongs to.
    #[must_use]
    pub fn domain(&self) -> &str {
        self.key.namespace.as_ref()
    }

    pub(crate) fn set_domain_entity_directory(&self, directory: Arc<DomainEntityDirectory>) {
        *self.domain_entity_directory.write() = Some(directory);
    }

    /// Gets an entity by UUID, checking this world before other loaded worlds in its domain.
    #[must_use]
    pub fn get_entity_in_domain_by_uuid(&self, uuid: &uuid::Uuid) -> Option<SharedEntity> {
        self.get_entity_by_uuid(uuid).or_else(|| {
            self.domain_entity_directory
                .read()
                .as_ref()
                .and_then(|directory| directory.get_entity_by_uuid(uuid))
        })
    }

    /// Vanilla keeps ticking removed players from their connection. Steel ticks
    /// players through the entity manager, which skips removed entities, so tick
    /// them here instead. This must run before the entity tick so the removal
    /// tick itself is not processed twice. Unlike the entity tick, this skips
    /// `commonTick`, so `tickCount` stays frozen like vanilla.
    fn tick_removed_players(&self) {
        self.players.iter_players(|_, player| {
            if player.is_removed() {
                player.tick();
            }
            true
        });
    }

    /// Game tick: weather, time, chunk game tick (broadcasts + random/scheduled ticks),
    /// and player logic (without chunk sending).
    ///
    /// * `tick_count` - The current tick number
    /// * `runs_normally` - Whether game elements (random ticks, entities) should run.
    ///   When false (frozen), only essential operations like chunk loading run.
    #[tracing::instrument(level = "trace", skip(self), name = "world_game_tick")]
    #[expect(
        clippy::too_many_lines,
        reason = "world tick orchestration keeps vanilla subsystem order explicit"
    )]
    pub fn tick_game(
        self: &Arc<Self>,
        tick_count: u64,
        runs_normally: bool,
    ) -> WorldGameTickTimings {
        let world_start = Instant::now();
        let lookup_cache_scope = GameplayChunkLookupCacheScope::enter(&self.chunk_map);
        self.handling_tick.store(true, Ordering::Relaxed);
        self.set_tick_runs_normally(runs_normally);
        if runs_normally {
            self.tick_world_border();
            self.tick_weather();
        }
        self.tick_sleeping_players();
        if runs_normally {
            self.tick_time();
        }

        let random_tick_speed = self.get_game_rule(&RANDOM_TICK_SPEED) as u32;

        let early_lookup_stats = lookup_cache_scope.finish();
        let mut chunk_map_timings =
            self.chunk_map
                .tick_game(self, tick_count, random_tick_speed, runs_normally);
        chunk_map_timings.lookup_cache.merge(early_lookup_stats);
        let lookup_cache_scope = GameplayChunkLookupCacheScope::enter(&self.chunk_map);

        if runs_normally {
            let _span = tracing::trace_span!("block_events").entered();
            self.run_block_events();
        }

        // Vanilla clears this before ticking entities and block entities.
        self.handling_tick.store(false, Ordering::Relaxed);

        self.process_pending_entity_loads();
        self.process_entity_unloads();

        self.tick_removed_players();

        let entity_tick = {
            let _span = tracing::trace_span!("entity_tick").entered();
            let start = Instant::now();
            self.entity_manager
                .tick_entities(tick_count as i32, runs_normally);
            start.elapsed()
        };

        {
            let _span = tracing::trace_span!("block_entities").entered();
            let start = Instant::now();
            self.block_entity_tickers.tick(self, runs_normally);
            chunk_map_timings.tick_block_entities = start.elapsed();
        }

        {
            let _span = tracing::trace_span!("entity_tracker_send_changes").entered();
            self.entity_tracker.send_changes(
                |chunk| self.get_packet_tracking_players(chunk),
                |player_id| self.players.get_by_entity_id(player_id),
                EntityChangeSenders {
                    movement: |entity_id, packet| {
                        self.broadcast_movement_sync_to_entity_trackers(entity_id, packet, None);
                    },
                    self_movement: |player_id, packet| {
                        let Some(encoded) = self.encode_movement_sync_packet(packet) else {
                            return;
                        };
                        let Some(player) = self.players.get_by_entity_id(player_id) else {
                            return;
                        };
                        encoded.send_to(&player);
                    },
                    entity_data: |entity_id, dirty_entity_data| {
                        let packet = CSetEntityData::new(entity_id, dirty_entity_data);
                        let Ok(encoded) = EncodedPacket::from_bare(
                            packet,
                            self.compression,
                            ConnectionProtocol::Play,
                        ) else {
                            return;
                        };
                        self.broadcast_to_entity_trackers_encoded(entity_id, encoded.clone(), None);
                        if let Some(player) = self.players.get_by_entity_id(entity_id) {
                            player.connection.send_encoded(encoded);
                        }
                    },
                    attributes: |entity_id, dirty_attributes| {
                        let packet = CUpdateAttributes::new(entity_id, dirty_attributes);
                        let Ok(encoded) = EncodedPacket::from_bare(
                            packet,
                            self.compression,
                            ConnectionProtocol::Play,
                        ) else {
                            return;
                        };
                        self.broadcast_to_entity_trackers_encoded(entity_id, encoded.clone(), None);
                        if let Some(player) = self.players.get_by_entity_id(entity_id) {
                            player.connection.send_encoded(encoded);
                        }
                    },
                    mob_effects: |player_id, packet| {
                        let Some(player) = self.players.get_by_entity_id(player_id) else {
                            return;
                        };
                        match packet {
                            MobEffectSyncPacket::Update(packet) => player.send_packet(packet),
                            MobEffectSyncPacket::Remove(packet) => player.send_packet(packet),
                        }
                    },
                    equipment: |entity_id, packet: CSetEquipment| {
                        let Ok(encoded) = EncodedPacket::from_bare(
                            packet,
                            self.compression,
                            ConnectionProtocol::Play,
                        ) else {
                            return;
                        };
                        self.broadcast_to_entity_trackers_encoded(entity_id, encoded, None);
                    },
                    passengers: |player_id, packet| {
                        if let Some(player) = self.players.get_by_entity_id(player_id) {
                            player.send_packet(packet);
                        }
                    },
                    entity_link: |entity_id, packet: CSetEntityLink| {
                        let Ok(encoded) = EncodedPacket::from_bare(
                            packet,
                            self.compression,
                            ConnectionProtocol::Play,
                        ) else {
                            return;
                        };
                        self.broadcast_to_entity_trackers_encoded(entity_id, encoded, None);
                    },
                },
            );
        }

        chunk_map_timings
            .lookup_cache
            .merge(lookup_cache_scope.finish());
        WorldGameTickTimings {
            elapsed: world_start.elapsed(),
            chunk_map: chunk_map_timings,
            entity_tick,
        }
    }

    fn is_poi_column_resolved(&self, pos: ChunkPos) -> bool {
        let storage = self.poi_storage.lock();
        storage.is_column_loaded(pos) || storage.is_store_missing(pos)
    }

    fn apply_loaded_poi_column(&self, pos: ChunkPos, column: Option<&PersistentPoiColumn>) {
        let mut storage = self.poi_storage.lock();
        if storage.is_column_loaded(pos) {
            return;
        }
        match column {
            Some(column) => storage.insert_loaded_column(pos, column, false),
            None => storage.mark_store_missing(pos),
        }
    }

    /// Loads a POI column unless it is resident or known to be absent on disk.
    pub async fn load_poi_column(&self, pos: ChunkPos) -> io::Result<()> {
        if self.is_poi_column_resolved(pos) {
            return Ok(());
        }

        let column = self.poi_store.load_column(pos).await?;
        self.apply_loaded_poi_column(pos, column.as_ref());
        Ok(())
    }

    /// Loads a POI column synchronously unless it is resident or known to be absent on disk.
    pub fn load_poi_column_sync(&self, pos: ChunkPos) -> io::Result<()> {
        if self.is_poi_column_resolved(pos) {
            return Ok(());
        }

        let column = self.poi_store.load_column_sync(pos)?;
        self.apply_loaded_poi_column(pos, column.as_ref());
        Ok(())
    }

    /// Persists a dirty POI column when its chunk unloads.
    ///
    /// The column stays resident so a quick reload cannot observe stale disk
    /// data before this save finishes.
    pub(crate) fn flush_poi_column(self: &Arc<Self>, pos: ChunkPos) {
        let world = Arc::clone(self);
        self.chunk_map.task_tracker.spawn_on(
            async move {
                let _guard = world.poi_save_lock.lock().await;
                let Some((revision, column)) = world.poi_storage.lock().dirty_column_snapshot(pos)
                else {
                    return;
                };
                match world.poi_store.save_column(pos, &column).await {
                    Ok(()) => world.poi_storage.lock().mark_column_saved(pos, revision),
                    Err(error) => {
                        tracing::error!(
                            chunk = ?pos,
                            "Failed to save POI column on unload: {error}"
                        );
                    }
                }
            },
            self.chunk_map.chunk_runtime.handle(),
        );
    }

    /// Persists every dirty POI column. Returns the number of columns saved.
    pub async fn save_all_poi_columns(&self, durability: SaveDurability) -> io::Result<usize> {
        let _guard = self.poi_save_lock.lock().await;
        let snapshots = self.poi_storage.lock().dirty_snapshots();
        let mut saved = 0;
        let mut first_error = None;
        for (pos, revision, column) in snapshots {
            match self.poi_store.save_column(pos, &column).await {
                Ok(()) => {
                    self.poi_storage.lock().mark_column_saved(pos, revision);
                    saved += 1;
                }
                Err(error) => {
                    tracing::error!(chunk = ?pos, "Failed to save POI column: {error}");
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                }
            }
        }
        self.poi_store.flush_all(durability).await?;
        if let Some(error) = first_error {
            return Err(error);
        }
        Ok(saved)
    }

    /// Finds the closest matching POI within `radius` blocks of `center`.
    ///
    /// Columns are loaded from disk without loading their chunks and stay
    /// resident afterwards, matching vanilla's `getOrLoad` behavior.
    pub async fn find_closest_poi(
        &self,
        type_predicate: impl Fn(PoiTypeRef) -> bool + Send + Sync,
        center: BlockPos,
        radius: i32,
        status: OccupationStatus,
    ) -> io::Result<Option<(BlockPos, PoiTypeRef)>> {
        let center_chunk = ChunkPos::from_block_pos(center);
        let chunk_radius = radius.div_euclid(16) + 1;
        let radius_sq = i64::from(radius) * i64::from(radius);
        let mut best = None;

        for cx in center_chunk.0.x - chunk_radius..=center_chunk.0.x + chunk_radius {
            for cz in center_chunk.0.y - chunk_radius..=center_chunk.0.y + chunk_radius {
                let chunk_pos = ChunkPos::new(cx, cz);
                self.load_poi_column(chunk_pos).await?;
                let pois = self
                    .poi_storage
                    .lock()
                    .get_in_chunk(&type_predicate, cx, cz, status);
                for (pos, poi_type) in pois {
                    Self::update_closest_poi(&mut best, center, radius, radius_sq, pos, poi_type);
                }
            }
        }

        Ok(best.map(|(pos, poi_type, _)| (pos, poi_type)))
    }

    fn update_closest_poi(
        best: &mut Option<(BlockPos, PoiTypeRef, i64)>,
        center: BlockPos,
        radius: i32,
        radius_sq: i64,
        pos: BlockPos,
        poi_type: PoiTypeRef,
    ) {
        if pos.0.x.abs_diff(center.0.x) > radius.unsigned_abs()
            || pos.0.z.abs_diff(center.0.z) > radius.unsigned_abs()
        {
            return;
        }
        let distance = pos.squared_distance(center);
        if distance > radius_sq {
            return;
        }
        // Vanilla keeps the first equal-distance record, but hash-map order
        // differs from Java, so prefer the lowest position for stable results.
        let candidate = (distance, pos.0.x, pos.0.y, pos.0.z);
        let replace = best.as_ref().is_none_or(|(best_pos, _, best_distance)| {
            let best_candidate = (*best_distance, best_pos.0.x, best_pos.0.y, best_pos.0.z);
            candidate < best_candidate
        });
        if replace {
            *best = Some((pos, poi_type, distance));
        }
    }
}

impl LevelReader for World {
    fn get_block_state(&self, pos: BlockPos) -> BlockStateId {
        Self::get_block_state(self, pos)
    }

    fn get_block_entity(&self, pos: BlockPos) -> Option<SharedBlockEntity> {
        Self::get_block_entity(self, pos)
    }

    fn is_face_sturdy_for(
        &self,
        state: BlockStateId,
        pos: BlockPos,
        direction: Direction,
        support_type: SupportType,
    ) -> bool {
        BLOCK_BEHAVIORS
            .get_behavior(state.get_block())
            .is_face_sturdy(state, self, pos, direction, support_type)
    }

    fn sky_darkening(&self) -> u8 {
        World::sky_darkening(self)
    }

    fn raw_brightness(&self, pos: BlockPos, sky_darkening: u8) -> u8 {
        let sky_light = if self.dimension_type.has_skylight {
            self.light_value_at(LightLayer::Sky, pos)
                .saturating_sub(sky_darkening)
        } else {
            0
        };

        if sky_light == MAX_LIGHT_LEVEL {
            return MAX_LIGHT_LEVEL;
        }

        sky_light.max(self.light_value_at(LightLayer::Block, pos))
    }

    fn can_see_sky(&self, pos: BlockPos) -> bool {
        Self::can_see_sky(self, pos)
    }

    fn ambient_light(&self) -> f32 {
        self.dimension_type.ambient_light
    }

    fn min_y(&self) -> i32 {
        self.get_min_y()
    }

    fn height(&self) -> i32 {
        self.get_height()
    }

    fn sea_level(&self) -> i32 {
        self.sea_level
    }
}

impl LevelReader for Arc<World> {
    fn get_block_state(&self, pos: BlockPos) -> BlockStateId {
        self.as_ref().get_block_state(pos)
    }

    fn get_block_entity(&self, pos: BlockPos) -> Option<SharedBlockEntity> {
        self.as_ref().get_block_entity(pos)
    }

    fn is_face_sturdy_for(
        &self,
        state: BlockStateId,
        pos: BlockPos,
        direction: Direction,
        support_type: SupportType,
    ) -> bool {
        self.as_ref()
            .is_face_sturdy_for(state, pos, direction, support_type)
    }

    fn sky_darkening(&self) -> u8 {
        self.as_ref().sky_darkening()
    }

    fn raw_brightness(&self, pos: BlockPos, sky_darkening: u8) -> u8 {
        self.as_ref().raw_brightness(pos, sky_darkening)
    }

    fn can_see_sky(&self, pos: BlockPos) -> bool {
        self.as_ref().can_see_sky(pos)
    }

    fn ambient_light(&self) -> f32 {
        self.as_ref().ambient_light()
    }

    fn height_at(&self, heightmap_type: HeightmapType, x: i32, z: i32) -> i32 {
        let mapped_type = match heightmap_type {
            HeightmapType::WorldSurfaceWg => HeightmapType::WorldSurface,
            HeightmapType::OceanFloorWg => HeightmapType::OceanFloor,
            other => other,
        };
        self.as_ref()
            .height_at(mapped_type, x, z)
            .unwrap_or_else(|| self.min_y())
    }

    fn min_y(&self) -> i32 {
        self.as_ref().get_min_y()
    }

    fn height(&self) -> i32 {
        self.as_ref().get_height()
    }

    fn sea_level(&self) -> i32 {
        self.as_ref().sea_level
    }
}

impl ScheduledTickAccess for Arc<World> {
    fn fluid_tick_delay(&self, fluid: FluidRef) -> i32 {
        FLUID_BEHAVIORS.get_behavior(fluid).tick_delay(self)
    }

    fn schedule_block_tick_default(&self, pos: BlockPos, block: BlockRef, delay: i32) -> bool {
        self.as_ref().schedule_block_tick_default(pos, block, delay);
        true
    }

    fn has_scheduled_block_tick(&self, pos: BlockPos, block: BlockRef) -> bool {
        self.as_ref().has_scheduled_block_tick(pos, block)
    }

    fn will_tick_block_this_tick(&self, pos: BlockPos, block: BlockRef) -> bool {
        self.as_ref().will_tick_block_this_tick(pos, block)
    }

    fn schedule_fluid_tick_default(&self, pos: BlockPos, fluid: FluidRef, delay: i32) -> bool {
        self.as_ref().schedule_fluid_tick_default(pos, fluid, delay);
        true
    }

    fn will_tick_fluid_this_tick(&self, pos: BlockPos, fluid: FluidRef) -> bool {
        self.as_ref().will_tick_fluid_this_tick(pos, fluid)
    }
}

impl LevelAccessor for Arc<World> {
    fn set_block_state(&self, pos: BlockPos, state: BlockStateId, flags: UpdateFlags) -> bool {
        self.set_block(pos, state, flags)
    }

    fn can_write_to_chunk(&self, chunk_x: i32, chunk_z: i32) -> bool {
        self.chunk_map
            .with_full_chunk(ChunkPos::new(chunk_x, chunk_z), |_| ())
            .is_some()
    }

    fn requires_live_write_preflight(&self) -> bool {
        true
    }

    fn destroy_block(&self, pos: BlockPos, drop_items: bool) -> bool {
        World::destroy_block(self, pos, drop_items)
    }

    fn play_block_sound(
        &self,
        sound: SoundEventRef,
        pos: BlockPos,
        volume: f32,
        pitch: f32,
        exclude: Option<i32>,
    ) {
        self.as_ref()
            .play_block_sound(sound, pos, volume, pitch, exclude);
    }

    fn game_event(&self, event: GameEventRef, pos: BlockPos, context: &GameEventContext<'_>) {
        World::game_event(self, event, pos, context);
    }
}
