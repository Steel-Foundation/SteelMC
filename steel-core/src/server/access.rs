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
use std::path::Path;

use chrono::{DateTime, Local, Utc};
use rustc_hash::FxHashMap;
use serde::de::Error as DeError;
use serde::{Deserialize, Serialize};
use steel_utils::locks::SyncRwLock;
use steel_utils::translations::{
    MULTIPLAYER_DISCONNECT_BANNED, MULTIPLAYER_DISCONNECT_BANNED_EXPIRATION,
    MULTIPLAYER_DISCONNECT_BANNED_IP_EXPIRATION, MULTIPLAYER_DISCONNECT_BANNED_IP_REASON,
    MULTIPLAYER_DISCONNECT_BANNED_REASON, MULTIPLAYER_DISCONNECT_IP_BANNED,
};
use text_components::{Modifier, TextComponent};
use uuid::Uuid;

const DATETIME_FORMAT: &str = "%Y-%m-%d %H:%M:%S %z";
const DISPLAY_DATETIME_FORMAT: &str = "%Y-%m-%d %H:%M %Z";
const FOREVER: &str = "forever";
const BANNED_PLAYERS_FILE: &str = "banned-players.toml";
const BANNED_IPS_FILE: &str = "banned-ips.toml";

// --- Serde Adapters ---

fn format_datetime(dt: &DateTime<Utc>) -> String {
    dt.format(DATETIME_FORMAT).to_string()
}

fn parse_datetime<E: DeError>(s: &str) -> Result<DateTime<Utc>, E> {
    DateTime::parse_from_str(s, DATETIME_FORMAT)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(E::custom)
}

mod local_datetime_format {
    use super::{format_datetime, parse_datetime};
    use chrono::{DateTime, Utc};
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(dt: &DateTime<Utc>, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&format_datetime(dt))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<DateTime<Utc>, D::Error> {
        parse_datetime(&String::deserialize(d)?)
    }
}

mod local_datetime_or_forever_format {
    use super::{FOREVER, format_datetime, parse_datetime};
    use chrono::{DateTime, Utc};
    use serde::{Deserialize, Deserializer, Serializer};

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
    use steel_utils::translations::MULTIPLAYER_DISCONNECT_BANNED_REASON_DEFAULT;
    use text_components::TextComponent;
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

#[derive(Debug, Serialize, Deserialize, Clone)]
/// A [`BanEntry`] represent a ban. It can be a Banned Player (by `UUID`) or a Banned IP (by `IpAddr`)
pub struct BanEntry<K> {
    /// The ban target (a `UUID` or an `IpAddr`)
    pub target: K,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Used only when banning a player.
    ///
    /// When banning a player, this attribute is the player username
    pub name: Option<String>,
    #[serde(with = "local_datetime_format")]
    /// When was the ban created
    pub created: DateTime<Utc>,
    /// Who created the ban
    pub source: String,
    #[serde(with = "local_datetime_or_forever_format")]
    /// When the ban expire if he does expire
    pub expires: Option<DateTime<Utc>>,
    #[serde(with = "reason_json_string_format")]
    /// The ban reason.
    ///
    /// If `None`, the player will see `You are banned from this server`,
    /// and in the banned file, it will be `Banned by an operator.`
    pub reason: Option<TextComponent>,
}

impl<K> BanEntry<K> {
    #[must_use]
    /// Check if the ban is expired
    pub fn is_expired(&self, now: DateTime<Utc>) -> bool {
        self.expires.is_some_and(|exp| exp <= now)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(bound(serialize = "K: Serialize", deserialize = "K: Deserialize<'de>"))]
/// Represent the ban file, where all the bans are saved on disk.
struct BanListFile<K> {
    #[serde(default)]
    /// All the bans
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
    /// Whether the list has been modified in memory since the last disk sync.
    dirty: bool,
}

impl<K: Eq + Hash + Clone> Default for BanList<K> {
    fn default() -> Self {
        Self {
            entries: FxHashMap::default(),
            dirty: false,
        }
    }
}

impl<K: Eq + Hash + Clone> BanList<K> {
    /// Insert ta new ban in the banList.
    ///
    /// Return false is a similar [`BanEntry`] already exist,
    /// else, return true and set [`Self::dirty`] to true
    pub fn insert(&mut self, entry: BanEntry<K>) -> bool {
        let key = entry.target.clone();
        if let Some(existing) = self.entries.get(&key)
            && !existing.is_expired(Utc::now())
        {
            return false;
        }
        self.entries.insert(key, entry);
        self.dirty = true;
        true
    }

    /// Remove a Ban Entry.
    ///
    /// Return false if `target` is not in an entry in [`Self::entries`].
    /// Else, return true and set [`Self::dirty`] to true
    pub fn remove(&mut self, target: &K) -> bool {
        if self.entries.remove(target).is_some() {
            self.dirty = true;
            true
        } else {
            false
        }
    }

    #[must_use]
    /// Return a [`BanEntry<K>`] if target is in [`Self::entries`].
    /// Else, return `None`
    pub fn get(&self, target: &K) -> Option<&BanEntry<K>> {
        let entry = self.entries.get(target)?;
        if entry.is_expired(Utc::now()) {
            None
        } else {
            Some(entry)
        }
    }

