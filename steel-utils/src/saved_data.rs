//! Per-world saved data storage.
//!
//! Vanilla stores world-level saved data under each dimension's `data/`
//! directory. Steel uses the same per-world saved-data boundary for both its
//! human-readable TOML data and versioned binary data.

use std::{
    fmt::Display,
    fs as sync_fs, io,
    path::{Path, PathBuf},
};

#[cfg(not(target_family = "wasm"))]
use serde::{Serialize, de::DeserializeOwned};
#[cfg(not(target_family = "wasm"))]
use tokio::fs;
use wincode::{SchemaRead, SchemaWrite, config::DefaultConfig};

#[cfg(not(target_family = "wasm"))]
use crate::atomic_file;

#[cfg(not(target_family = "wasm"))]
const ZSTD_COMPRESSION_LEVEL: i32 = 3;

#[cfg(not(target_family = "wasm"))]
fn compress_wincode_payload(payload: &[u8]) -> io::Result<Vec<u8>> {
    let mut compressor = zstd::bulk::Compressor::new(ZSTD_COMPRESSION_LEVEL)?;
    compressor.include_checksum(true)?;
    compressor.compress(payload)
}

#[cfg(not(target_family = "wasm"))]
fn decompress_wincode_payload(path: &Path, compressed: &[u8]) -> io::Result<Vec<u8>> {
    zstd::decode_all(compressed).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "Invalid compressed binary saved data {}: {error}",
                path.display()
            ),
        )
    })
}

/// Monotonic revision token captured alongside a save snapshot.
///
/// Pass this back to [`DirtyRevision::mark_saved`] only after the snapshot is durably written.
/// Failed, cancelled, or panicking writes—and mutations landing while a write is in flight—
/// automatically leave the state dirty without manual rollback paths.
#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SaveRevision(u64);

/// Revision-based dirty tracker for persistent state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DirtyRevision {
    current: u64,
    saved: u64,
}

impl DirtyRevision {
    /// Creates a clean tracker.
    #[must_use]
    pub const fn clean() -> Self {
        Self {
            current: 0,
            saved: 0,
        }
    }

    /// Creates a tracker that starts dirty (for example, when an initial file must be written).
    #[must_use]
    pub const fn dirty() -> Self {
        Self {
            current: 1,
            saved: 0,
        }
    }

    /// Creates a tracker from an initial boolean dirty flag.
    #[must_use]
    pub const fn from_dirty(is_dirty: bool) -> Self {
        if is_dirty {
            Self::dirty()
        } else {
            Self::clean()
        }
    }

    /// Returns whether there are unsaved changes.
    #[must_use]
    pub const fn is_dirty(self) -> bool {
        self.current != self.saved
    }

    /// Records a mutation, marking the tracker dirty.
    pub const fn mark_dirty(&mut self) {
        self.current = self.current.wrapping_add(1);
        if self.current == self.saved {
            self.current = self.current.wrapping_add(1);
        }
    }

    /// Returns the revision to pass to [`Self::mark_saved`] if dirty, or `None` if clean.
    #[must_use]
    pub const fn pending(self) -> Option<SaveRevision> {
        if self.is_dirty() {
            Some(SaveRevision(self.current))
        } else {
            None
        }
    }

    /// Marks `revision` as persisted.
    ///
    /// If no newer mutation occurred since `revision` was captured, the tracker becomes clean;
    /// otherwise it remains dirty.
    pub const fn mark_saved(&mut self, revision: SaveRevision) {
        self.saved = revision.0;
    }

    /// Marks the current state clean without going through a snapshot token (for example,
    /// after load or for RAM-only storage).
    pub const fn mark_clean(&mut self) {
        self.saved = self.current;
    }
}

/// Built-in saved data entry names.
pub mod names {
    use super::{SavedDataName, WincodeSavedDataName};

