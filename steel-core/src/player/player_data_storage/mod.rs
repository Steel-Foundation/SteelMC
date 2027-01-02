//! Player data storage for global and domain-scoped player state.

mod file_storage;
mod known_players;
mod memory_storage;
mod permissions;
mod stats;

#[cfg(test)]
mod tests;

use std::{io::Cursor, path::PathBuf, sync::Arc};

use rustc_hash::FxHashMap;
use simdnbt::{
    ToNbtTag,
    borrow::{NbtCompound, read_compound as read_borrowed_compound},
    owned::NbtTag,
};
use tokio::io;
use uuid::Uuid;
use wincode::{SchemaRead, SchemaWrite};

use steel_registry::item_stack::ItemStack;
use steel_utils::{
    BlockPos, Identifier,
    locks::{AsyncMutex, SyncMutex},
};

#[cfg(test)]
use self::permissions::set_permission_subject;
use super::PlayerRespawnConfig;
use super::player_data::{
    PersistentAbilities, PersistentEnderPearl, PersistentPlayerData, PersistentRootVehicle,
    PersistentSlot,
};
use crate::chunk_saver::PersistentEntity;
use crate::config::StorageSelection;
use crate::level_data::RespawnData;
use crate::permission::PermissionSubjectIndex;
#[cfg(test)]
use crate::permission::PermissionSubjectState;
use crate::player::KnownPlayers;
use crate::player::player_data_storage::file_storage::FilePlayerDataStorage;
use crate::player::player_data_storage::memory_storage::MemoryPlayerDataStorage;

const PLAYER_MAGIC: [u8; 4] = *b"STPL";
const GLOBAL_MAGIC: [u8; 4] = *b"STLG";
/// v13: Switched magic to "STPL", keyed `PersistentEntity` base fields into `nbt_data`,
///      repurposed `data_version` for MC `DATA_VERSION`, added `pending_menu_items`,
///      and enabled zstd frame checksums + exact wincode decoding.
const PLAYER_STORAGE_VERSION: u16 = 13;
/// v2: Dropped redundant inner `data_version` and enabled zstd frame checksums + exact decoding.
const GLOBAL_STORAGE_VERSION: u16 = 2;

/// Server-wide player data.
#[derive(Debug, Clone)]
pub struct GlobalPlayerData {
    /// Last active domain for reconnects.
    pub last_active_domain: String,
}

/// One captured player snapshot, ordered against every other save of the same player.
///
/// Snapshots are captured on the tick thread but written asynchronously, so a slow
/// live `/save-all` write could otherwise land after a newer disconnect or domain-switch save.
/// Dropping the ticket releases its reference on the player's ordering slot, even if a caller
/// is cancelled or skips writing before calling `save_*_if_current`.
#[must_use]
#[derive(Debug)]
pub struct PlayerSaveTicket {
    uuid: Uuid,
    seq: u64,
    ordering: Arc<SyncMutex<PlayerSaveOrdering>>,
}

impl PlayerSaveTicket {
    /// The player this snapshot belongs to.
    #[must_use]
    pub const fn uuid(&self) -> Uuid {
        self.uuid
    }
}

impl Drop for PlayerSaveTicket {
    fn drop(&mut self) {
        let mut ordering = self.ordering.lock();
        if let Some(slot) = ordering.slots.get_mut(&self.uuid) {
            slot.active_tickets = slot.active_tickets.saturating_sub(1);
            if slot.active_tickets == 0 {
                ordering.slots.remove(&self.uuid);
            }
        }
    }
}

#[derive(Debug)]
struct PlayerSaveSlot {
    lock: Arc<AsyncMutex<()>>,
    latest_seq: u64,
    active_tickets: usize,
}

#[derive(Debug, Default)]
struct PlayerSaveOrdering {
    /// Server-wide, so a slot dropped after its latest write never reissues a stale ticket's sequence.
    next_seq: u64,
    /// Only players with at least one live reservation ticket have a slot.
    slots: FxHashMap<Uuid, PlayerSaveSlot>,
}

