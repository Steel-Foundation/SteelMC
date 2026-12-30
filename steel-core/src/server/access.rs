//! Server access control and persistent player/IP ban management.
//!
//! Provides thread-safe lookup and mutation of banned player UUIDs and IP addresses,
//! backed by TOML files (`banned-players.toml` and `banned-ips.toml`) with automatic
//! expiration checks and dirty-flag persistence.

use std::fmt::Debug;
use std::fs;
use std::hash::Hash;
use std::io;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Local, Utc};
use rustc_hash::FxHashMap;
use serde::de::Error as DeError;
use serde::{Deserialize, Serialize};
use text_components::{Modifier, TextComponent};
use tokio::fs as async_fs;
use uuid::Uuid;

use steel_utils::atomic_file;
use steel_utils::locks::{AsyncMutex, SyncRwLock};
use steel_utils::saved_data::{DirtyRevision, SaveRevision};
use steel_utils::translations::{
    MULTIPLAYER_DISCONNECT_BANNED, MULTIPLAYER_DISCONNECT_BANNED_EXPIRATION,
    MULTIPLAYER_DISCONNECT_BANNED_IP_EXPIRATION, MULTIPLAYER_DISCONNECT_BANNED_IP_REASON,
    MULTIPLAYER_DISCONNECT_BANNED_REASON, MULTIPLAYER_DISCONNECT_IP_BANNED,
};

use crate::save::SaveOutcome;

const DATETIME_FORMAT: &str = "%Y-%m-%d %H:%M:%S %z";
const DISPLAY_DATETIME_FORMAT: &str = "%Y-%m-%d %H:%M %Z";
const FOREVER: &str = "forever";
const DEFAULT_CONFIG_DIR: &str = "./config";
const BANNED_PLAYERS_FILE_NAME: &str = "banned-players.toml";
const BANNED_IPS_FILE_NAME: &str = "banned-ips.toml";

fn format_datetime(dt: &DateTime<Utc>) -> String {
    dt.format(DATETIME_FORMAT).to_string()
}

fn parse_datetime<E: DeError>(s: &str) -> Result<DateTime<Utc>, E> {
    DateTime::parse_from_str(s, DATETIME_FORMAT)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(E::custom)
}

mod local_datetime_format {
    use chrono::{DateTime, Utc};
    use serde::{Deserialize, Deserializer, Serializer};

    use super::{format_datetime, parse_datetime};

    pub fn serialize<S: Serializer>(dt: &DateTime<Utc>, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&format_datetime(dt))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<DateTime<Utc>, D::Error> {
        parse_datetime(&String::deserialize(d)?)
    }
}

mod local_datetime_or_forever_format {
    use chrono::{DateTime, Utc};
    use serde::{Deserialize, Deserializer, Serializer};

    use super::{FOREVER, format_datetime, parse_datetime};