    /// Vanilla `TicketStorage.TYPE`, persisted as `data/chunk_tickets.toml`.
    pub const CHUNK_TICKETS: SavedDataName = SavedDataName::trusted("chunk_tickets");
    /// Cached concentric-ring positions, persisted as `data/structure_rings.bin`.
    /// v3: Zstd-compressed payload with frame checksum.
    pub const STRUCTURE_RINGS: WincodeSavedDataName =
        WincodeSavedDataName::trusted("structure_rings", *b"STSR", 3);
    /// Domain command scoreboard, persisted through the domain default world.
    pub const SCOREBOARD: SavedDataName = SavedDataName::trusted("scoreboard");
    /// Domain command storage, persisted as `data/command_storage.bin`.
    pub const COMMAND_STORAGE: WincodeSavedDataName =
        WincodeSavedDataName::trusted("command_storage", *b"STCS", 1);
    /// Named random sequences shared by a domain's worlds.
    pub const RANDOM_SEQUENCES: SavedDataName = SavedDataName::trusted("random_sequences");
    /// Domain map ID allocation and the list of persisted maps.
    pub const MAP_INDEX: SavedDataName = SavedDataName::trusted("maps");
    /// Individual domain map pixels and persistent markers.
    /// v2: Zstd-compressed payload with frame checksum and validated color array length.
    pub const MAP_DATA: WincodeSavedDataName = WincodeSavedDataName::trusted("map", *b"STLM", 2);
}

/// Name of a per-world saved data entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SavedDataName(&'static str);

impl SavedDataName {
    /// Creates a saved-data name from a static trusted identifier.
    #[must_use]
    pub(crate) const fn trusted(name: &'static str) -> Self {
        Self(name)
    }

    /// Creates a saved-data name after validating that it cannot escape `data/`.
    pub fn try_new(name: &'static str) -> Result<Self, String> {
        if is_valid_saved_data_name(name) {
            Ok(Self(name))
        } else {
            Err(format!("invalid saved data name {name}"))
        }
    }

    #[cfg(not(target_family = "wasm"))]
    fn file_name(self) -> String {
        format!("{}.toml", self.0)
    }
}

/// Name and format header of a wincode-encoded per-world saved data entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WincodeSavedDataName {
    name: &'static str,
    index: Option<i32>,
    magic: [u8; 4],
    version: u16,
}

impl WincodeSavedDataName {
    /// Creates a binary saved-data name from trusted format metadata.
    #[must_use]
    pub(crate) const fn trusted(name: &'static str, magic: [u8; 4], version: u16) -> Self {
        Self {
            name,
            index: None,
            magic,
            version,
        }
    }

    /// Creates a binary saved-data name after validating that it cannot escape `data/`.
    pub fn try_new(name: &'static str, magic: [u8; 4], version: u16) -> Result<Self, String> {
        if is_valid_saved_data_name(name) {
            Ok(Self {
                name,
                index: None,
                magic,
                version,
            })
        } else {
            Err(format!("invalid saved data name {name}"))
        }
    }

    fn file_name(self) -> String {
        match self.index {
            Some(index) => format!("{}_{index}.bin", self.name),
            None => format!("{}.bin", self.name),
        }
    }

    /// Selects an indexed member without permitting caller-supplied paths.
    #[must_use]
    pub const fn with_index(mut self, index: i32) -> Self {
        self.index = Some(index);
        self
    }
}

fn is_valid_saved_data_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains('/')
        && !name.contains('\\')
        && crate::Identifier::validate_path(name)
}

/// Typed saved-data storage for a loaded world.
#[derive(Debug, Clone)]
pub struct SavedDataManager {
    data_dir: Option<PathBuf>,
}

