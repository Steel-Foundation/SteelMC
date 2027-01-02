//! This module contains the `Server` struct, which is the main entry point for the server.
pub mod access;
mod broadcasting;
/// Tick-polled server jobs.
pub mod jobs;
mod packet_processor;
mod perf;
mod pregen;
/// The registry cache for the server.
pub mod registry_cache;
/// Reloadable server resources.
pub mod resources;
mod run_loop;
pub(crate) mod save;
mod service_keys;
mod tick_overload;
/// The tick rate manager for the server.
pub mod tick_rate_manager;
mod world_tick_workers;
/// Domain-aware loaded world map.
pub mod worlds;

use std::sync::atomic::AtomicI32;
use std::{
    collections::BTreeSet,
    io, mem,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use crossbeam::queue::SegQueue;
use glam::DVec3;
use rayon::{ThreadPool, ThreadPoolBuilder};
use rustc_hash::FxHashMap;
use text_components::{Modifier, TextComponent, format::Color};
use tokio::{
    runtime::Runtime,
    task::{JoinSet, spawn_blocking},
    time::sleep,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use steel_crypto::{session::SessionKeyStore, signature::ProfileKeyValidator};
use steel_protocol::packet_traits::{ClientPacket, EncodedPacket};
use steel_protocol::packets::game::{
    CCommandSuggestions, CEntityEvent, CLogin, CPlayerInfoUpdate, CRemovePlayerInfo,
    CSetDefaultSpawnPosition, CSystemChat, CTabList, CTickingState, CTickingStep,
    CommonPlayerSpawnInfo, PLAYER_INFO_INIT_ACTIONS, PlayerInfoEntry, RelativeMovement,
};
use steel_protocol::utils::ConnectionProtocol;
use steel_registry::vanilla_game_rules::{
    ALLOW_ENTERING_NETHER_USING_PORTALS, IMMEDIATE_RESPAWN, LIMITED_CRAFTING, REDUCED_DEBUG_INFO,
};
use steel_registry::{
    RegistryEntry, dimension_type::DimensionTypeRef, vanilla_dimension_types, vanilla_entities,
};
use steel_utils::{
    BlockPos, ChunkPos, Identifier,
    locks::{AsyncMutex, AsyncNotify, SyncMutex, SyncRwLock},
    text::DisplayResolutor,
    threading::{DEBUG_STACK_SIZE, available_worker_threads},
    translations,
    types::GameType,
};

use crate::bootstrap::init_globals;
use crate::chunk::{
    chunk_request::{ChunkRequest, ChunkRequestHandle, ChunkRequestState, ChunkTicketKind},
    status::ChunkStatus,
};
use crate::chunk_saver::{ChunkStorage, PersistentEntity, registry::WorldStorageRegistry};
use crate::command::brigadier::{StringReader, SuggestionError, Suggestions};
use crate::command::execution::{
    CommandExecutionContext, CommandResultCallback, CommandSource, ExecutionCommandSource,
    ExecutionStop,
};
use crate::command::sender::{CommandExecutionOwner, CommandSender};
use crate::command::storage::DomainCommandStorage;
use crate::command::{
    COMMAND_REQUESTS_PER_TICK, COMMAND_RESUMPTIONS_PER_TICK, CommandCompletion, CommandDispatcher,
    CommandQueueFull, CommandRegistry, CommandRequest, CommandRequestQueue,
    PendingCommandExecutionQueue, client_permission_event, command_suggestions_packet,
    command_tree_packet, create_registered_dispatcher,
};
#[cfg(any(test, feature = "test-framework"))]
use crate::config::ResolvedDomainConfig;
use crate::config::{ResolvedWorldConfig, RuntimeConfig, WorldsConfig, validate_login_security};
use crate::entity::damage::DamageHistory;
use crate::entity::prelude::*;
use crate::entity::{
    Entity, EntityBase, PendingWorldChangeToken, RemovalReason, SharedEntity, change_entity_world,
};
use crate::level_data::{GameTimeSource, LevelDataManager, RespawnData, WorldGenerationSettings};
use crate::loot::random_sequences::DomainRandomSequences;
use crate::maps::DomainMaps;
use crate::permission::{
    PermissionGroupManagerError, PermissionGroupUpdateError, PermissionGroupsConfig,
    PermissionManager, PermissionMetadataExpression, PermissionRuleExpression, PermissionSet,
    PermissionSubjectIndex, PermissionSubjectState,
};
use crate::player::chat::{OutgoingChatMessage, profile_key::RemoteChatSession};
use crate::player::chunk_sender::{ChunkSender, EncodedChunk};
use crate::player::connection::NetworkConnection;
use crate::player::connection::ScheduledPlayPacket;
use crate::player::player_data::{
    PersistentEnderPearl, PersistentPlayerData, PersistentRootVehicle,
};
use crate::player::player_data_storage::{PlayerDataStorage, PlayerSaveTicket};
use crate::player::player_inventory::MenuRemovalStatus;
use crate::player::{
    DomainResidenceToken, GameProfile, KnownPlayer, KnownPlayerNameLookup, KnownPlayers, Player,
    ProfileLookupError, ResetReason, is_valid_player_name, lookup_online_profile, offline_uuid,
};
use crate::portal::{
    PortalKind, TeleportPostTransition, TeleportTransition, WorldChangeRequest, WorldSelection,
    end_gateway, end_portal, nether_portal,
};
pub use crate::portal::{PreparedSpawn, WorldEntry};
use crate::scoreboard::DomainScoreboards;
use crate::server::jobs::{FnServerJob, ServerJobContext, ServerJobQueue};
use crate::server::packet_processor::PacketProcessor;
pub(crate) use crate::server::packet_processor::PlayerPacketTransition;
use crate::server::registry_cache::RegistryCache;
use crate::server::service_keys::ServiceKeyStore;
use crate::server::worlds::WorldMap;
use crate::world::player_spawn_finder::{PlayerSpawnSearch, PlayerSpawnSearchPoll};
use crate::world::{PlayerMap, World, WorldConfig};
use crate::worldgen::WorldGeneratorRegistry;
use crate::worldgen::registry::GeneratorOutput;
use perf::PerfRecorder;
use tick_rate_manager::{SprintReport, TickRateManager};

/// Interval in ticks between tab list updates (20 ticks = 1 second).
const TAB_LIST_UPDATE_INTERVAL: u64 = 20;
/// Interval in ticks between player info broadcasts (600 ticks = 30 seconds).
const SEND_PLAYER_INFO_INTERVAL: u64 = 600;
/// Wall-clock interval between saves of domain persistent server data.
/// Matches vanilla's intended five-minute autosave cadence.
const COMMAND_DATA_AUTOSAVE_INTERVAL: Duration = Duration::from_secs(300);

#[derive(Clone, Copy)]
struct TabListTickStats {
    tps: f32,
    recent_mspt: f32,
    average_mspt: f32,
    p95_mspt: f32,
}

impl TabListTickStats {
    fn capture(tick_manager: &TickRateManager) -> Self {
        Self {
            tps: tick_manager.get_tps(),
            recent_mspt: tick_manager.get_smoothed_mspt(),
            average_mspt: tick_manager.get_average_mspt(),
            p95_mspt: tick_manager.get_p95(),
        }
    }
}

mod known_players;

use known_players::KnownPlayerCacheState;

/// Tick rate for the chunk sending loop.
const CHUNK_SENDING_TPS: u64 = 20;

/// Work duration at which background chunk work is considered slow.
const SLOW_CHUNK_TICK_THRESHOLD: Duration = Duration::from_millis(50);

const AUTO_CHUNK_ENCODING_DIVISOR: usize = 4;
const MIN_AUTO_CHUNK_ENCODING_THREADS: usize = 2;
const MAX_AUTO_CHUNK_ENCODING_THREADS: usize = 8;

fn configured_chunk_generation_threads(configured_threads: Option<usize>) -> Option<usize> {
    cap_positive_thread_count(configured_threads, available_worker_threads())
}

fn configured_chunk_encoding_threads(configured_threads: Option<usize>) -> usize {
    let available = available_worker_threads().max(1);
    if let Some(capped) = cap_positive_thread_count(configured_threads, available) {
        return capped;
    }
    (available / AUTO_CHUNK_ENCODING_DIVISOR)
        .clamp(
            MIN_AUTO_CHUNK_ENCODING_THREADS,
            MAX_AUTO_CHUNK_ENCODING_THREADS,
        )
        .min(available)
}

fn cap_positive_thread_count(
    configured_threads: Option<usize>,
    available_threads: usize,
) -> Option<usize> {
    let configured_threads = configured_threads.filter(|&threads| threads > 0)?;
    Some(configured_threads.min(available_threads.max(1)))
}

#[cfg(test)]
mod tests;

/// Builds a server around already loaded worlds without starting any server loops.
///
/// Used by Steel tests and by the Flint test adapter.
#[cfg(any(test, feature = "test-framework"))]
pub async fn test_server_with_worlds_and_config(
    default_domain: String,
    domains: &[ResolvedDomainConfig],
    loaded_worlds: &[Arc<World>],
    player_permission_states: PermissionSubjectIndex,
    config: Arc<RuntimeConfig>,
) -> Result<Arc<Server>, String> {
    use crate::permission::PermissionCollectionsConfig;
    let mut worlds = WorldMap::new(default_domain, domains, &[]);
    for world in loaded_worlds {
        worlds.insert(world.key.clone(), Arc::clone(world));
    }
    worlds.validate_game_times()?;
    let scoreboards = DomainScoreboards::load(&worlds)
        .await
        .map_err(|error| format!("test scoreboards should load: {error}"))?;
    let command_storage = DomainCommandStorage::load(&worlds)
        .await
        .map_err(|error| format!("test command storage should load: {error}"))?;
    let random_sequences = DomainRandomSequences::load(&worlds)
        .await
        .map_err(|error| format!("test random sequences should load: {error}"))?;
    let maps = DomainMaps::load(&worlds)
        .await
        .map_err(|error| format!("test map data should load: {error}"))?;
    let player_data_storage = PlayerDataStorage::in_memory();
    let mut permission_groups = PermissionManager::transient(
        PermissionGroupsConfig::default(),
        PermissionCollectionsConfig::default(),
    );
    let registered_commands =
        create_registered_dispatcher(CommandRegistry::new(), &mut permission_groups)
            .map_err(|error| format!("test commands should register: {error}"))?;
    let permission_groups = permission_groups
        .load_config()
        .map_err(|error| format!("test permission groups should resolve: {error}"))?;
    let command_permission_keys = permission_groups
        .declared_permissions()
        .iter()
        .map(ToString::to_string)
        .collect();
    let registry_cache = RegistryCache::new(config.compression);
    let chunk_encoding_pool = ThreadPoolBuilder::new()
        .num_threads(1)
        .build()
        .map_err(|error| format!("test chunk encoding pool should initialize: {error}"))?;
    let service_keys = ServiceKeyStore::new(None)
        .map_err(|error| format!("test services key store should initialize: {error}"))?;
    let damage_history = loaded_worlds
        .first()
        .and_then(|world| world.damage_history.upgrade())
        .ok_or("test worlds must have a live damage history owner")?;
    let shares_history = loaded_worlds.iter().all(|world| {
        world
            .damage_history
            .upgrade()
            .is_some_and(|history| Arc::ptr_eq(&history, &damage_history))
    });
    if !shares_history {
        return Err("test worlds must share the server's history owner".to_owned());
    }

    let jobs = Arc::new(ServerJobQueue::new());
    maps.bind_jobs(&worlds, &jobs);
    let server = Arc::new(Server {
        damage_history,
        config,
        permissions: permission_groups,
        cancel_token: CancellationToken::new(),
        session_keys: SessionKeyStore::create(),
        registry_cache,
        worlds,
        online_players: PlayerMap::new(),
        player_admissions: SyncMutex::new(FxHashMap::default()),
        player_admission_changed: AsyncNotify::new(),
        server_tick_changed: AsyncNotify::new(),
        tick_rate_manager: SyncRwLock::new(TickRateManager::new()),
        perf: PerfRecorder::new(),
        scoreboards,
        command_storage,
        random_sequences,
        maps,
        command_dispatcher: SyncRwLock::new(registered_commands.dispatcher),
        command_permission_keys,
        command_requests: CommandRequestQueue::new(),
        packet_processor: PacketProcessor::new(),
        chunk_encoding_pool: Arc::new(chunk_encoding_pool),
        jobs,
        player_data_storage,
        player_permission_states: SyncRwLock::new(player_permission_states),
        player_permission_updates: AsyncMutex::new(()),
        known_players: SyncMutex::new(KnownPlayerCacheState::new(KnownPlayers::new())),
        known_player_save_idle: AsyncNotify::new(),
        profile_lookup_client: reqwest::Client::new(),
        service_keys: Arc::new(service_keys),
        pending_player_joins: PlayerJoinQueue::new(),
        pending_player_disconnects: PlayerDisconnectQueue::new(),
        pending_world_changes: SyncMutex::new(Vec::new()),
        pending_domain_switches: SyncMutex::new(Vec::new()),
        player_idle_timeout: AtomicI32::new(0),
        access_control: AccessControl::transient(),
        save_lock: Arc::new(AsyncMutex::new(false)),
        build_commit: "test",
    });
    server.bind_worlds();
    Ok(server)
}

fn apply_default_spawn(player: &Arc<Player>, world: &Arc<World>, spawn: PreparedSpawn) {
    player.base().set_position_local(spawn.position);
    player.set_rotation(spawn.rotation);
    player.restore_game_modes(world.default_gamemode(), None);
    player
        .abilities
        .lock()
        .update_for_game_mode(world.default_gamemode());
}

fn is_allowed_to_enter_portal(source_world: &World, target_world: &World) -> bool {
    is_allowed_to_enter_portal_target(
        is_nether_dimension_type(target_world),
        source_world.get_game_rule(&ALLOW_ENTERING_NETHER_USING_PORTALS),
    )
}

const fn is_allowed_to_enter_portal_target(
    target_is_nether: bool,
    allow_entering_nether_using_portals: bool,
) -> bool {
    if !target_is_nether {
        return true;
    }

    allow_entering_nether_using_portals
}

fn can_teleport_between_worlds(
    entity: &dyn Entity,
    source_world: &World,
    target_world: &World,
    projectile_owner_seen_credits: impl Fn(&uuid::Uuid) -> Option<bool>,
) -> bool {
    if is_end_return_transition(source_world.dimension_type, target_world.dimension_type) {
        return can_entity_return_from_end_to_overworld(entity, projectile_owner_seen_credits);
    }

    true
}

fn is_end_return_transition(
    source_dimension_type: DimensionTypeRef,
    target_dimension_type: DimensionTypeRef,
) -> bool {
    source_dimension_type == &vanilla_dimension_types::THE_END
        && target_dimension_type == &vanilla_dimension_types::OVERWORLD
}

fn is_nether_dimension_type(world: &World) -> bool {
    world.dimension_type == &vanilla_dimension_types::THE_NETHER
}

fn can_entity_return_from_end_to_overworld(
    entity: &dyn Entity,
    projectile_owner_seen_credits: impl Fn(&uuid::Uuid) -> Option<bool>,
) -> bool {
    if entity.entity_type() == &vanilla_entities::ENDER_PEARL
        && entity
            .projectile_owner_uuid()
            .and_then(|uuid| projectile_owner_seen_credits(&uuid))
            == Some(false)
    {
        return false;
    }

    direct_passengers_allow_end_return(entity)
}

fn direct_passengers_allow_end_return(entity: &dyn Entity) -> bool {
    for passenger in entity.passengers() {
        if passenger
            .cast::<Player>()
            .is_some_and(|player| !player.has_seen_credits())
        {
            return false;
        }
    }

    true
}

fn local_respawn_data_for_world(world: &World) -> RespawnData {
    let level_data = world.level_data.read();
    let data = level_data.data();
    RespawnData::of(world.key.clone(), data.spawn_pos(), data.spawn.angle, 0.0)
}

fn generation_settings_for_world(
    world_entry: &ResolvedWorldConfig,
    generator_output: &GeneratorOutput,
) -> WorldGenerationSettings {
    WorldGenerationSettings::from_generator_config(
        world_entry.generator_config.generator().clone(),
        &generator_output.config,
        generator_output.dimension_type.key.clone(),
        generator_output.dimension_type.min_y,
        generator_output.dimension_type.height,
    )
}

fn world_config_registries() -> Result<(WorldGeneratorRegistry, WorldStorageRegistry), String> {
    let generator_registry = WorldGeneratorRegistry::new_with_builtins()
        .map_err(|e| format!("failed to initialize world generator registry: {e}"))?;
    let storage_registry = WorldStorageRegistry::new_with_builtins()
        .map_err(|e| format!("failed to initialize world storage registry: {e}"))?;
    Ok((generator_registry, storage_registry))
}

struct DomainPlayerState {
    world: Arc<World>,
    data: DomainPlayerData,
    spawn_chunk_request: ChunkRequestHandle,
}

impl DomainPlayerState {
    fn game_modes(&self) -> (GameType, Option<GameType>) {
        match &self.data {
            DomainPlayerData::SavedRestored { data }
            | DomainPlayerData::SavedWithoutLocation { data, .. } => (
                data.game_mode.into(),
                data.prev_game_mode.map(GameType::from),
            ),
            DomainPlayerData::FirstVisit { .. } => (self.world.default_gamemode(), None),
        }
    }
}

struct UnpreparedDomainPlayerState {
    world: Arc<World>,
    explicit_target: bool,
    data: UnpreparedDomainPlayerData,
}

enum UnpreparedDomainPlayerData {
    SavedRestored { data: Box<PersistentPlayerData> },
    SavedWithoutLocation { data: Box<PersistentPlayerData> },
    FirstVisit,
}

enum DomainPlayerData {
    SavedRestored {
        data: Box<PersistentPlayerData>,
    },
    SavedWithoutLocation {
        data: Box<PersistentPlayerData>,
        spawn: PreparedSpawn,
    },
    FirstVisit {
        spawn: PreparedSpawn,
    },
}

struct DomainSwitchRequest {
    player: Arc<Player>,
    target_domain: String,
    target_world: Option<Arc<World>>,
    entry: WorldEntry,
    pending_token: PendingWorldChangeToken,
}

/// Failure while atomically editing one player's persisted permission state.
#[derive(Debug, thiserror::Error)]
pub enum PlayerPermissionUpdateError<E> {
    /// The caller rejected the proposed edit.
    #[error("{0}")]
    Edit(E),
    /// The edit assigns a group that is not configured.
    #[error("unknown permission group '{0}'")]
    UnknownGroup(String),
    /// The permission snapshot could not be persisted.
    #[error("failed to update player permissions: {0}")]
    Storage(io::Error),
}

impl<E> From<io::Error> for PlayerPermissionUpdateError<E> {
    fn from(value: io::Error) -> Self {
        Self::Storage(value)
    }
}

mod permissions;

#[cfg(test)]
use permissions::validate_player_permission_group_update;

mod player_admission;
mod player_lifecycle;

pub use player_admission::{DuplicatePlayerWaitError, PlayerJoinReservation};
use player_admission::{PlayerAdmissionState, PlayerDisconnectQueue, PlayerJoinQueue};

mod world_changes;

use crate::command::signing_context::CommandSigningContext;
use crate::server::access::AccessControl;
use jobs::domain_switch::DomainSwitchJob;
use jobs::teleport::{
    EndGatewayTeleportJob, EndPortalTeleportJob, EnderPearlRestoreJob, NetherPortalTeleportJob,
    RootVehicleRestoreJob, WorldSpawnTeleportJob, clear_pending_world_change,
    portal_entity_still_valid,
};

/// The main server struct.
pub struct Server {
    pub(crate) damage_history: Arc<DamageHistory>,
    /// Runtime configuration (view distance, compression, etc.).
    pub config: Arc<RuntimeConfig>,
    /// Runtime permission groups and their persistence boundary.
    pub permissions: PermissionManager,
    /// The cancellation token for graceful shutdown.
    pub cancel_token: CancellationToken,
    /// The key pair for encrypted connections.
    pub session_keys: SessionKeyStore,
    /// The registry cache for the server.
    pub registry_cache: RegistryCache,
    /// A list of all the worlds on the server.
    pub worlds: WorldMap,
    /// Players currently connected to the server, independent of world membership.
    online_players: PlayerMap,
    /// UUIDs reserved by a join or disconnect/save lifecycle transition.
    player_admissions: SyncMutex<FxHashMap<Uuid, PlayerAdmissionState>>,
    /// Wakes verified logins waiting for an older session with the same UUID to leave.
    player_admission_changed: AsyncNotify,
    /// Wakes connection lifecycle work waiting for a specific server tick.
    server_tick_changed: AsyncNotify,
    /// The tick rate manager for the server.
    pub tick_rate_manager: SyncRwLock<TickRateManager>,
    /// Tick-phase recorder behind `/perf`.
    pub(crate) perf: PerfRecorder,
    /// The number of minutes required for a player to be idle for them to be kicked (timed out) from the server.
    /// If this is equal to 0, no kicking will happen.
    pub player_idle_timeout: AtomicI32,
    /// Command scoreboards isolated by Steel domain.
    pub scoreboards: DomainScoreboards,
    /// Command NBT storage isolated by Steel domain.
    pub(crate) command_storage: DomainCommandStorage,
    random_sequences: DomainRandomSequences,
    maps: DomainMaps,
    /// Saves and dispatches commands to appropriate handlers.
    command_dispatcher: SyncRwLock<CommandDispatcher>,
    /// Steel-owned permission keys exposed for command autocomplete.
    command_permission_keys: Vec<String>,
    /// Command work submitted from connection and console tasks.
    command_requests: CommandRequestQueue,
    /// Decoded serverbound play packets handled during the inter-tick phase.
    packet_processor: PacketProcessor,
    /// Dedicated worker pool for CPU-heavy chunk persistence and packet encoding.
    chunk_encoding_pool: Arc<ThreadPool>,
    /// Jobs resumed from a known point in the server game tick.
    pub jobs: Arc<ServerJobQueue>,
    /// Player data storage for saving/loading player state.
    pub player_data_storage: PlayerDataStorage,
    /// Persisted permission state indexed by player UUID.
    player_permission_states: SyncRwLock<PermissionSubjectIndex>,
    /// Serializes persistence and cache publication for player permission edits.
    player_permission_updates: AsyncMutex<()>,
    /// Player identities and coalesced persistence state.
    known_players: SyncMutex<KnownPlayerCacheState>,
    /// Wakes shutdown when the single known-player save worker becomes idle.
    known_player_save_idle: AsyncNotify,
    /// HTTP client used by online-mode name-to-profile lookups.
    profile_lookup_client: reqwest::Client,
    /// Cached Mojang service keys used to validate player-key certificates.
    service_keys: Arc<ServiceKeyStore>,
    /// Player joins prepared by async I/O and finalized at the game tick safe point.
    pending_player_joins: PlayerJoinQueue,
    /// Disconnected players waiting to be detached at the next game tick safe point.
    pending_player_disconnects: PlayerDisconnectQueue,
    /// Queued world changes to process after the tick.
    pub pending_world_changes: SyncMutex<Vec<(SharedEntity, WorldChangeRequest)>>,
    /// Queued domain switches to process after world ticks.
    pending_domain_switches: SyncMutex<Vec<DomainSwitchRequest>>,
    /// Control the connections of player with a whitelist / ban system.
    pub access_control: AccessControl,
    /// Allows one full server save at a time; stores `true` once shutdown closes storage so
    /// late async save tasks cannot reopen closed stores.
    save_lock: Arc<AsyncMutex<bool>>,
    /// Short hash of the commit the server binary was built from.
    pub(crate) build_commit: &'static str,
}

struct GameTickTaskGuard {
    server: Arc<Server>,
    cancel_token: CancellationToken,
}

impl GameTickTaskGuard {
    const fn new(server: Arc<Server>, cancel_token: CancellationToken) -> Self {
        Self {
            server,
            cancel_token,
        }
    }
}

impl Drop for GameTickTaskGuard {
    fn drop(&mut self) {
        self.server.packet_processor.stop();
        self.cancel_token.cancel();
    }
}

impl Server {
    fn bind_worlds(self: &Arc<Self>) {
        let server = Arc::downgrade(self);
        for world in self.worlds.values() {
            *world.server.write() = std::sync::Weak::clone(&server);
        }
    }

    /// Returns the current server tick number.
    pub fn current_tick(&self) -> u64 {
        self.tick_rate_manager.read().tick_count
    }

    /// Waits until the server reaches `target_tick`.
    pub async fn wait_until_tick(&self, target_tick: u64) {
        self.server_tick_changed
            .wait_for(|| self.current_tick() >= target_tick)
            .await;
    }

    pub(crate) fn permission_rule_suggestions(&self) -> Vec<String> {
        let mut suggestions = self
            .command_permission_keys
            .iter()
            .cloned()
            .collect::<BTreeSet<_>>();
        let config = self.permissions.group_config_snapshot();
        for group in config.groups.values() {
            suggestions.extend(group.allow.iter().cloned());
            suggestions.extend(group.deny.iter().cloned());
        }
        for (_, state) in self.player_permission_states.read().entries() {
            suggestions.extend(state.overrides().entries().iter().map(|entry| {
                PermissionRuleExpression::new(entry.key().clone(), entry.context().clone())
                    .to_string()
            }));
        }
        suggestions.into_iter().collect()
    }

    pub(crate) fn permission_metadata_suggestions(&self) -> Vec<String> {
        let mut suggestions = BTreeSet::new();
        let config = self.permissions.group_config_snapshot();
        for group in config.groups.values() {
            suggestions.extend(group.metadata.iter().map(|rule| rule.key.clone()));
        }
        for (_, state) in self.player_permission_states.read().entries() {
            suggestions.extend(state.metadata_overrides().entries().iter().map(|entry| {
                PermissionMetadataExpression::new(entry.key().clone(), entry.context().clone())
                    .to_string()
            }));
        }
        suggestions.into_iter().collect()
    }

    /// Creates a new server with only Steel's built-in commands.
    ///
    /// `build_commit` is the short commit hash `/version` reports.
    pub async fn new(
        chunk_runtime: Arc<Runtime>,
        cancel_token: CancellationToken,
        config: RuntimeConfig,
        worlds_config: WorldsConfig,
        permissions: PermissionManager,
        build_commit: &'static str,
    ) -> Result<Self, String> {
        Self::new_with_commands(
            chunk_runtime,
            cancel_token,
            config,
            worlds_config,
            permissions,
            CommandRegistry::new(),
            build_commit,
        )
        .await
    }

    /// Creates a new server and atomically merges startup command extensions after built-ins.
    pub async fn new_with_commands(
        chunk_runtime: Arc<Runtime>,
        cancel_token: CancellationToken,
        config: RuntimeConfig,
        worlds_config: WorldsConfig,
        permissions: PermissionManager,
        command_registry: CommandRegistry,
        build_commit: &'static str,
    ) -> Result<Self, String> {
        Self::new_inner(
            chunk_runtime,
            cancel_token,
            config,
            worlds_config,
            permissions,
            command_registry,
            AccessControl::new(),
            build_commit,
        )
        .await
    }

    #[cfg(test)]
    pub(crate) async fn new_with_access_control(
        chunk_runtime: Arc<Runtime>,
        cancel_token: CancellationToken,
        config: RuntimeConfig,
        worlds_config: WorldsConfig,
        permissions: PermissionManager,
        access_control: AccessControl,
        build_commit: &'static str,
    ) -> Result<Self, String> {
        Self::new_inner(
            chunk_runtime,
            cancel_token,
            config,
            worlds_config,
            permissions,
            CommandRegistry::new(),
            access_control,
            build_commit,
        )
        .await
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "server initialization takes explicit dependencies rather than global config"
    )]
    #[expect(
        clippy::too_many_lines,
        reason = "server initialization is a single cohesive flow"
    )]
    async fn new_inner(
        chunk_runtime: Arc<Runtime>,
        cancel_token: CancellationToken,
        config: RuntimeConfig,
        worlds_config: WorldsConfig,
        mut permissions: PermissionManager,
        command_registry: CommandRegistry,
        access_control: AccessControl,
        build_commit: &'static str,
    ) -> Result<Self, String> {
        validate_login_security(
            config.online_mode,
            config.encryption,
            config.proxy.is_forwarding(),
        )
        .map_err(str::to_owned)?;
        let config = Arc::new(config);
        init_globals();
        log::info!(
            "SteelMC is not affiliated with Mojang or Microsoft. Use is subject to the Minecraft EULA: https://aka.ms/MinecraftEULA"
        );

        // Authlib starts this fetch alongside server initialization and waits on first use.
        // It runs whatever the login mode, because `handle_chat_session_update` reads these
        // keys with no online-mode gate, as vanilla does.
        let service_keys = Arc::new(
            ServiceKeyStore::new(config.services_server.as_deref())
                .map_err(|error| format!("failed to configure Minecraft services keys: {error}"))?,
        );
        let service_keys_ready = service_keys.start(cancel_token.clone());

        let registry_cache = RegistryCache::new(config.compression);

        let (generator_registry, storage_registry) = world_config_registries()?;
        let resolved_worlds = worlds_config
            .validate_and_resolve(&generator_registry, &storage_registry)
            .map_err(|e| format!("failed to validate worlds.toml: {e}"))?;

        let mut world_storage = storage_registry.resolve_worlds(&resolved_worlds)?;

        let generation_pool: Arc<ThreadPool> = Arc::new({
            let mut builder = ThreadPoolBuilder::new().thread_name(|i| format!("rayon-gen-{i}"));
            if let Some(chunk_generation_threads) =
                configured_chunk_generation_threads(config.chunk_generation_threads)
            {
                builder = builder.num_threads(chunk_generation_threads);
            }
            // Debug builds have deep call chains in density functions that overflow the default 2 MB stack
            if cfg!(debug_assertions) {
                builder = builder.stack_size(DEBUG_STACK_SIZE);
            }
            builder
                .build()
                .map_err(|e| format!("failed to create generation thread pool: {e}"))?
        });
        let chunk_encoding_pool = Arc::new({
            let chunk_encoding_threads =
                configured_chunk_encoding_threads(config.chunk_encoding_threads);
            ThreadPoolBuilder::new()
                .thread_name(|i| format!("rayon-chunk-encode-{i}"))
                .num_threads(chunk_encoding_threads)
                .build()
                .map_err(|e| format!("failed to create chunk encoding thread pool: {e}"))?
        });

        let player_data_storage = PlayerDataStorage::from_selection(
            resolved_worlds.save_path.clone(),
            &resolved_worlds.player_storage,
        )
        .await
        .map_err(|e| format!("failed to create player data storage: {e}"))?;
        let player_permission_states = player_data_storage
            .load_permission_subjects()
            .await
            .map_err(|error| format!("failed to load player permissions: {error}"))?;
        let known_players = player_data_storage
            .load_known_players()
            .await
            .map_err(|error| format!("failed to load known players: {error}"))?;
        let mut worlds = WorldMap::new(
            resolved_worlds.default_domain.clone(),
            &resolved_worlds.domains,
            &resolved_worlds.worlds,
        );

        let damage_history = Arc::new(DamageHistory::default());
        let mut construct_world = async |world_entry: &ResolvedWorldConfig,
                                         game_time_source: GameTimeSource|
               -> Result<Arc<World>, String> {
            let storage_output = world_storage
                .remove(&world_entry.key)
                .ok_or_else(|| format!("world {} has no resolved storage", world_entry.key))?;
            let world_seed = LevelDataManager::load_seed_or_default(
                storage_output.level_data_path.as_deref(),
                world_entry.seed,
            )
            .await
            .map_err(|e| {
                format!(
                    "failed to load level data seed for {}: {e}",
                    world_entry.key
                )
            })?;
            let generator_output = generator_registry
                .create(
                    storage_output.level_data_path.as_deref(),
                    &world_entry.generator_config,
                    world_seed,
                    Arc::clone(&generation_pool),
                )
                .map_err(|e| format!("failed to create generator for {}: {e}", world_entry.key))?;
            let generation_settings = generation_settings_for_world(world_entry, &generator_output);
            let world = World::new_with_config(
                Arc::clone(&chunk_runtime),
                world_entry.key.clone(),
                generator_output.dimension_type,
                world_seed,
                WorldConfig {
                    damage_history: Arc::clone(&damage_history),
                    game_time_source,
                    storage: storage_output.storage,
                    level_data_path: storage_output
                        .level_data_path
                        .map(|path| path.to_string_lossy().into_owned()),
                    generator: Arc::new(generator_output.generator),
                    generation_settings,
                    view_distance: config.view_distance,
                    simulation_distance: config.simulation_distance,
                    max_chained_neighbor_updates: config.max_chained_neighbor_updates,
                    compression: config.compression,
                    is_flat: generator_output.is_flat,
                    sea_level: generator_output.sea_level,
                    default_gamemode: world_entry.default_gamemode,
                    difficulty: world_entry.difficulty,
                },
                Arc::clone(&generation_pool),
            )
            .await
            .map_err(|e| format!("failed to create world {}: {e}", world_entry.key))?;
            Ok(world)
        };
        let mut spawn_worlds = Vec::with_capacity(resolved_worlds.worlds.len());
        for domain in &resolved_worlds.domains {
            let primary_config = resolved_worlds
                .worlds
                .iter()
                .find(|world| world.key == domain.default_world && world.domain == domain.name)
                .ok_or_else(|| {
                    format!(
                        "domain {} has no configured primary {}",
                        domain.name, domain.default_world
                    )
                })?;
            let primary = construct_world(primary_config, GameTimeSource::Primary).await?;
            let clock = Arc::clone(&primary.game_time);
            spawn_worlds.push(Arc::clone(&primary));
            worlds.insert(primary_config.key.clone(), primary);
            for world_entry in resolved_worlds
                .worlds
                .iter()
                .filter(|world| world.domain == domain.name && world.key != domain.default_world)
            {
                let world =
                    construct_world(world_entry, GameTimeSource::Derived(Arc::clone(&clock)))
                        .await?;
                spawn_worlds.push(Arc::clone(&world));
                worlds.insert(world_entry.key.clone(), world);
            }
        }
        worlds.validate_game_times()?;

        let scoreboards = DomainScoreboards::load(&worlds)
            .await
            .map_err(|error| format!("failed to load domain scoreboards: {error}"))?;
        let command_storage = DomainCommandStorage::load(&worlds)
            .await
            .map_err(|error| format!("failed to load domain command storage: {error}"))?;
        let random_sequences = DomainRandomSequences::load(&worlds)
            .await
            .map_err(|error| format!("failed to load domain random sequences: {error}"))?;
        let maps = DomainMaps::load(&worlds)
            .await
            .map_err(|error| format!("Failed to load map data: {error}"))?;
        let jobs = Arc::new(ServerJobQueue::new());
        maps.bind_jobs(&worlds, &jobs);
        // Spawn chunk postprocessing can evaluate loot. Bind domain services first,
        // then initialize spawns in primary-first construction order.
        for world in spawn_worlds {
            world.initialize_spawn_if_needed().await.map_err(|error| {
                format!("failed to initialize spawn for {}: {error}", world.key)
            })?;
        }
        let registered_commands = create_registered_dispatcher(command_registry, &mut permissions)
            .map_err(|error| format!("failed to register commands: {error}"))?;
        let permissions = permissions
            .load_config()
            .map_err(|error| format!("failed to apply permission config: {error}"))?;
        let command_permission_keys = permissions
            .declared_permissions()
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>();

        access_control.load_all();

        // Steel finishes the initial attempt before opening its listener, except offline,
        // where `enforces_secure_chat` needs online mode so nothing acts on the result.
        if config.uses_authentication() && service_keys_ready.await.is_err() {
            log::error!("Minecraft services key fetch task stopped before its initial attempt");
        }

        Ok(Server {
            damage_history,
            config,
            permissions,
            cancel_token,
            session_keys: SessionKeyStore::create(),
            worlds,
            online_players: PlayerMap::new(),
            player_admissions: SyncMutex::new(FxHashMap::default()),
            player_admission_changed: AsyncNotify::new(),
            server_tick_changed: AsyncNotify::new(),
            registry_cache,
            tick_rate_manager: SyncRwLock::new(TickRateManager::new()),
            perf: PerfRecorder::new(),
            player_idle_timeout: AtomicI32::new(0),
            scoreboards,
            command_storage,
            random_sequences,
            maps,
            command_dispatcher: SyncRwLock::new(registered_commands.dispatcher),
            command_permission_keys,
            command_requests: CommandRequestQueue::new(),
            packet_processor: PacketProcessor::new(),
            chunk_encoding_pool,
            jobs,
            player_data_storage,
            player_permission_states: SyncRwLock::new(player_permission_states),
            player_permission_updates: AsyncMutex::new(()),
            known_players: SyncMutex::new(KnownPlayerCacheState::new(known_players)),
            known_player_save_idle: AsyncNotify::new(),
            profile_lookup_client: reqwest::Client::new(),
            service_keys,
            pending_player_joins: PlayerJoinQueue::new(),
            pending_player_disconnects: PlayerDisconnectQueue::new(),
            pending_world_changes: SyncMutex::new(vec![]),
            pending_domain_switches: SyncMutex::new(vec![]),
            access_control,
            save_lock: Arc::new(AsyncMutex::new(false)),
            build_commit,
        })
    }

    /// Returns the current player-certificate validator, if service keys are available.
    pub fn profile_key_signature_validator(&self) -> Option<Arc<ProfileKeyValidator>> {
        self.service_keys.profile_key_validator()
    }

    /// Returns whether secure chat can currently be enforced.
    #[must_use]
    pub fn enforces_secure_chat(&self) -> bool {
        self.config.enforce_secure_chat
            && self.config.uses_authentication()
            && self.profile_key_signature_validator().is_some()
    }

    /// Queues a command for execution at the start of the next game tick.
    pub fn submit_command(
        &self,
        sender: CommandSender,
        mut command: String,
        signing_context: Option<CommandSigningContext>,
    ) -> Result<(), CommandQueueFull> {
        if command.starts_with('/') {
            command.remove(0);
        }

        self.queue_command(sender, command, signing_context)
    }

    pub(crate) fn queue_command(
        &self,
        sender: CommandSender,
        command: String,
        signing_context: Option<CommandSigningContext>,
    ) -> Result<(), CommandQueueFull> {
        self.command_requests.submit(CommandRequest::Execute {
            owner: CommandExecutionOwner::capture(sender, self),
            command,
            signing_context,
        })
    }

    /// publishes chat through the same queue as signed cmds and session announcement
    pub(crate) fn queue_player_chat(
        &self,
        player: &Arc<Player>,
        message: OutgoingChatMessage,
    ) -> Result<(), CommandQueueFull> {
        self.command_requests.submit(CommandRequest::Chat {
            owner: CommandExecutionOwner::capture(CommandSender::Player(Arc::clone(player)), self),
            message,
        })
    }

    pub(crate) fn queue_chat_session_update(
        &self,
        player: &Arc<Player>,
        session: RemoteChatSession,
    ) {
        let Some(transition) = self.begin_player_packet_transition(player) else {
            return;
        };

        let owner = CommandExecutionOwner::capture(CommandSender::Player(Arc::clone(player)), self);
        if self
            .command_requests
            .submit(CommandRequest::ChatSessionUpdate {
                owner,
                session: Box::new(session),
                transition,
            })
            .is_err()
        {
            self.finish_player_packet_transition(transition);
            tracing::error!("failed to queue chat session update");
        }
    }

    pub(crate) fn submit_command_suggestions(
        &self,
        player: Arc<Player>,
        transaction_id: i32,
        input: String,
    ) -> Result<(), CommandQueueFull> {
        self.command_requests.submit(CommandRequest::Suggestions {
            owner: CommandExecutionOwner::capture(CommandSender::Player(player), self),
            transaction_id,
            input,
        })
    }

    /// Schedules a decoded play packet for the inter-tick packet phase.
    pub(crate) fn schedule_play_packet(
        &self,
        player: Arc<Player>,
        packet: ScheduledPlayPacket,
        payload_bytes: usize,
    ) {
        self.packet_processor
            .schedule(player, packet, payload_bytes);
    }

    /// pauses later packets until the current playersession transition is complete
    pub(crate) fn begin_player_packet_transition(
        &self,
        player: &Arc<Player>,
    ) -> Option<PlayerPacketTransition> {
        if player.connection.closed() || !player.session.is_current_player(player) {
            return None;
        }
        self.packet_processor.pause_player_session(&player.session)
    }

    /// resumes packets retained by this playersession transition
    pub(crate) fn finish_player_packet_transition(
        &self,
        transition: PlayerPacketTransition,
    ) -> bool {
        self.packet_processor.resume_player_session(transition)
    }

    /// Discards all pending packet work for a closed player session.
    pub(crate) fn discard_player_packets(&self, player: &Player) {
        self.packet_processor
            .discard_player_session(&player.session);
    }

    /// Returns Brigadier completions visible to a command sender.
    pub fn command_completions(
        self: &Arc<Self>,
        sender: CommandSender,
        input: &str,
    ) -> Vec<CommandCompletion> {
        if !CommandExecutionOwner::capture(sender.clone(), self).is_current(self) {
            return Vec::new();
        }
        match self.build_command_suggestions(sender, input) {
            Ok(suggestions) => {
                let range = suggestions.range();
                suggestions
                    .list()
                    .iter()
                    .map(|suggestion| {
                        CommandCompletion::new(
                            range.start(),
                            range.len(),
                            suggestion.text().to_owned(),
                        )
                    })
                    .collect()
            }
            Err(error) => {
                tracing::warn!(%error, "failed to build command suggestions");
                Vec::new()
            }
        }
    }

    /// Returns whether a command requires signed arguments when parsed for the given sender.
    pub fn command_requires_signed_arguments(
        self: &Arc<Self>,
        command: &str,
        sender: CommandSender,
    ) -> bool {
        let source = CommandSource::new(sender, Arc::clone(self));
        let dispatcher = self.command_dispatcher.read();
        let parse = dispatcher.parse(command, source);
        dispatcher.has_signed_arguments(&parse)
    }

    /// Inspects the parsed command nodes and collects the names and text slices
    /// of all arguments requiring cryptographic signatures (e.g. `minecraft:message`).
    pub fn collect_signable_arguments<'a>(
        self: &Arc<Self>,
        command: &'a str,
        sender: CommandSender,
    ) -> Vec<(String, &'a str)> {
        let source = CommandSource::new(sender, Arc::clone(self));
        let dispatcher = self.command_dispatcher.read();
        let parse = dispatcher.parse(command, source);

        dispatcher.collect_signable_arguments(&parse, command)
    }
}