    #[expect(clippy::ref_option, reason = "serde `with` requires `&Option<T>`")]
    pub fn serialize<S: Serializer>(dt: &Option<DateTime<Utc>>, s: S) -> Result<S::Ok, S::Error> {
        match dt {
            Some(dt) => s.serialize_str(&format_datetime(dt)),
            None => s.serialize_str(FOREVER),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<DateTime<Utc>>, D::Error> {
        let s = String::deserialize(d)?;
        if s == FOREVER {
            return Ok(None);
        }
        parse_datetime(&s).map(Some)
    }
}

mod reason_json_string_format {
    use serde::de::Error as DeError;
    use serde::ser::Error;
    use serde::{Deserialize, Deserializer, Serializer};
    use text_components::TextComponent;

    use steel_utils::translations::MULTIPLAYER_DISCONNECT_BANNED_REASON_DEFAULT;
    #[expect(clippy::ref_option, reason = "serde `with` requires `&Option<T>`")]
    pub fn serialize<S: Serializer>(
        reason: &Option<TextComponent>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        let comp = reason.clone().unwrap_or_else(|| {
            MULTIPLAYER_DISCONNECT_BANNED_REASON_DEFAULT
                .msg()
                .component()
        });
        let json = serde_json::to_string(&comp).map_err(Error::custom)?;
        s.serialize_str(&json)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<TextComponent>, D::Error> {
        let opt = Option::<String>::deserialize(d)?;
        match opt {
            Some(s) => serde_json::from_str(&s).map(Some).map_err(D::Error::custom),
            None => Ok(None),
        }
    }
}

/// A [`BanEntry`] represent a ban. It can be a Banned Player (by `UUID`) or a Banned IP (by `IpAddr`)
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct BanEntry<K> {
    /// The ban target (a `UUID` or an `IpAddr`)
    pub target: K,
    /// Used only when banning a player.
    ///
    /// When banning a player, this attribute is the player username
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// When was the ban created
    #[serde(with = "local_datetime_format")]
    pub created: DateTime<Utc>,
    /// Who created the ban
    pub source: String,
    /// When the ban expire if he does expire
    #[serde(with = "local_datetime_or_forever_format")]
    pub expires: Option<DateTime<Utc>>,
    /// The ban reason.
    ///
    /// If `None`, the player will see `You are banned from this server`,
    /// and in the banned file, it will be `Banned by an operator.`
    #[serde(with = "reason_json_string_format")]
    pub reason: Option<TextComponent>,
}

impl<K> BanEntry<K> {
    /// Check if the ban is expired
    #[must_use]
    pub fn is_expired(&self, now: DateTime<Utc>) -> bool {
        self.expires.is_some_and(|exp| exp <= now)
    }
}

/// Represent the ban file, where all the bans are saved on disk.
#[derive(Serialize, Deserialize)]
#[serde(bound(serialize = "K: Serialize", deserialize = "K: Deserialize<'de>"))]
struct BanListFile<K> {
    /// All the bans
    #[serde(default)]
    entries: Vec<BanEntry<K>>,
}

impl<K> Default for BanListFile<K> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
        }
    }
}

/// In-memory collection of active [`BanEntry`] records keyed by target (`Uuid` or `IpAddr`).
///
/// Tracks pending modifications via a dirty flag so unchanged lists are skipped during disk saves,
/// and lazily ignores expired entries on lookup or iteration.
pub struct BanList<K> {
    /// Active and not-yet-purged ban entries indexed by target.
    entries: FxHashMap<K, BanEntry<K>>,
    /// Revision-tracked dirty state so cancelled or failed saves stay dirty automatically.
    dirty: DirtyRevision,
}

impl<K: Eq + Hash + Clone> Default for BanList<K> {
    fn default() -> Self {
        Self {
            entries: FxHashMap::default(),
            dirty: DirtyRevision::clean(),
        }
    }
}

impl<K: Eq + Hash + Clone> BanList<K> {
    /// Insert ta new ban in the banList.
    ///
    /// Return false is a similar [`BanEntry`] already exist,
    /// else, return true and mark the list dirty.
    pub fn insert(&mut self, entry: BanEntry<K>) -> bool {
        let key = entry.target.clone();
        if let Some(existing) = self.entries.get(&key)
            && !existing.is_expired(Utc::now())
        {
            return false;
        }
        self.entries.insert(key, entry);
        self.dirty.mark_dirty();
        true
    }

    /// Remove a Ban Entry.
    ///
    /// Return false if `target` is not in an entry in [`Self::entries`].
    /// Else, return true and mark the list dirty.
    pub fn remove(&mut self, target: &K) -> bool {
        if self.entries.remove(target).is_some() {
            self.dirty.mark_dirty();
            true
        } else {
            false
        }
    }