impl SavedDataManager {
    /// Loads an optional binary entry without blocking the game tick on disk I/O.
    #[cfg(not(target_family = "wasm"))]
    pub async fn load_wincode<T>(&self, name: WincodeSavedDataName) -> io::Result<Option<T>>
    where
        for<'de> T: SchemaRead<'de, DefaultConfig, Dst = T>,
    {
        let Some(path) = self.wincode_path_for(name) else {
            return Ok(None);
        };
        let bytes = match fs::read(&path).await {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        Self::decode_wincode(&path, &bytes, name).map(Some)
    }

    /// Atomically persists an indexed or singleton binary entry.
    #[cfg(not(target_family = "wasm"))]
    pub async fn save_wincode<T>(&self, name: WincodeSavedDataName, data: &T) -> io::Result<()>
    where
        T: SchemaWrite<DefaultConfig, Src = T>,
    {
        let Some(path) = self.wincode_path_for(name) else {
            return Ok(());
        };
        let bytes = Self::encode_wincode(name, data)?;
        Self::write_entry(&path, &bytes).await
    }

    fn encode_wincode<T>(name: WincodeSavedDataName, data: &T) -> io::Result<Vec<u8>>
    where
        T: SchemaWrite<DefaultConfig, Src = T>,
    {
        let payload = wincode::serialize(data)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
        #[cfg(not(target_family = "wasm"))]
        let payload = compress_wincode_payload(&payload)?;
        let mut bytes = Vec::with_capacity(6 + payload.len());
        bytes.extend_from_slice(&name.magic);
        bytes.extend_from_slice(&name.version.to_le_bytes());
        bytes.extend_from_slice(&payload);
        Ok(bytes)
    }

    /// Creates saved-data storage rooted at `world_dir/data`.
    ///
    /// `None` means the world is ephemeral, matching Steel's RAM-only storage.
    #[must_use]
    pub fn new(world_dir: Option<&Path>) -> Self {
        Self {
            data_dir: world_dir.map(|path| path.join("data")),
        }
    }

    /// Loads a versioned wincode value, or returns `None` when it is absent or
    /// this world has no persistent storage.
    pub fn sync_load_wincode<T>(&self, name: WincodeSavedDataName) -> io::Result<Option<T>>
    where
        for<'de> T: SchemaRead<'de, DefaultConfig, Dst = T>,
    {
        let Some(path) = self.wincode_path_for(name) else {
            return Ok(None);
        };
        let bytes = match sync_fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        Self::decode_wincode(&path, &bytes, name).map(Some)
    }

    fn decode_wincode<T>(path: &Path, bytes: &[u8], name: WincodeSavedDataName) -> io::Result<T>
    where
        for<'de> T: SchemaRead<'de, DefaultConfig, Dst = T>,
    {
        let Some((magic, remainder)) = bytes.split_first_chunk::<4>() else {
            return Err(invalid_binary_data(path, "missing magic header"));
        };
        if magic != &name.magic {
            return Err(invalid_binary_data(path, "unexpected magic header"));
        }
        let Some((version, payload)) = remainder.split_first_chunk::<2>() else {
            return Err(invalid_binary_data(path, "missing format version"));
        };
        if u16::from_le_bytes(*version) != name.version {
            return Err(invalid_binary_data(
                path,
                format!(
                    "unsupported format version {}",
                    u16::from_le_bytes(*version)
                ),
            ));
        }

        #[cfg(not(target_family = "wasm"))]
        let payload = decompress_wincode_payload(path, payload)?;
        #[cfg(not(target_family = "wasm"))]
        let payload = payload.as_slice();

        wincode::deserialize_exact(payload).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Invalid binary saved data {}: {error}", path.display()),
            )
        })
    }

    /// Loads saved data, or returns `T::default()` when the data file is absent
    /// or this world has no persistent storage.
    #[cfg(not(target_family = "wasm"))]
    pub async fn load_or_default<T>(&self, name: SavedDataName) -> io::Result<T>
    where
        T: DeserializeOwned + Default,
    {
        let Some(path) = self.path_for(name) else {
            return Ok(T::default());
        };
        let content = match fs::read_to_string(&path).await {
            Ok(content) => content,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(T::default()),
            Err(error) => return Err(error),
        };
        toml::from_str(&content).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Invalid saved data {}: {error}", path.display()),
            )
        })
    }

    /// Saves a versioned wincode value.
    pub fn sync_save_wincode<T>(&self, name: WincodeSavedDataName, data: &T) -> io::Result<()>
    where
        T: SchemaWrite<DefaultConfig, Src = T>,
    {
        let Some(path) = self.wincode_path_for(name) else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            sync_fs::create_dir_all(parent)?;
        }

        let bytes = Self::encode_wincode(name, data)?;
        #[cfg(not(target_family = "wasm"))]
        {
            atomic_file::write_sync(&path, &bytes)
        }
        #[cfg(target_family = "wasm")]
        {
            sync_fs::write(path, bytes)
        }
    }

    /// Saves a typed value by syncing a new file before replacing the saved file.
    #[cfg(not(target_family = "wasm"))]
    pub async fn save<T>(&self, name: SavedDataName, data: &T) -> io::Result<()>
    where
        T: Serialize,
    {
        let Some(path) = self.path_for(name) else {
            return Ok(());
        };
        let content = toml::to_string_pretty(data)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        Self::write_entry(&path, content.as_bytes()).await
    }

    #[cfg(not(target_family = "wasm"))]
    async fn write_entry(path: &Path, content: &[u8]) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).await?;
        }
        atomic_file::write(path, content).await
    }

    #[cfg(not(target_family = "wasm"))]
    fn path_for(&self, name: SavedDataName) -> Option<PathBuf> {
        self.data_dir
            .as_ref()
            .map(|data_dir| data_dir.join(name.file_name()))
    }

    fn wincode_path_for(&self, name: WincodeSavedDataName) -> Option<PathBuf> {
        self.data_dir
            .as_ref()
            .map(|data_dir| data_dir.join(name.file_name()))
    }
}

