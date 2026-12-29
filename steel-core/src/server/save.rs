//! Full-server saves shared by `/save-all`, command-data autosave, and shutdown.

use std::sync::Arc;

use rustc_hash::FxHashSet;
use tokio::sync::{MutexGuard, OwnedMutexGuard};

use steel_utils::ChunkPos;

use super::{NetworkConnection as _, PersistentPlayerData, Player, PlayerSaveTicket, Server};
use crate::save::{SaveDurability, SaveOutcome};
use crate::world::World;

/// An online player's data captured on the tick thread, written later off it.
pub(crate) struct PreparedPlayerSave {
    domain: String,
    data: PersistentPlayerData,
    ticket: PlayerSaveTicket,
}

/// One world taking part in a live save.
pub(crate) struct LiveSaveWorld {
    pub(crate) world: Arc<World>,
    /// Columns whose stored entities could not be read. They are left out of the save so the
    /// stored copy is not overwritten.
    pub(crate) failed_columns: FxHashSet<ChunkPos>,
}

/// One world's entity columns that must load before a live save can capture anything.
pub(crate) struct PendingColumnLoads {
    /// Index into the worlds given to [`Server::try_capture_live_save`].
    pub(crate) world_index: usize,
    pub(crate) world: Arc<World>,
    /// Columns the caller has to read itself.
    pub(crate) needs_load: Vec<ChunkPos>,
    /// Every column to wait for, including ones another reader is already loading.
    pub(crate) pending: FxHashSet<ChunkPos>,
}

/// Proof that chunks, entities, and players were captured together on one tick.
///
/// Only [`Server::try_capture_live_save`] creates it. The chunk and entity copies are in their
/// worlds' write queues. Everything else is read when [`Server::save_captured`] writes it.
pub(crate) struct LiveSaveSnapshot {
    /// Held until everything is written. Otherwise shutdown could close storage first, or a
    /// later capture could be written before this one.
    _save_guard: OwnedMutexGuard<bool>,
    players: Vec<PreparedPlayerSave>,
    /// Each world with whether all of its entity columns were captured.
    worlds: Vec<(Arc<World>, bool)>,
}

/// Result of one attempt to capture a live save.
pub(crate) enum LiveSaveCapture {
    Captured(LiveSaveSnapshot),
    /// Nothing was captured. Load these columns, then try again.
    NeedsColumns(Vec<PendingColumnLoads>),
    /// Nothing was captured. Try again on a later tick.
    NotReady,
}

impl Server {
    /// Captures `player`'s data and reserves its place in the player's save order.
    pub(crate) fn prepare_player_save(&self, player: &Player) -> PreparedPlayerSave {
        PreparedPlayerSave {
            domain: player.get_world().domain().to_owned(),
            data: PersistentPlayerData::from_player(player),
            ticket: self
                .player_data_storage
                .reserve_player_save(player.gameprofile.id()),
        }
    }

    /// Captures every settled online player for a live save.
    ///
    /// Joining, relocating, and disconnecting players are skipped: their own transition
    /// saves a newer snapshot.
    fn snapshot_online_players(&self) -> Vec<PreparedPlayerSave> {
        let players = self.get_players();
        let excluded_ids: rustc_hash::FxHashSet<uuid::Uuid> =
            self.player_admissions.lock().keys().copied().collect();
        players
            .iter()
            .filter(|player| {
                !excluded_ids.contains(&player.gameprofile.id()) && !player.connection.closed()
            })
            .map(|player| self.prepare_player_save(player))
            .collect()
    }