    /// Return a [`BanEntry<K>`] if target is in [`Self::entries`].
    /// Else, return `None`
    #[must_use]
    pub fn get(&self, target: &K) -> Option<&BanEntry<K>> {
        let entry = self.entries.get(target)?;
        if entry.is_expired(Utc::now()) {
            None
        } else {
            Some(entry)
        }
    }

    /// Serializes the list along with its current revision when it has unsaved changes.
    fn pending_toml(&self) -> io::Result<Option<(SaveRevision, String)>>
    where
        BanListFile<K>: Serialize,
    {
        let Some(revision) = self.dirty.pending() else {
            return Ok(None);
        };
        let content = toml::to_string_pretty(&BanListFile {
            entries: self.values(),
        })
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        Ok(Some((revision, content)))
    }

    const fn mark_saved(&mut self, revision: SaveRevision) {
        self.dirty.mark_saved(revision);
    }

    /// Get all the [`BanEntry<K>`], except the one who are expired.
    #[must_use]
    pub fn values(&self) -> Vec<BanEntry<K>> {
        let now = Utc::now();
        self.entries
            .values()
            .filter(|e| !e.is_expired(now))
            .cloned()
            .collect()
    }
}

/// Internal mutable state guarded by [`AccessControl`]'s read-write lock.
struct AccessControlState {
    /// Active player UUID bans (`banned-players.toml`).
    player_bans: BanList<Uuid>,
    /// Active IP address bans (`banned-ips.toml`).
    ip_bans: BanList<IpAddr>,
}

struct AccessControlPaths {
    banned_players: PathBuf,
    banned_ips: PathBuf,
}

/// Centralized, thread-safe access control manager for player and IP bans.
///
/// Manages in-memory ban lists backed by persistent TOML files (`banned-players.toml`
/// and `banned-ips.toml`), providing non-blocking read checks during connection handshakes
/// and login validation.
pub struct AccessControl {
    /// Read-write locked state containing the player and IP ban lists.
    state: SyncRwLock<AccessControlState>,
    /// Serializes disk writes so concurrent saves cannot overwrite newer snapshots with older ones.
    save_lock: AsyncMutex<()>,
    /// Target TOML file paths, or `None` for a transient in-memory ban manager.
    paths: Option<AccessControlPaths>,
}

impl Default for AccessControl {
    fn default() -> Self {
        Self::new()
    }
}

impl AccessControl {
    /// Create a new [`AccessControl`] backed by `./config/banned-players.toml` and
    /// `./config/banned-ips.toml`.
    #[must_use]
    pub fn new() -> Self {
        Self::in_dir(DEFAULT_CONFIG_DIR)
    }

    /// Create a new [`AccessControl`] backed by `banned-players.toml` and `banned-ips.toml`
    /// inside `config_dir`.
    #[must_use]
    pub fn in_dir(config_dir: impl AsRef<Path>) -> Self {
        let dir = config_dir.as_ref();
        Self::with_paths(Some(AccessControlPaths {
            banned_players: dir.join(BANNED_PLAYERS_FILE_NAME),
            banned_ips: dir.join(BANNED_IPS_FILE_NAME),
        }))
    }

    /// Create a transient in-memory [`AccessControl`] without disk persistence.
    #[must_use]
    pub fn transient() -> Self {
        Self::with_paths(None)
    }

    fn with_paths(paths: Option<AccessControlPaths>) -> Self {
        Self {
            state: SyncRwLock::new(AccessControlState {
                player_bans: BanList::default(),
                ip_bans: BanList::default(),
            }),
            save_lock: AsyncMutex::new(()),
            paths,
        }
    }

    /// Loads `banned-players.toml`, `banned-ips.toml`.
    /// Creates empty files on first save if they do not exist yet.
    pub fn load_all(&self) {
        let Some(paths) = &self.paths else {
            return;
        };
        let mut state = self.state.write();
        state.player_bans = Self::load_ban_list(&paths.banned_players);
        state.ip_bans = Self::load_ban_list(&paths.banned_ips);
    }

