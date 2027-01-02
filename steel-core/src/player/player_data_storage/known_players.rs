use tokio::io;
use uuid::Uuid;
use wincode::{SchemaRead, SchemaWrite};

use super::{decode_file, encode_file};
use crate::player::{GAME_PROFILE_CACHE_LIMIT, KnownPlayer, KnownPlayers};

const KNOWN_PLAYERS_MAGIC: [u8; 4] = *b"STLK";
/// v2: Dropped redundant inner `data_version` and enabled zstd frame checksums + exact decoding.
pub(super) const KNOWN_PLAYERS_STORAGE_VERSION: u16 = 2;

#[derive(SchemaWrite, SchemaRead)]
pub(super) struct KnownPlayersFile {
    players: Vec<KnownPlayerFile>,
}

#[derive(SchemaWrite, SchemaRead)]
struct KnownPlayerFile {
    uuid: [u8; 16],
    last_known_name: String,
    expires_at_millis: i64,
}

impl KnownPlayersFile {
    pub(super) fn from_known_players(players: &KnownPlayers) -> Self {
        Self {
            players: players
                .entries()
                .iter()
                .take(GAME_PROFILE_CACHE_LIMIT)
                .map(|player| KnownPlayerFile {
                    uuid: *player.uuid().as_bytes(),
                    last_known_name: player.last_known_name().to_owned(),
                    expires_at_millis: player.expires_at_millis(),
                })
                .collect(),
        }
    }

    pub(super) fn into_known_players(self) -> KnownPlayers {
        KnownPlayers::from_entries(self.players.into_iter().map(|player| {
            KnownPlayer::with_expiration(
                Uuid::from_bytes(player.uuid),
                player.last_known_name,
                player.expires_at_millis,
            )
        }))
    }
}

pub(super) fn encode_known_players_file(file: &KnownPlayersFile) -> io::Result<Vec<u8>> {
    encode_file(
        KNOWN_PLAYERS_MAGIC,
        KNOWN_PLAYERS_STORAGE_VERSION,
        wincode::serialize(file),
    )
}

pub(super) fn decode_known_players_file(bytes: &[u8]) -> io::Result<KnownPlayersFile> {
    let payload = decode_file(KNOWN_PLAYERS_MAGIC, KNOWN_PLAYERS_STORAGE_VERSION, bytes)?;
    wincode::deserialize_exact(&payload)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))
}