    #[must_use]
    /// Get all the [`BanEntry<K>`], except the one who are expired.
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

/// Reason why an incoming connection or player login attempt was rejected.
pub enum AccessDenial {
    /// The client's IP address is banned, carrying the formatted disconnect message.
    IpBanned(Box<TextComponent>),
    /// The player's UUID is banned, carrying the formatted disconnect message.
    PlayerBanned(Box<TextComponent>),
}
impl AccessDenial {
    #[must_use]
    /// Return the ban reason.
    pub fn into_reason(self) -> TextComponent {
        match self {
            Self::IpBanned(r) | Self::PlayerBanned(r) => *r,
        }
    }
}

/// Centralized, thread-safe access control manager for player and IP bans.
///
/// Manages in-memory ban lists backed by persistent TOML files (`banned-players.toml`
/// and `banned-ips.toml`), providing non-blocking read checks during connection handshakes
/// and login validation.
pub struct AccessControl {
    /// Read-write locked state containing the player and IP ban lists.
    state: SyncRwLock<AccessControlState>,
}

impl Default for AccessControl {
    fn default() -> Self {
        Self::new()
    }
}

impl AccessControl {
    #[must_use]
    /// Create a new [`AccessControl`], by instantiating [`Self::player_bans`] and [`Self::ip_bans`] with Default.
    pub fn new() -> Self {
        Self {
            state: SyncRwLock::new(AccessControlState {
                player_bans: BanList::default(),
                ip_bans: BanList::default(),
            }),
        }
    }

    /// Loads `banned-players.toml`, `banned-ips.toml`.
    /// Creates empty files if they do not exist yet.
    pub fn load_all(&self) {
        let mut state = self.state.write();
        state.player_bans = Self::load_ban_list(BANNED_PLAYERS_FILE);
        state.ip_bans = Self::load_ban_list(BANNED_IPS_FILE);
    }

    /// Saves only modified lists to disk. Intended for `/save-all` and server shutdown.
    pub fn save_dirty(&self) {
        let mut state = self.state.write();

        if state.player_bans.dirty {
            let file = BanListFile {
                entries: state.player_bans.values(),
            };
            if Self::write_toml(BANNED_PLAYERS_FILE, &file) {
                state.player_bans.dirty = false;
            }
        }

        if state.ip_bans.dirty {
            let file = BanListFile {
                entries: state.ip_bans.values(),
            };
            if Self::write_toml(BANNED_IPS_FILE, &file) {
                state.ip_bans.dirty = false;
            }
        }
    }

    /// Checks IP ban early (during handshake / login start before profile resolution).
    pub fn check_ip(&self, ip: &IpAddr) -> Result<(), AccessDenial> {
        let state = self.state.read();
        if let Some(entry) = state.ip_bans.get(ip) {
            return Err(AccessDenial::IpBanned(Box::new(
                Self::format_ip_ban_reason(entry),
            )));
        }
        Ok(())
    }

    /// Full admission check once UUID is known.
    pub fn check_player(&self, uuid: &Uuid) -> Result<(), AccessDenial> {
        let state = self.state.read();

        if let Some(entry) = state.player_bans.get(uuid) {
            return Err(AccessDenial::PlayerBanned(Box::new(
                Self::format_player_ban_reason(entry),
            )));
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

    #[must_use]
    /// Return a list of banned player names
    pub fn banned_player_names(&self) -> Vec<String> {
        let now = Utc::now();
        self.state
            .read()
            .player_bans
            .entries
            .values()
            .filter(|e| !e.is_expired(now))
            .filter_map(|e| e.name.clone())
            .collect()
    }

    #[must_use]
    /// Return a list of banned IP addresses
    pub fn banned_ips(&self) -> Vec<String> {
        let now = Utc::now();
        self.state
            .read()
            .ip_bans
            .entries
            .values()
            .filter(|e| !e.is_expired(now))
            .map(|e| e.target.to_string())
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
                    let mut entries = FxHashMap::default();
                    let mut had_expired = false;
                    for entry in file.entries {
                        if entry.is_expired(now) {
                            had_expired = true;
                        } else {
                            entries.insert(entry.target.clone(), entry);
                        }
                    }
                    BanList {
                        entries,
                        dirty: had_expired,
                    }
                }
                Err(e) => {
                    tracing::error!("Invalid TOML in {path:?}: {e}");
                    BanList::default()
                }
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => BanList {
                dirty: true, // Will create the empty file on first save
                ..BanList::default()
            },
            Err(e) => {
                tracing::error!("Failed to read {path:?}: {e}");
                BanList::default()
            }
        }
    }

    /// Serializes `data` as pretty-printed TOML and writes it to `path`.
    ///
    /// Logs an error and returns `false` if serialization or disk I/O fails.
    fn write_toml<T: Serialize>(path: impl AsRef<Path> + Debug, data: &T) -> bool {
        let path = path.as_ref();
        match toml::to_string_pretty(data) {
            Ok(content) => match fs::write(path, content) {
                Ok(()) => true,
                Err(e) => {
                    tracing::error!("Failed to write {path:?}: {e}");
                    false
                }
            },
            Err(e) => {
                tracing::error!("Failed to serialize data for {path:?}: {e}");
                false
            }
        }
    }
}