    /// Writes modified ban lists without holding the state lock across I/O.
    ///
    /// Each list saves independently; a failed write leaves that list dirty for the next save.
    pub async fn save_dirty(&self) -> io::Result<()> {
        let Some(paths) = &self.paths else {
            return Ok(());
        };
        let _save_guard = self.save_lock.lock().await;
        let player_bans = self
            .save_list_locked(&paths.banned_players, |state| &mut state.player_bans)
            .await;
        let ip_bans = self
            .save_list_locked(&paths.banned_ips, |state| &mut state.ip_bans)
            .await;
        player_bans.and(ip_bans)
    }

    /// Writes modified ban lists and records each list independently in [`SaveOutcome`].
    pub(crate) async fn save_dirty_outcome(&self) -> SaveOutcome {
        let Some(paths) = &self.paths else {
            return SaveOutcome::default();
        };
        let _save_guard = self.save_lock.lock().await;
        let mut outcome = SaveOutcome::default();
        let player_bans = self
            .save_list_locked(&paths.banned_players, |state| &mut state.player_bans)
            .await;
        outcome.record("player ban list", player_bans);
        let ip_bans = self
            .save_list_locked(&paths.banned_ips, |state| &mut state.ip_bans)
            .await;
        outcome.record("IP ban list", ip_bans);
        outcome
    }