/// Manages player data persistence.
pub struct PlayerDataStorage {
    backend: PlayerDataStorageBackend,
    save_ordering: Arc<SyncMutex<PlayerSaveOrdering>>,
}

enum PlayerDataStorageBackend {
    File(FilePlayerDataStorage),
    Memory(MemoryPlayerDataStorage),
}

#[derive(SchemaWrite, SchemaRead)]
struct PlayerDataFile {
    data_version: i32,
    entity: PersistentEntity,
    game_mode: i32,
    prev_game_mode: Option<i32>,
    abilities: AbilitiesFile,
    inventory: Vec<SlotFile>,
    selected_slot: i32,
    world: String,
    food_level: i32,
    food_saturation_level: f32,
    food_exhaustion_level: f32,
    food_tick_timer: i32,
    experience_level: i32,
    experience_progress: f32,
    experience_total: i32,
    enchantment_seed: i32,
    score: i32,
    seen_credits: bool,
    spawn_extra_particles_on_fall: bool,
    root_vehicle: Option<RootVehicleFile>,
    respawn_config: Option<RespawnConfigFile>,
    ender_pearls: Vec<EnderPearlFile>,
    ender_items: Vec<SlotFile>,
    pending_menu_items: Vec<Vec<u8>>,
}

#[derive(SchemaWrite, SchemaRead)]
struct RootVehicleFile {
    attach: [u8; 16],
    entity: PersistentEntity,
}

#[derive(SchemaWrite, SchemaRead)]
struct RespawnConfigFile {
    dimension: String,
    pos: [i32; 3],
    yaw: f32,
    pitch: f32,
    forced: bool,
}

#[derive(SchemaWrite, SchemaRead)]
struct EnderPearlFile {
    world: String,
    entity: PersistentEntity,
}

#[derive(SchemaWrite, SchemaRead)]
struct AbilitiesFile {
    invulnerable: bool,
    flying: bool,
    may_fly: bool,
    instabuild: bool,
    may_build: bool,
    flying_speed: f32,
    walking_speed: f32,
}

#[derive(SchemaWrite, SchemaRead)]
struct SlotFile {
    slot: i8,
    item_nbt: Vec<u8>,
}

#[derive(SchemaWrite, SchemaRead)]
struct GlobalPlayerDataFile {
    last_active_domain: String,
}

