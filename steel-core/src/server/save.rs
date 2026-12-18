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
        let admissions = self.player_admissions.lock();
        players
            .iter()
            .filter(|player| {
                !admissions.contains_key(&player.gameprofile.id()) && !player.connection.closed()
            })
            .map(|player| self.prepare_player_save(player))
            .collect()
    }

    /// Saves players, command data, every world, and ban lists while holding the server save lock.
    pub(crate) async fn save_everything(
        &self,
        players: Vec<PreparedPlayerSave>,
        durability: SaveDurability,
    ) -> SaveOutcome {
        let save_guard = self.save_lock.lock().await;
        self.save_everything_locked(&save_guard, players, durability)
            .await
    }

    /// [`Self::save_everything`] for callers that must keep the save lock afterwards.
    pub(super) async fn save_everything_locked(
        &self,
        _save_guard: &MutexGuard<'_, ()>,
        players: Vec<PreparedPlayerSave>,
        durability: SaveDurability,
    ) -> SaveOutcome {
        let mut outcome = self.save_players(players).await;
        outcome.merge(self.save_command_data().await);
        for world in self.worlds.values() {
            outcome.merge(world.save_all(durability).await);
        }
        outcome.record("ban lists", self.access_control.save_dirty().await);
        outcome
    }

    async fn save_players(&self, players: Vec<PreparedPlayerSave>) -> SaveOutcome {
        let mut outcome = SaveOutcome::default();
        let mut saved = 0;
        for player in players {
            let result = self
                .player_data_storage
                .save_domain_and_global_if_current(&player.domain, player.ticket, &player.data)
                .await;
            if outcome.record(format_args!("player {}", player.ticket.uuid()), result) == Some(true)
            {
                saved += 1;
            }
        }
        log::info!("Saved {saved} players");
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