fn invalid_binary_data(path: &Path, message: impl Display) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("Invalid binary saved data {}: {message}", path.display()),
    )
}

#[cfg(test)]
mod tests {
    use std::{
        env::temp_dir,
        io::ErrorKind,
        path::PathBuf,
        time::{SystemTime, UNIX_EPOCH},
    };

    use serde::{Deserialize, Serialize};
    use wincode::{SchemaRead, SchemaWrite};

    use super::{SavedDataManager, SavedDataName, WincodeSavedDataName, sync_fs};

    const TEST_DATA: SavedDataName = SavedDataName::trusted("test_data");
    const TEST_BINARY_DATA: WincodeSavedDataName =
        WincodeSavedDataName::trusted("test_binary_data", *b"TEST", 3);

    #[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
    struct TestData {
        value: i32,
    }

    #[derive(Debug, PartialEq, Eq, SchemaWrite, SchemaRead)]
    struct TestBinaryData {
        value: i32,
    }

    #[test]
    fn saved_data_name_rejects_paths() {
        assert!(SavedDataName::try_new("valid_name").is_ok());
        assert!(SavedDataName::try_new("../outside").is_err());
        assert!(SavedDataName::try_new("nested/name").is_err());
        assert!(SavedDataName::try_new("nested\\name").is_err());
        assert!(SavedDataName::try_new("").is_err());
        assert!(WincodeSavedDataName::try_new("valid_name", *b"TEST", 1).is_ok());
        assert!(WincodeSavedDataName::try_new("../outside", *b"TEST", 1).is_err());
    }

    fn temp_world_dir(test_name: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time should be after Unix epoch")
            .as_nanos();
        temp_dir().join(format!("steel-saved-data-{test_name}-{unique}"))
    }

    #[tokio::test]
    async fn missing_saved_data_loads_default() {
        let dir = temp_world_dir("missing");
        let manager = SavedDataManager::new(Some(dir.as_path()));

        let loaded: TestData = manager
            .load_or_default(TEST_DATA)
            .await
            .expect("missing saved data should load default");

        assert_eq!(loaded, TestData::default());
    }

    #[tokio::test]
    async fn saved_data_round_trips_through_world_data_dir() {
        let dir = temp_world_dir("round-trip");
        let manager = SavedDataManager::new(Some(dir.as_path()));

        manager
            .save(TEST_DATA, &TestData { value: 42 })
            .await
            .expect("saved data should write");
        let loaded: TestData = manager
            .load_or_default(TEST_DATA)
            .await
            .expect("saved data should load");

        assert_eq!(loaded, TestData { value: 42 });
        assert!(dir.join("data").join("test_data.toml").exists());
    }

    #[tokio::test]
    async fn saving_replaces_the_file_without_modifying_the_previous_file() {
        use std::io::Read as _;

        let dir = temp_world_dir("replace");
        let manager = SavedDataManager::new(Some(dir.as_path()));
        manager
            .save(TEST_DATA, &TestData { value: 42 })
            .await
            .expect("initial save");
        let path = dir.join("data/test_data.toml");
        let mut previous = sync_fs::File::open(&path).expect("open previous file");

        manager
            .save(TEST_DATA, &TestData { value: 7 })
            .await
            .expect("replacement save");

        let mut previous_content = String::new();
        previous
            .read_to_string(&mut previous_content)
            .expect("read previous file");
        assert_eq!(
            toml::from_str::<TestData>(&previous_content).expect("previous saved data"),
            TestData { value: 42 }
        );
        assert_eq!(
            manager
                .load_or_default::<TestData>(TEST_DATA)
                .await
                .expect("load replacement"),
            TestData { value: 7 }
        );
        assert_eq!(
            sync_fs::read_dir(dir.join("data"))
                .expect("data dir")
                .count(),
            1
        );
        drop(previous);
        sync_fs::remove_dir_all(dir).expect("remove test world");
    }