impl PlayerDataStorage {
    /// Creates the player data storage a config selection asks for.
    ///
    /// `save_root` is only used by backends that persist.
    pub async fn from_selection(
        save_root: PathBuf,
        selection: &StorageSelection,
    ) -> io::Result<Self> {
        if selection.kind == Identifier::from_steel("disk") {
            Self::on_disk(save_root).await
        } else if selection.kind == Identifier::from_steel("ram") {
            Ok(Self::in_memory())
        } else {
            Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("unknown player storage {}", selection.kind),
            ))
        }
    }

    /// Creates player data storage backed by files under `save_root`.
    pub async fn on_disk(save_root: PathBuf) -> io::Result<Self> {
        let backend = PlayerDataStorageBackend::File(FilePlayerDataStorage::new(save_root).await?);
        Ok(Self {
            backend,
            save_ordering: Arc::new(SyncMutex::default()),
        })
    }

    /// Creates player data storage that keeps everything in RAM.
    #[must_use]
    pub fn in_memory() -> Self {
        Self {
            backend: PlayerDataStorageBackend::Memory(MemoryPlayerDataStorage::default()),
            save_ordering: Arc::new(SyncMutex::default()),
        }
    }

    /// Reserves the newest save slot for `uuid`; call when capturing its snapshot.
    ///
    /// Any older ticket for the same player is invalidated and its write is skipped.
    pub fn reserve_player_save(&self, uuid: Uuid) -> PlayerSaveTicket {
        let mut ordering = self.save_ordering.lock();
        ordering.next_seq += 1;
        let seq = ordering.next_seq;
        ordering
            .slots
            .entry(uuid)
            .and_modify(|slot| {
                slot.latest_seq = seq;
                slot.active_tickets += 1;
            })
            .or_insert_with(|| PlayerSaveSlot {
                lock: Arc::new(AsyncMutex::new(())),
                latest_seq: seq,
                active_tickets: 1,
            });
        PlayerSaveTicket {
            uuid,
            seq,
            ordering: Arc::clone(&self.save_ordering),
        }
    }

    /// Returns the player's write lock while `ticket` is still the newest reservation.
    fn current_save_lock(&self, ticket: &PlayerSaveTicket) -> Option<Arc<AsyncMutex<()>>> {
        self.save_ordering
            .lock()
            .slots
            .get(&ticket.uuid)
            .filter(|slot| slot.latest_seq == ticket.seq)
            .map(|slot| Arc::clone(&slot.lock))
    }

    /// Runs `write` only if `ticket` is still the newest snapshot once the player's lock is held.
    ///
    /// Returns `Ok(false)` when a newer snapshot superseded this one.
    async fn write_if_current(
        &self,
        ticket: PlayerSaveTicket,
        write: impl Future<Output = io::Result<()>>,
    ) -> io::Result<bool> {
        let Some(lock) = self.current_save_lock(&ticket) else {
            return Ok(false);
        };
        let _guard = lock.lock().await;
        if self.current_save_lock(&ticket).is_none() {
            return Ok(false);
        }

        // `write` runs while `_guard` serializes per-player I/O; on completion, error, or
        // cancellation `_guard` drops before `ticket` releases the slot refcount.
        write.await.map(|()| true)
    }

    /// Saves a player's domain data if `ticket` is still the newest snapshot.
    pub async fn save_domain_data_if_current(
        &self,
        domain: &str,
        ticket: PlayerSaveTicket,
        data: &PersistentPlayerData,
    ) -> io::Result<bool> {
        let uuid = ticket.uuid;
        self.write_if_current(ticket, self.save_domain_data(domain, uuid, data))
            .await
    }

    /// Saves a player's global data if `ticket` is still the newest snapshot.
    pub async fn save_global_if_current(
        &self,
        ticket: PlayerSaveTicket,
        data: &GlobalPlayerData,
    ) -> io::Result<bool> {
        let uuid = ticket.uuid;
        self.write_if_current(ticket, self.save_global(uuid, data))
            .await
    }

    /// Saves a player's domain data and marks `domain` as last active if `ticket` is still
    /// the newest snapshot.
    pub async fn save_domain_and_global_if_current(
        &self,
        domain: &str,
        ticket: PlayerSaveTicket,
        data: &PersistentPlayerData,
    ) -> io::Result<bool> {
        let uuid = ticket.uuid;
        self.write_if_current(ticket, async {
            self.save_domain_data(domain, uuid, data).await?;
            self.save_global(
                uuid,
                &GlobalPlayerData {
                    last_active_domain: domain.to_owned(),
                },
            )
            .await
        })
        .await
    }

    /// Writes a captured domain snapshot immediately, bypassing save ordering.
    ///
    /// Live code must use the ticketed `*_if_current` methods instead.
    pub(crate) async fn save_domain_data(
        &self,
        domain: &str,
        uuid: Uuid,
        data: &PersistentPlayerData,
    ) -> io::Result<()> {
        match &self.backend {
            PlayerDataStorageBackend::File(storage) => {
                storage.save_domain_data(domain, uuid, data).await
            }
            PlayerDataStorageBackend::Memory(storage) => {
                storage.save_domain_data(domain, uuid, data);
                Ok(())
            }
        }
    }

    /// Loads a player's data for a specific domain.
    pub async fn load_domain(
        &self,
        domain: &str,
        uuid: Uuid,
    ) -> io::Result<Option<PersistentPlayerData>> {
        match &self.backend {
            PlayerDataStorageBackend::File(storage) => storage.load_domain(domain, uuid).await,
            PlayerDataStorageBackend::Memory(storage) => Ok(storage.load_domain(domain, uuid)),
        }
    }

    /// Loads server-wide player data.
    pub async fn load_global(&self, uuid: Uuid) -> io::Result<Option<GlobalPlayerData>> {
        match &self.backend {
            PlayerDataStorageBackend::File(storage) => storage.load_global(uuid).await,
            PlayerDataStorageBackend::Memory(storage) => Ok(storage.load_global(uuid)),
        }
    }

    /// Loads all persisted player permission snapshots.
    pub async fn load_permission_subjects(&self) -> io::Result<PermissionSubjectIndex> {
        match &self.backend {
            PlayerDataStorageBackend::File(storage) => storage.load_permission_subjects().await,
            PlayerDataStorageBackend::Memory(storage) => Ok(storage.load_permission_subjects()),
        }
    }

    /// Loads the rebuildable player identity cache, falling back to empty on failure.
    pub async fn load_known_players(&self) -> io::Result<KnownPlayers> {
        match &self.backend {
            PlayerDataStorageBackend::File(storage) => storage.load_known_players().await,
            PlayerDataStorageBackend::Memory(storage) => Ok(storage.load_known_players()),
        }
    }

    /// Persists the identity cache when the caller's snapshot is still current.
    pub async fn save_known_players_if_current(
        &self,
        players: &KnownPlayers,
        is_current: impl FnOnce() -> bool + Send,
    ) -> io::Result<bool> {
        match &self.backend {
            PlayerDataStorageBackend::File(storage) => {
                storage
                    .save_known_players_if_current(players, is_current)
                    .await
            }
            PlayerDataStorageBackend::Memory(storage) => {
                Ok(storage.save_known_players_if_current(players, is_current))
            }
        }
    }

    /// Writes server-wide player data immediately, bypassing save ordering.
    ///
    /// Live code must use the ticketed `*_if_current` methods instead.
    pub(crate) async fn save_global(&self, uuid: Uuid, data: &GlobalPlayerData) -> io::Result<()> {
        match &self.backend {
            PlayerDataStorageBackend::File(storage) => storage.save_global(uuid, data).await,
            PlayerDataStorageBackend::Memory(storage) => {
                storage.save_global(uuid, data);
                Ok(())
            }
        }
    }

    /// Persists the server's complete UUID-keyed permission snapshot.
    pub async fn save_permission_subjects(
        &self,
        subjects: &PermissionSubjectIndex,
    ) -> io::Result<()> {
        match &self.backend {
            PlayerDataStorageBackend::File(storage) => {
                storage.save_permission_subjects(subjects).await
            }
            PlayerDataStorageBackend::Memory(storage) => {
                storage.save_permission_subjects(subjects);
                Ok(())
            }
        }
    }
}