    /// Captures all chunks, entities, and players of a live save. Call this on the tick thread.
    ///
    /// Nothing is captured until every world is ready. Capturing over several ticks would let
    /// an item move between a chunk, an entity column, a player, or another world in between and
    /// be saved twice or not at all.
    pub(crate) fn try_capture_live_save(&self, worlds: &[LiveSaveWorld]) -> LiveSaveCapture {
        let Some(save_guard) = self.try_begin_live_save() else {
            return LiveSaveCapture::NotReady;
        };

        let mut loads = Vec::new();
        for (world_index, state) in worlds.iter().enumerate() {
            let (needs_load, pending) = state
                .world
                .request_entity_loads_for_save(&state.failed_columns);
            if !pending.is_empty() {
                loads.push(PendingColumnLoads {
                    world_index,
                    world: Arc::clone(&state.world),
                    needs_load,
                    pending,
                });
            }
        }
        if !loads.is_empty() {
            return LiveSaveCapture::NeedsColumns(loads);
        }

        if !worlds
            .iter()
            .all(|state| state.world.chunk_map.try_ready_for_save_capture())
        {
            return LiveSaveCapture::NotReady;
        }

        let worlds = worlds
            .iter()
            .map(|state| {
                state.world.capture_entities_for_save(&state.failed_columns);
                state.world.chunk_map.queue_modified_full_chunks();
                (Arc::clone(&state.world), state.failed_columns.is_empty())
            })
            .collect();
        LiveSaveCapture::Captured(LiveSaveSnapshot {
            _save_guard: save_guard,
            players: self.snapshot_online_players(),
            worlds,
        })
    }

    /// Takes the save lock for a live save, or returns `None` while another save runs or once
    /// shutdown has closed storage.
    pub(super) fn try_begin_live_save(&self) -> Option<OwnedMutexGuard<bool>> {
        Arc::clone(&self.save_lock)
            .try_lock_owned()
            .ok()
            .filter(|storage_closed| !**storage_closed)
    }

    /// Writes a live save: players, command data, every captured world, and ban lists.
    pub(crate) async fn save_captured(
        &self,
        snapshot: LiveSaveSnapshot,
        durability: SaveDurability,
    ) -> SaveOutcome {
        // Named, so the save lock is held until the end.
        let LiveSaveSnapshot {
            _save_guard,
            players,
            worlds,
        } = snapshot;
        let mut outcome = self.save_players(players).await;
        outcome.merge(self.save_command_data().await);
        for (world, entities_complete) in worlds {
            outcome.merge(world.save_captured(entities_complete, durability).await);
        }
        outcome.merge(self.access_control.save_dirty_outcome().await);
        outcome
    }

    /// Saves everything for shutdown, which reads world state directly after ticking has
    /// stopped and must keep the save lock afterwards.
    pub(super) async fn save_everything_locked(
        &self,
        _save_guard: &MutexGuard<'_, bool>,
        players: Vec<PreparedPlayerSave>,
        durability: SaveDurability,
    ) -> SaveOutcome {
        let mut outcome = self.save_players(players).await;
        outcome.merge(self.save_command_data().await);
        for world in self.worlds.values() {
            outcome.merge(world.save_all(durability).await);
        }
        outcome.merge(self.access_control.save_dirty_outcome().await);
        outcome
    }

    async fn save_players(&self, players: Vec<PreparedPlayerSave>) -> SaveOutcome {
        let mut outcome = SaveOutcome::default();
        let mut saved = 0;
        for player in players {
            let uuid = player.ticket.uuid();
            let result = self
                .player_data_storage
                .save_domain_and_global_if_current(&player.domain, player.ticket, &player.data)
                .await;
            if outcome.record(format_args!("player {uuid}"), result) == Some(true) {
                saved += 1;
            }
        }
        if saved > 0 {
            log::info!("Saved {saved} players");
        } else {
            log::debug!("Saved 0 players");
        }
        outcome
    }

    /// Saves domain command data and loot streams, each independently of the others.
    pub async fn save_command_data(&self) -> SaveOutcome {
        let mut outcome = SaveOutcome::default();
        outcome.record(
            "domain scoreboards",
            self.scoreboards.save(&self.worlds).await,
        );
        outcome.record(
            "domain command storage",
            self.command_storage.save(&self.worlds).await,
        );
        outcome.record(
            "domain random sequences",
            self.random_sequences.save(&self.worlds).await,
        );
        outcome.record("maps", self.maps.save(&self.worlds).await);
        outcome
    }
}