    #[tokio::test]
    async fn failed_replacement_preserves_destination_and_removes_temporary_file() {
        let dir = temp_world_dir("failed-replace");
        let manager = SavedDataManager::new(Some(dir.as_path()));
        let path = dir.join("data/test_data.toml");
        sync_fs::create_dir_all(&path).expect("create conflicting directory");
        let existing = path.join("existing");
        sync_fs::write(&existing, "preserve me").expect("write existing data");

        manager
            .save(TEST_DATA, &TestData { value: 42 })
            .await
            .expect_err("cannot replace a nonempty directory");

        assert_eq!(
            sync_fs::read_to_string(existing).expect("existing data"),
            "preserve me"
        );
        assert_eq!(
            sync_fs::read_dir(dir.join("data"))
                .expect("data dir")
                .count(),
            1
        );
        sync_fs::remove_dir_all(dir).expect("remove test world");
    }

    #[tokio::test]
    async fn ephemeral_saved_data_does_not_write() {
        let manager = SavedDataManager::new(None);

        manager
            .save(TEST_DATA, &TestData { value: 42 })
            .await
            .expect("ephemeral save should be a no-op");
        let loaded: TestData = manager
            .load_or_default(TEST_DATA)
            .await
            .expect("ephemeral load should return default");

        assert_eq!(loaded, TestData::default());
    }

    #[test]
    fn wincode_saved_data_round_trips_with_header() {
        let dir = temp_world_dir("binary-round-trip");
        let manager = SavedDataManager::new(Some(dir.as_path()));

        manager
            .sync_save_wincode(TEST_BINARY_DATA, &TestBinaryData { value: 42 })
            .expect("binary saved data should write");
        let loaded: TestBinaryData = manager
            .sync_load_wincode(TEST_BINARY_DATA)
            .expect("binary saved data should load")
            .expect("binary saved data should exist");

        assert_eq!(loaded, TestBinaryData { value: 42 });
        let bytes = sync_fs::read(dir.join("data").join("test_binary_data.bin"))
            .expect("binary saved data file should exist");
        assert_eq!(&bytes[..6], b"TEST\x03\x00");

        let newer_format = WincodeSavedDataName::trusted("test_binary_data", *b"TEST", 4);
        let error = manager
            .sync_load_wincode::<TestBinaryData>(newer_format)
            .expect_err("mismatched binary format version should fail");
        assert_eq!(error.kind(), ErrorKind::InvalidData);

        let mut corrupted = bytes;
        let last = corrupted.len() - 1;
        corrupted[last] ^= 0xFF;
        sync_fs::write(dir.join("data").join("test_binary_data.bin"), corrupted)
            .expect("corrupted binary file should write");
        let error = manager
            .sync_load_wincode::<TestBinaryData>(TEST_BINARY_DATA)
            .expect_err("corrupted binary payload checksum should fail");
        assert_eq!(error.kind(), ErrorKind::InvalidData);
    }

    #[test]
    fn missing_and_ephemeral_wincode_data_return_none() {
        let dir = temp_world_dir("binary-missing");
        let persistent = SavedDataManager::new(Some(dir.as_path()));
        let ephemeral = SavedDataManager::new(None);

        assert!(
            persistent
                .sync_load_wincode::<TestBinaryData>(TEST_BINARY_DATA)
                .expect("missing binary data should load")
                .is_none()
        );
        assert!(
            ephemeral
                .sync_load_wincode::<TestBinaryData>(TEST_BINARY_DATA)
                .expect("ephemeral binary data should load")
                .is_none()
        );
        ephemeral
            .sync_save_wincode(TEST_BINARY_DATA, &TestBinaryData { value: 42 })
            .expect("ephemeral binary save should be a no-op");
    }
}