fn encode_slots(slots: &[PersistentSlot]) -> io::Result<Vec<SlotFile>> {
    let mut encoded = Vec::with_capacity(slots.len());
    for slot in slots {
        encoded.push(SlotFile {
            slot: slot.slot,
            item_nbt: item_to_nbt_bytes(&slot.item)?,
        });
    }
    Ok(encoded)
}

fn decode_slots(slots: Vec<SlotFile>) -> io::Result<Vec<PersistentSlot>> {
    let mut decoded = Vec::with_capacity(slots.len());
    for slot in slots {
        decoded.push(PersistentSlot {
            slot: slot.slot,
            item: item_from_nbt_bytes(&slot.item_nbt)?,
        });
    }
    Ok(decoded)
}

impl PlayerDataFile {
    fn from_persistent(data: &PersistentPlayerData) -> io::Result<Self> {
        let inventory = encode_slots(&data.inventory)?;
        let ender_items = encode_slots(&data.ender_items)?;
        let pending_menu_items = data
            .pending_menu_items
            .iter()
            .filter(|item| !item.is_empty())
            .map(item_to_nbt_bytes)
            .collect::<io::Result<Vec<_>>>()?;

        Ok(Self {
            data_version: data.data_version,
            entity: data.entity.clone(),
            game_mode: data.game_mode,
            prev_game_mode: data.prev_game_mode,
            abilities: AbilitiesFile {
                invulnerable: data.abilities.invulnerable,
                flying: data.abilities.flying,
                may_fly: data.abilities.may_fly,
                instabuild: data.abilities.instabuild,
                may_build: data.abilities.may_build,
                flying_speed: data.abilities.flying_speed,
                walking_speed: data.abilities.walking_speed,
            },
            inventory,
            selected_slot: data.selected_slot,
            world: data.world.clone(),
            food_level: data.food_level,
            food_saturation_level: data.food_saturation_level,
            food_exhaustion_level: data.food_exhaustion_level,
            food_tick_timer: data.food_tick_timer,
            experience_level: data.experience_level,
            experience_progress: data.experience_progress,
            experience_total: data.experience_total,
            enchantment_seed: data.enchantment_seed,
            score: data.score,
            seen_credits: data.seen_credits,
            spawn_extra_particles_on_fall: data.spawn_extra_particles_on_fall,
            root_vehicle: data
                .root_vehicle
                .clone()
                .map(|root_vehicle| RootVehicleFile {
                    attach: root_vehicle.attach,
                    entity: root_vehicle.entity,
                }),
            respawn_config: data
                .respawn_config
                .clone()
                .map(RespawnConfigFile::from_runtime),
            ender_pearls: data
                .ender_pearls
                .iter()
                .map(|pearl| EnderPearlFile {
                    world: pearl.world.clone(),
                    entity: pearl.entity.clone(),
                })
                .collect(),
            ender_items,
            pending_menu_items,
        })
    }

