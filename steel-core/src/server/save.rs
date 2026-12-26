//! Full-server saves shared by `/save-all`, command-data autosave, and shutdown.

use tokio::sync::MutexGuard;

use super::{NetworkConnection as _, PersistentPlayerData, Player, PlayerSaveTicket, Server};
use crate::save::{SaveDurability, SaveOutcome};

/// An online player's data captured on the tick thread, written later off it.
pub(crate) struct PreparedPlayerSave {
    domain: String,
    data: PersistentPlayerData,
    ticket: PlayerSaveTicket,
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
    pub(crate) fn snapshot_online_players(&self) -> Vec<PreparedPlayerSave> {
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

    /// Saves players, command data, every world (using entity columns already snapshotted on the
    /// tick thread), and ban lists while holding the server save lock.
    pub(crate) async fn save_everything_with_prepared_entities(
        &self,
        players: Vec<PreparedPlayerSave>,
        durability: SaveDurability,
        entity_snapshot_ok: bool,
    ) -> SaveOutcome {
        let save_guard = self.save_lock.lock().await;
        if *save_guard {
            tracing::warn!("Skipping live save because server storage is already closed");
            let mut outcome = SaveOutcome::default();
            outcome.mark_failed();
            return outcome;
        }
        self.save_everything_inner(&save_guard, players, durability, Some(entity_snapshot_ok))
            .await
    }

    /// [`Self::save_everything_with_prepared_entities`] for shutdown callers that snapshot
    /// entities directly after ticking has stopped and must keep the save lock afterwards.
    pub(super) async fn save_everything_locked(
        &self,
        save_guard: &MutexGuard<'_, bool>,
        players: Vec<PreparedPlayerSave>,
        durability: SaveDurability,
    ) -> SaveOutcome {
        self.save_everything_inner(save_guard, players, durability, None)
            .await
    }

    async fn save_everything_inner(
        &self,
        _save_guard: &MutexGuard<'_, bool>,
        players: Vec<PreparedPlayerSave>,
        durability: SaveDurability,
        prepared_entities_ok: Option<bool>,
    ) -> SaveOutcome {
        let mut outcome = self.save_players(players).await;
        outcome.merge(self.save_command_data().await);
        for world in self.worlds.values() {
            match prepared_entities_ok {
                Some(snapshot_ok) => {
                    outcome.merge(
                        world
                            .save_all_with_prepared_entities(durability, snapshot_ok)
                            .await,
                    );
                }
                None => {
                    outcome.merge(world.save_all(durability).await);
                }
            }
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