    async fn save_list_locked<K>(
        &self,
        path: &Path,
        list: impl Fn(&mut AccessControlState) -> &mut BanList<K>,
    ) -> io::Result<()>
    where
        K: Eq + Hash + Clone,
        BanListFile<K>: Serialize,
    {
        let pending = {
            let mut state = self.state.write();
            list(&mut state).pending_toml()?
        };
        let Some((revision, content)) = pending else {
            return Ok(());
        };
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            async_fs::create_dir_all(parent).await.map_err(|error| {
                io::Error::new(error.kind(), format!("{}: {error}", path.display()))
            })?;
        }
        atomic_file::write(path, content.as_bytes())
            .await
            .map_err(|error| {
                io::Error::new(error.kind(), format!("{}: {error}", path.display()))
            })?;
        list(&mut self.state.write()).mark_saved(revision);
        Ok(())
    }

    /// Checks IP ban early (during handshake / login start before profile resolution).
    pub fn check_ip(&self, ip: &IpAddr) -> Result<(), Box<TextComponent>> {
        let state = self.state.read();
        if let Some(entry) = state.ip_bans.get(ip) {
            return Err(Box::new(Self::format_ip_ban_reason(entry)));
        }
        Ok(())
    }

    /// Full admission check once UUID is known.
    pub fn check_player(&self, uuid: &Uuid) -> Result<(), Box<TextComponent>> {
        let state = self.state.read();
        if let Some(entry) = state.player_bans.get(uuid) {
            return Err(Box::new(Self::format_player_ban_reason(entry)));
        }
        Ok(())
    }

    /// Ban a player by his `UUID`
    pub fn ban_player(
        &self,
        uuid: Uuid,
        name: Option<String>,
        source: String,
        reason: Option<TextComponent>,
        expires: Option<DateTime<Utc>>,
    ) -> bool {
        self.state.write().player_bans.insert(BanEntry {
            target: uuid,
            name,
            created: Utc::now(),
            source,
            expires,
            reason,
        })
    }

    /// Unban a player by his `UUID`
    pub fn pardon_player(&self, uuid: &Uuid) -> bool {
        self.state.write().player_bans.remove(uuid)
    }

    /// Ban an IP
    pub fn ban_ip(
        &self,
        ip: IpAddr,
        source: String,
        reason: Option<TextComponent>,
        expires: Option<DateTime<Utc>>,
    ) -> bool {
        self.state.write().ip_bans.insert(BanEntry {
            target: ip,
            name: None,
            created: Utc::now(),
            source,
            expires,
            reason,
        })
    }

    /// Unban an IP
    pub fn pardon_ip(&self, ip: &IpAddr) -> bool {
        self.state.write().ip_bans.remove(ip)
    }

    /// Return a list of banned player entries.
    #[must_use]
    pub fn banned_player(&self) -> Vec<BanEntry<Uuid>> {
        let now = Utc::now();
        self.state
            .read()
            .player_bans
            .entries
            .values()
            .filter(|e| !e.is_expired(now))
            .cloned()
            .collect()
    }

    /// Return a list of banned IP entries.
    #[must_use]
    pub fn banned_ips(&self) -> Vec<BanEntry<IpAddr>> {
        let now = Utc::now();
        self.state
            .read()
            .ip_bans
            .entries
            .values()
            .filter(|e| !e.is_expired(now))
            .cloned()
            .collect()
    }

    /// Format the ban reason of an IP ban
    fn format_ip_ban_reason(entry: &BanEntry<IpAddr>) -> TextComponent {
        let mut msg = if let Some(reason) = &entry.reason {
            MULTIPLAYER_DISCONNECT_BANNED_IP_REASON
                .message([reason.clone()])
                .component()
        } else {
            MULTIPLAYER_DISCONNECT_IP_BANNED.msg().component()
        };
        if let Some(expires) = entry.expires {
            let local_date: DateTime<Local> = expires.into();
            msg = msg.add_child(
                MULTIPLAYER_DISCONNECT_BANNED_IP_EXPIRATION
                    .message([local_date.format(DISPLAY_DATETIME_FORMAT).to_string()]),
            );
        }
        msg
    }

    /// Format the ban reason of a player ban
    fn format_player_ban_reason(entry: &BanEntry<Uuid>) -> TextComponent {
        let mut msg = if let Some(reason) = &entry.reason {
            MULTIPLAYER_DISCONNECT_BANNED_REASON
                .message([reason.clone()])
                .component()
        } else {
            MULTIPLAYER_DISCONNECT_BANNED.msg().component()
        };
        if let Some(expires) = entry.expires {
            let local_date: DateTime<Local> = expires.into();
            msg = msg.add_child(
                MULTIPLAYER_DISCONNECT_BANNED_EXPIRATION
                    .message([local_date.format(DISPLAY_DATETIME_FORMAT).to_string()]),
            );
        }
        msg
    }

    /// Reads and deserializes a [`BanList`] from a TOML file at `path`.
    ///
    /// Expired entries are pruned on load and mark the returned list as dirty so they are
    /// removed on the next save. If the file does not exist, returns an empty dirty list so
    /// an initial file is created on save; other read or parse errors log an error and
    /// fall back to an empty clean list.
    fn load_ban_list<K: Eq + Hash + Clone + for<'de> Deserialize<'de> + Serialize>(
        path: impl AsRef<Path> + Debug,
    ) -> BanList<K> {
        match fs::read_to_string(path.as_ref()) {
            Ok(raw) => match toml::from_str::<BanListFile<K>>(&raw) {
                Ok(file) => {
                    let now = Utc::now();
                    let original_len = file.entries.len();
                    let entries: FxHashMap<_, _> = file
                        .entries
                        .into_iter()
                        .filter(|entry| !entry.is_expired(now))
                        .map(|entry| (entry.target.clone(), entry))
                        .collect();
                    let pruned = entries.len() < original_len;
                    BanList {
                        entries,
                        dirty: DirtyRevision::from_dirty(pruned),
                    }
                }
                Err(e) => {
                    tracing::error!("Invalid TOML in {path:?}: {e}");
                    BanList::default()
                }
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => BanList {
                dirty: DirtyRevision::dirty(), // Will create the empty file on first save
                ..BanList::default()
            },
            Err(e) => {
                tracing::error!("Failed to read {path:?}: {e}");
                BanList::default()
            }
        }
    }
}