    fn into_persistent(self) -> io::Result<PersistentPlayerData> {
        let inventory = decode_slots(self.inventory)?;
        let ender_items = decode_slots(self.ender_items)?;
        let pending_menu_items = self
            .pending_menu_items
            .iter()
            .map(|bytes| item_from_nbt_bytes(bytes))
            .collect::<io::Result<Vec<_>>>()?;

        Ok(PersistentPlayerData {
            entity: self.entity,
            game_mode: self.game_mode,
            prev_game_mode: self.prev_game_mode,
            abilities: PersistentAbilities {
                invulnerable: self.abilities.invulnerable,
                flying: self.abilities.flying,
                may_fly: self.abilities.may_fly,
                instabuild: self.abilities.instabuild,
                may_build: self.abilities.may_build,
                flying_speed: self.abilities.flying_speed,
                walking_speed: self.abilities.walking_speed,
            },
            inventory,
            selected_slot: self.selected_slot,
            world: self.world,
            food_level: self.food_level,
            food_saturation_level: self.food_saturation_level,
            food_exhaustion_level: self.food_exhaustion_level,
            food_tick_timer: self.food_tick_timer,
            data_version: self.data_version,
            experience_level: self.experience_level,
            experience_progress: self.experience_progress,
            experience_total: self.experience_total,
            enchantment_seed: self.enchantment_seed,
            score: self.score,
            seen_credits: self.seen_credits,
            spawn_extra_particles_on_fall: self.spawn_extra_particles_on_fall,
            root_vehicle: self.root_vehicle.map(|root_vehicle| PersistentRootVehicle {
                attach: root_vehicle.attach,
                entity: root_vehicle.entity,
            }),
            respawn_config: self
                .respawn_config
                .map(RespawnConfigFile::into_runtime)
                .transpose()?,
            ender_pearls: self
                .ender_pearls
                .into_iter()
                .map(|pearl| PersistentEnderPearl {
                    world: pearl.world,
                    entity: pearl.entity,
                })
                .collect(),
            ender_items,
            pending_menu_items,
            stats: Vec::new(),
            advancements: Vec::new(),
        })
    }
}

impl RespawnConfigFile {
    fn from_runtime(config: PlayerRespawnConfig) -> Self {
        let pos = config.respawn_data.pos();
        Self {
            dimension: config.respawn_data.dimension().to_string(),
            pos: [pos.x(), pos.y(), pos.z()],
            yaw: config.respawn_data.yaw,
            pitch: config.respawn_data.pitch,
            forced: config.forced,
        }
    }

    fn into_runtime(self) -> io::Result<PlayerRespawnConfig> {
        Ok(PlayerRespawnConfig {
            respawn_data: RespawnData::of(
                self.dimension.parse().map_err(|error| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("invalid respawn dimension: {error}"),
                    )
                })?,
                BlockPos::new(self.pos[0], self.pos[1], self.pos[2]),
                self.yaw,
                self.pitch,
            ),
            forced: self.forced,
        })
    }
}

fn item_to_nbt_bytes(item: &ItemStack) -> io::Result<Vec<u8>> {
    let NbtTag::Compound(compound) = item.clone().to_nbt_tag() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "item stack did not serialize to a compound",
        ));
    };
    let mut bytes = Vec::new();
    compound.write(&mut bytes);
    Ok(bytes)
}

fn item_from_nbt_bytes(bytes: &[u8]) -> io::Result<ItemStack> {
    let nbt = read_borrowed_compound(&mut Cursor::new(bytes)).map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("failed to parse item NBT: {e}"),
        )
    })?;
    let compound = NbtCompound::from(&nbt);
    ItemStack::from_borrowed_compound(&compound)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid item stack data"))
}

fn encode_player_file(file: &PlayerDataFile) -> io::Result<Vec<u8>> {
    encode_file(
        PLAYER_MAGIC,
        PLAYER_STORAGE_VERSION,
        wincode::serialize(file),
    )
}

/// A player data file as found on disk.
enum StoredPlayerFile {
    /// Written in the current format.
    Current(Box<PlayerDataFile>),
    /// Written in a format this server no longer reads, named for the log.
    UnsupportedVersion(String),
}

fn decode_player_file(bytes: &[u8]) -> io::Result<StoredPlayerFile> {
    let version = stored_file_version(PLAYER_MAGIC, bytes)?;
    if version != PLAYER_STORAGE_VERSION {
        return Ok(StoredPlayerFile::UnsupportedVersion(format!(
            "storage version {version}"
        )));
    }
    let payload = decode_file(PLAYER_MAGIC, PLAYER_STORAGE_VERSION, bytes)?;
    let file: PlayerDataFile = wincode::deserialize_exact(&payload)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
    Ok(StoredPlayerFile::Current(Box::new(file)))
}

fn encode_global_file(file: &GlobalPlayerDataFile) -> io::Result<Vec<u8>> {
    encode_file(
        GLOBAL_MAGIC,
        GLOBAL_STORAGE_VERSION,
        wincode::serialize(file),
    )
}

fn decode_global_file(bytes: &[u8]) -> io::Result<GlobalPlayerDataFile> {
    let payload = decode_file(GLOBAL_MAGIC, GLOBAL_STORAGE_VERSION, bytes)?;
    wincode::deserialize_exact(&payload)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))
}

fn encode_file(
    magic: [u8; 4],
    version: u16,
    serialized: wincode::WriteResult<Vec<u8>>,
) -> io::Result<Vec<u8>> {
    let payload =
        serialized.map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
    let mut compressor = zstd::bulk::Compressor::new(3)?;
    compressor.include_checksum(true)?;
    let compressed = compressor.compress(&payload)?;
    let mut bytes = Vec::with_capacity(6 + compressed.len());
    bytes.extend_from_slice(&magic);
    bytes.extend_from_slice(&version.to_le_bytes());
    bytes.extend_from_slice(&compressed);
    Ok(bytes)
}

/// Reads the storage version from a file's header.
fn stored_file_version(expected_magic: [u8; 4], bytes: &[u8]) -> io::Result<u16> {
    if bytes.len() < 6 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "player data file is too short",
        ));
    }
    if bytes[0..4] != expected_magic {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid player data magic",
        ));
    }
    Ok(u16::from_le_bytes([bytes[4], bytes[5]]))
}

fn decode_file(
    expected_magic: [u8; 4],
    expected_version: u16,
    bytes: &[u8],
) -> io::Result<Vec<u8>> {
    let version = stored_file_version(expected_magic, bytes)?;
    if version != expected_version {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unsupported player data storage version {version}"),
        ));
    }
    zstd::decode_all(&bytes[6..])
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))
}
