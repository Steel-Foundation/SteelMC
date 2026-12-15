use std::ptr;
use std::sync::atomic::Ordering;

use steel_protocol::packets::game::{CGameRuleValues, CSound, SoundSource};
use steel_registry::blocks::{
    block_state_ext::BlockStateExt as _, properties::BlockStateProperties,
};
use steel_registry::{REGISTRY, sound_events, vanilla_blocks};

use super::*;
use crate::entity::PendingWorldChangeToken;
use crate::entity::living_entity::yaw_towards_spawn_block;
use crate::entity::prelude::*;
use crate::player::connection::NetworkConnection as _;
use crate::{
    behavior::{
        BlockStateBehaviorExt as _,
        blocks::{BedBlock, RespawnAnchorBlock},
    },
    chunk::{
        chunk_request::{ChunkRequest, ChunkTicketKind},
        status::ChunkStatus,
    },
    permission::{PermissionExpr, PermissionKey},
    player::Player,
};

// Bed candidates reach two blocks out and collision checks read one block farther.
const PERSONAL_RESPAWN_SEARCH_BLOCK_RADIUS: i32 = 3;

/// Vanilla per-player respawn configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct PlayerRespawnConfig {
    /// Dimension, bed/anchor position, yaw, and pitch used for respawn.
    pub respawn_data: RespawnData,
    /// Whether respawning is forced even if the spawn block is unavailable.
    pub forced: bool,
}

impl PlayerRespawnConfig {
    #[must_use]
    pub(crate) const fn new(respawn_data: RespawnData, forced: bool) -> Self {
        Self {
            respawn_data,
            forced,
        }
    }

    #[must_use]
    pub(crate) fn is_same_position(&self, other: Option<&Self>) -> bool {
        other.is_some_and(|other| self.respawn_data.global_pos == other.respawn_data.global_pos)
    }
}

#[derive(Clone, Copy)]
struct DeathRespawnSpawn {
    position: DVec3,
    rotation: (f32, f32),
    anchor_deplete_sound_pos: Option<BlockPos>,
    missing_respawn_block: bool,
}

struct PlayerRespawnJob {
    player: Arc<Player>,
    source_world: Arc<World>,
    fallback_respawn: Option<(Arc<World>, RespawnData)>,
    target_world: Arc<World>,
    rotation: (f32, f32),
    missing_respawn_block: bool,
    kind: RespawnRequestKind,
    pending_token: PendingWorldChangeToken,
    packet_transition: Option<PlayerPacketTransition>,
    phase: PlayerRespawnJobPhase,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RespawnRequestKind {
    Death,
    EndCredits,
}

impl RespawnRequestKind {
    const fn removal_reason(self) -> RemovalReason {
        match self {
            Self::Death => RemovalReason::Killed,
            Self::EndCredits => RemovalReason::ChangedWorld,
        }
    }
}

enum RespawnFinish {
    Completed,
    Aborted,
    Failed,
}

enum PlayerRespawnJobPhase {
    LoadingPersonalRespawnBlock {
        config: PlayerRespawnConfig,
        request: ChunkRequestHandle,
    },
    Searching(PlayerSpawnSearch),
}

impl PlayerRespawnJob {
    fn new(
        player: Arc<Player>,
        source_world: Arc<World>,
        fallback_world: Arc<World>,
        fallback_respawn_data: RespawnData,
        personal_respawn: Option<(Arc<World>, PlayerRespawnConfig)>,
        kind: RespawnRequestKind,
        pending_token: PendingWorldChangeToken,
    ) -> Result<Self, String> {
        let fallback_rotation = (fallback_respawn_data.yaw, fallback_respawn_data.pitch);
        let (target_world, rotation, phase, fallback_respawn) =
            if let Some((personal_world, config)) = personal_respawn {
                let pos = config.respawn_data.pos();
                let request = Self::request_personal_respawn_chunks(&personal_world, pos);
                (
                    personal_world,
                    (config.respawn_data.yaw, config.respawn_data.pitch),
                    PlayerRespawnJobPhase::LoadingPersonalRespawnBlock { config, request },
                    Some((fallback_world, fallback_respawn_data)),
                )
            } else {
                let fallback_search = PlayerSpawnSearch::new(
                    &fallback_world,
                    fallback_respawn_data.pos(),
                    fallback_world.default_gamemode(),
                )?;
                (
                    fallback_world,
                    fallback_rotation,
                    PlayerRespawnJobPhase::Searching(fallback_search),
                    None,
                )
            };
        Ok(Self {
            player,
            source_world,
            fallback_respawn,
            target_world,
            rotation,
            missing_respawn_block: false,
            kind,
            pending_token,
            packet_transition: None,
            phase,
        })
    }

    fn request_personal_respawn_chunks(world: &Arc<World>, pos: BlockPos) -> ChunkRequestHandle {
        world.chunk_map.request_chunks(ChunkRequest {
            status: ChunkStatus::Full,
            positions: Self::personal_respawn_chunk_positions(pos),
            ticket_kind: ChunkTicketKind::PlayerSpawn,
        })
    }

    fn personal_respawn_chunk_positions(pos: BlockPos) -> Vec<ChunkPos> {
        let min = ChunkPos::from_block_pos(pos.offset(
            -PERSONAL_RESPAWN_SEARCH_BLOCK_RADIUS,
            0,
            -PERSONAL_RESPAWN_SEARCH_BLOCK_RADIUS,
        ));
        let max = ChunkPos::from_block_pos(pos.offset(
            PERSONAL_RESPAWN_SEARCH_BLOCK_RADIUS,
            0,
            PERSONAL_RESPAWN_SEARCH_BLOCK_RADIUS,
        ));
        let mut positions = Vec::new();
        for x in min.0.x..=max.0.x {
            for z in min.0.y..=max.0.y {
                positions.push(ChunkPos::new(x, z));
            }
        }
        positions
    }

    fn still_valid(&self) -> bool {
        !self.player.connection.closed()
            && self.player.session.is_current_player(&self.player)
            && self
                .player
                .server
                .upgrade()
                .is_some_and(|server| server.owns_online_player(&self.player))
            && self
                .player
                .is_respawn_transition_pending(self.pending_token)
            && match self.kind {
                RespawnRequestKind::Death => {
                    self.source_world.contains_player(&self.player)
                        && Player::should_process_respawn(self.player.living().health())
                }
                RespawnRequestKind::EndCredits => {
                    Arc::ptr_eq(&self.player.get_world(), &self.source_world)
                        && self.player.has_won_game()
                }
            }
    }

    fn finish_pending(&mut self) {
        self.player.finish_respawn_request(self.pending_token);
        self.finish_packet_transition();
    }

    fn finish_packet_transition(&mut self) {
        let Some(transition) = self.packet_transition.take() else {
            return;
        };
        let Some(server) = self.player.server.upgrade() else {
            return;
        };
        let Some(current_player) = self.player.session.current_player() else {
            server.discard_player_packets(&self.player);
            return;
        };
        if current_player.connection.closed() || !server.owns_online_player(&current_player) {
            server.discard_player_packets(&current_player);
            return;
        }
        if !server.finish_player_packet_transition(transition) {
            tracing::warn!(
                player = %current_player.gameprofile.name(),
                "Player respawn packet transition was no longer current"
            );
        }
    }

    fn discard_packet_transition(&mut self) {
        if self.packet_transition.take().is_some()
            && let Some(server) = self.player.server.upgrade()
        {
            server.discard_player_packets(&self.player);
        }
    }
}

impl ServerJob for PlayerRespawnJob {
    fn poll(&mut self, _context: &mut ServerJobContext) -> JobPoll {
        if !self.still_valid() {
            self.finish_pending();
            return JobPoll::Finished;
        }

        loop {
            match &mut self.phase {
                PlayerRespawnJobPhase::LoadingPersonalRespawnBlock { config, request } => {
                    match request.poll() {
                        ChunkRequestState::Pending { .. } => return JobPoll::Pending,
                        ChunkRequestState::Cancelled => {
                            self.finish_pending();
                            return JobPoll::Finished;
                        }
                        ChunkRequestState::Ready if request.ready_chunks().is_none() => {
                            return JobPoll::Pending;
                        }
                        ChunkRequestState::Ready => {}
                    }
                    if let Some(spawn) = Self::resolve_personal_respawn(
                        &self.target_world,
                        &self.player,
                        config,
                        matches!(self.kind, RespawnRequestKind::Death),
                    ) {
                        self.finish(spawn);
                        return JobPoll::Finished;
                    }

                    let Some((fallback_world, fallback_respawn_data)) =
                        self.fallback_respawn.take()
                    else {
                        self.finish_pending();
                        return JobPoll::Finished;
                    };
                    let fallback_search = match PlayerSpawnSearch::new(
                        &fallback_world,
                        fallback_respawn_data.pos(),
                        fallback_world.default_gamemode(),
                    ) {
                        Ok(search) => search,
                        Err(error) => {
                            log::error!(
                                "Failed to prepare fallback respawn for player {}: {error}",
                                self.player.gameprofile.name()
                            );
                            self.finish_pending();
                            return JobPoll::Finished;
                        }
                    };
                    self.target_world = fallback_world;
                    self.rotation = (fallback_respawn_data.yaw, fallback_respawn_data.pitch);
                    self.missing_respawn_block = true;
                    self.phase = PlayerRespawnJobPhase::Searching(fallback_search);
                }
                PlayerRespawnJobPhase::Searching(search) => {
                    match search.poll_with_time_budget(&self.target_world, POLL_TIME_BUDGET) {
                        PlayerSpawnSearchPoll::Pending => return JobPoll::Pending,
                        PlayerSpawnSearchPoll::Cancelled => {
                            self.finish_pending();
                            return JobPoll::Finished;
                        }
                        PlayerSpawnSearchPoll::Ready(position) => {
                            let spawn = DeathRespawnSpawn {
                                position,
                                rotation: self.rotation,
                                anchor_deplete_sound_pos: None,
                                missing_respawn_block: self.missing_respawn_block,
                            };
                            self.finish(spawn);
                            return JobPoll::Finished;
                        }
                    }
                }
            }
        }
    }

    fn cancel(&mut self) {
        self.finish_pending();
    }
}

impl PlayerRespawnJob {
    fn finish(&mut self, spawn: DeathRespawnSpawn) {
        let outcome = self.player.finish_respawn_replacement(
            &self.source_world,
            &self.target_world,
            spawn,
            self.pending_token,
            self.kind,
        );
        self.player.finish_respawn_request(self.pending_token);

        match outcome {
            RespawnFinish::Completed => {
                self.player.set_removed(self.kind.removal_reason());
                self.finish_packet_transition();
            }
            RespawnFinish::Aborted => self.finish_packet_transition(),
            RespawnFinish::Failed => {
                self.discard_packet_transition();
            }
        }
    }

    fn resolve_personal_respawn(
        world: &Arc<World>,
        player: &Player,
        config: &PlayerRespawnConfig,
        consume_spawn_block: bool,
    ) -> Option<DeathRespawnSpawn> {
        let pos = config.respawn_data.pos();
        let state = world.get_block_state(pos);

        if RespawnAnchorBlock::can_use_for_respawn(world, pos, state, config.forced) {
            let position = RespawnAnchorBlock::find_standup_position(world, player, pos)?;
            if RespawnAnchorBlock::should_consume_charge_after_respawn(
                config.forced,
                consume_spawn_block,
                true,
            ) {
                let _ = RespawnAnchorBlock::consume_charge(world, pos, state);
            }
            return Some(DeathRespawnSpawn {
                position,
                rotation: (yaw_towards_spawn_block(position, pos), 0.0),
                anchor_deplete_sound_pos: Some(pos),
                missing_respawn_block: false,
            });
        }

        if state.is_bed()
            && Player::bed_rule_value_allows_in_world(
                world,
                Player::bed_rule_for(world, state).can_set_spawn,
            )
        {
            let facing = state.get_value(&BlockStateProperties::HORIZONTAL_FACING);
            let position = BedBlock::find_standup_position_with_yaw(
                world,
                player,
                facing,
                pos,
                config.respawn_data.yaw,
            )?;
            return Some(DeathRespawnSpawn {
                position,
                rotation: (yaw_towards_spawn_block(position, pos), 0.0),
                anchor_deplete_sound_pos: None,
                missing_respawn_block: false,
            });
        }

        if !config.forced {
            return None;
        }
        let top_state = world.get_block_state(pos.above());
        Self::resolve_forced_respawn_fallback(
            pos,
            state,
            top_state,
            (config.respawn_data.yaw, config.respawn_data.pitch),
        )
    }

    fn resolve_forced_respawn_fallback(
        pos: BlockPos,
        state: BlockStateId,
        top_state: BlockStateId,
        rotation: (f32, f32),
    ) -> Option<DeathRespawnSpawn> {
        if !state.is_possible_to_respawn_in_this() || !top_state.is_possible_to_respawn_in_this() {
            return None;
        }
        Some(DeathRespawnSpawn {
            position: DVec3::new(
                f64::from(pos.x()) + 0.5,
                f64::from(pos.y()) + 0.1,
                f64::from(pos.z()) + 0.5,
            ),
            rotation,
            anchor_deplete_sound_pos: None,
            missing_respawn_block: false,
        })
    }
}

impl Player {
    fn begin_respawn_request(&self, kind: RespawnRequestKind) -> Option<PendingWorldChangeToken> {
        let token = self
            .base
            .reserve_world_change(Some(kind.removal_reason()))?;
        if self.begin_respawn_transition(token) {
            return Some(token);
        }

        self.finish_pending_world_change(token);
        None
    }

    fn finish_respawn_request(&self, token: PendingWorldChangeToken) {
        self.finish_respawn_transition(token);
        self.finish_pending_world_change(token);
    }

    /// Schedules a vanilla death respawn for this player.
    pub fn respawn(&self) {
        let health = self.living().health();
        if !Self::should_process_respawn(health) {
            return;
        }

        let source_world = self.get_world();
        let Some(player_arc) = source_world.players.get_by_entity_id(self.id()) else {
            return;
        };
        if !ptr::eq(player_arc.as_ref(), self) {
            return;
        }
        let Some(pending_token) = self.begin_respawn_request(RespawnRequestKind::Death) else {
            if self.is_world_change_pending() {
                self.defer_death_respawn();
            }
            return;
        };

        let Some(server) = self.server.upgrade() else {
            self.finish_respawn_request(pending_token);
            log::error!(
                "Failed to schedule respawn for player {}: server is gone",
                self.gameprofile.name()
            );
            return;
        };
        let (fallback_world, fallback_respawn_data) =
            match server.respawn_world_and_data_for_domain(source_world.domain()) {
                Ok(resolved) => resolved,
                Err(error) => {
                    self.finish_respawn_request(pending_token);
                    log::error!(
                        "Failed to schedule respawn for player {}: {error}",
                        self.gameprofile.name()
                    );
                    return;
                }
            };
        let personal_respawn = self.personal_respawn(&server, &source_world);

        let mut job = match PlayerRespawnJob::new(
            Arc::clone(&player_arc),
            source_world,
            fallback_world,
            fallback_respawn_data,
            personal_respawn,
            RespawnRequestKind::Death,
            pending_token,
        ) {
            Ok(job) => job,
            Err(error) => {
                self.finish_respawn_request(pending_token);
                log::error!(
                    "Failed to schedule respawn for player {}: {error}",
                    self.gameprofile.name()
                );
                return;
            }
        };
        let Some(packet_transition) = server.begin_player_packet_transition(&player_arc) else {
            self.finish_respawn_request(pending_token);
            return;
        };
        job.packet_transition = Some(packet_transition);
        server.jobs.spawn(job);
    }

    fn personal_respawn(
        &self,
        server: &Server,
        source_world: &World,
    ) -> Option<(Arc<World>, PlayerRespawnConfig)> {
        self.respawn_config().and_then(|config| {
            server
                .worlds
                .get(config.respawn_data.dimension())
                .filter(|world| world.domain() == source_world.domain())
                .cloned()
                .map(|world| (world, config))
        })
    }

    #[expect(
        clippy::too_many_lines,
        reason = "keeping the respawn transaction linear makes commit and rollback order explicit"
    )]
    fn finish_respawn_replacement(
        self: &Arc<Self>,
        source_world: &Arc<World>,
        target_world: &Arc<World>,
        spawn: DeathRespawnSpawn,
        pending_token: PendingWorldChangeToken,
        kind: RespawnRequestKind,
    ) -> RespawnFinish {
        let Some(server) = self.server.upgrade() else {
            return RespawnFinish::Aborted;
        };
        let valid_source = match kind {
            RespawnRequestKind::Death => {
                source_world.contains_player(self)
                    && Self::should_process_respawn(self.living().health())
            }
            RespawnRequestKind::EndCredits => {
                !source_world.contains_player(self)
                    && Arc::ptr_eq(&self.get_world(), source_world)
                    && self.has_won_game()
            }
        };
        if self.connection.closed()
            || !self.is_respawn_transition_pending(pending_token)
            || !self.session.is_current_player(self)
            || !server.owns_online_player(self)
            || !valid_source
        {
            return RespawnFinish::Aborted;
        }

        assert_eq!(
            self.remove_all_menus_with_disposition(MenuItemDisposition::Drop),
            MenuRemovalStatus::Complete,
            "respawn menu cleanup must run outside a menu callback"
        );
        self.detach_relationships_for_respawn();

        if kind == RespawnRequestKind::EndCredits {
            self.set_won_game(false);
        }

        let restore_all = kind == RespawnRequestKind::EndCredits;
        let transfer_inventory = restore_all
            || target_world.get_game_rule(&KEEP_INVENTORY)
            || self.game_mode() == GameType::Spectator;
        let replacement = self.new_respawn_replacement(
            Arc::clone(target_world),
            restore_all,
            transfer_inventory,
            !spawn.missing_respawn_block,
        );

        let same_world = Arc::ptr_eq(source_world, target_world);
        if kind == RespawnRequestKind::Death
            && !source_world.detach_player_for_respawn(self, same_world)
        {
            tracing::error!(
                player = %self.gameprofile.name(),
                "Closing connection: failed to detach player from source world for respawn"
            );
            self.connection.close();
            return RespawnFinish::Failed;
        }

        replacement.handle_missing_respawn_block(spawn.missing_respawn_block);
        let reason = match kind {
            RespawnRequestKind::Death => ResetReason::Respawn,
            RespawnRequestKind::EndCredits => ResetReason::EndCredits,
        };
        replacement.prepare_respawn_replacement(reason);
        replacement.experience.lock().dirty = true;
        replacement.synchronize_respawn_replacement(spawn.position, spawn.rotation);
        replacement.send_experience_packet_if_dirty();

        let expected_world_player =
            (kind == RespawnRequestKind::Death && same_world).then_some(self);
        if !target_world.install_respawned_player(Arc::clone(&replacement), expected_world_player) {
            tracing::error!(
                player = %self.gameprofile.name(),
                "Closing connection: failed to install respawned player in target world"
            );
            self.connection.close();
            return RespawnFinish::Failed;
        }

        if !server.replace_online_player(self, Arc::clone(&replacement)) {
            tracing::error!(
                player = %self.gameprofile.name(),
                "Closing connection: failed to replace online player with respawn replacement"
            );
            self.connection.close();
            if !target_world.remove_respawned_player(&replacement) {
                tracing::error!(
                    player = %self.gameprofile.name(),
                    world = %target_world.key,
                    "Failed to remove a respawn replacement after online-player commit failed"
                );
            }
            return RespawnFinish::Failed;
        }

        let _ = replacement.mark_joined_world();
        if !self.session.replace_player(self, &replacement) {
            tracing::error!(
                player = %self.gameprofile.name(),
                "Closing connection: failed to rebind session to respawn replacement"
            );
            self.connection.close();
            if !server.rollback_respawn_online_player(&replacement, Arc::clone(self))
                && server.remove_online_player_sync(&replacement).is_none()
            {
                tracing::error!(
                    player = %self.gameprofile.name(),
                    "Failed to remove or roll back online-player ownership after respawn session bind failed"
                );
            }
            if !target_world.remove_respawned_player(&replacement) {
                tracing::error!(
                    player = %self.gameprofile.name(),
                    world = %target_world.key,
                    "Failed to remove a respawn replacement after session bind failed"
                );
            }
            return RespawnFinish::Failed;
        }

        self.rebind_ender_pearls_to(&replacement);

        server.resend_player_context(&replacement);

        if kind == RespawnRequestKind::Death
            && let Some(pos) = spawn.anchor_deplete_sound_pos
            && target_world.get_block_state(pos).get_block() == &vanilla_blocks::RESPAWN_ANCHOR
        {
            replacement.send_packet(CSound::new(
                &sound_events::BLOCK_RESPAWN_ANCHOR_DEPLETE,
                SoundSource::Blocks,
                pos.0.as_dvec3(),
                1.0,
                1.0,
                rand::random(),
            ));
        }

        RespawnFinish::Completed
    }

    fn handle_missing_respawn_block(&self, missing_respawn_block: bool) {
        if !missing_respawn_block {
            return;
        }
        self.set_respawn_position(None, false);
        self.send_packet(CGameEvent {
            event: GameEventType::NoRespawnBlockAvailable,
            data: 0.0,
        });
    }

    fn detach_relationships_for_respawn(&self) {
        for passenger in self.passengers() {
            passenger.stop_riding();
        }
        self.stop_riding();
        self.base.set_boarding_cooldown(0);
    }

    /// Handles the client commands sent while in play.
    pub fn handle_client_command(self: &Arc<Self>, action: ClientCommandAction) {
        self.reset_last_action_time();
        match action {
            ClientCommandAction::PerformRespawn => {
                if self.has_won_game() {
                    self.respawn_after_end_credits();
                } else {
                    self.respawn();
                }
            }
            ClientCommandAction::RequestStats => self.send_stats(),
            ClientCommandAction::RequestGameRuleValues => self.send_game_rule_values(),
        }
    }

    /// Sends the current game rule values to a player with gamerule permission.
    fn send_game_rule_values(self: &Arc<Self>) {
        let permission = match PermissionKey::parse("minecraft.command.gamerule") {
            Ok(key) => PermissionExpr::key(key),
            Err(error) => {
                log::error!("invalid built-in gamerule permission key: {error}");
                return;
            }
        };
        if !self.has_permission(&permission) {
            log::warn!(
                "Player {} tried to request game rule values without permission",
                self.gameprofile.name()
            );
            return;
        }

        let world = self.get_world();
        let values = REGISTRY
            .game_rules
            .iter()
            .map(|(_, rule)| {
                let value = world.get_erased_game_rule(rule);
                (rule.key().clone(), value.to_string())
            })
            .collect();
        self.send_packet(CGameRuleValues { values });
    }

    /// Vanilla accepts a client respawn request only when player health is dead-or-dying.
    /// Steel's death-processed guard is not respawn authority.
    #[must_use]
    pub(in crate::player) const fn should_process_respawn(health: f32) -> bool {
        health <= 0.0
    }

    /// Returns whether this player has already seen the End credits screen.
    #[must_use]
    pub fn has_seen_credits(&self) -> bool {
        self.seen_credits.load(Ordering::Relaxed)
    }

    /// Sets whether this player has seen the End credits screen.
    pub fn set_seen_credits(&self, seen_credits: bool) {
        self.seen_credits.store(seen_credits, Ordering::Relaxed);
    }

    #[must_use]
    pub(crate) fn has_won_game(&self) -> bool {
        self.won_game.load(Ordering::Relaxed)
    }

    pub(crate) fn set_won_game(&self, won_game: bool) {
        self.won_game.store(won_game, Ordering::Relaxed);
    }

    /// Starts the vanilla End credits flow.
    pub(crate) fn show_end_credits(&self) {
        if self.has_won_game() {
            return;
        }

        let world = self.get_world();
        let Some(player) = world.players.get_by_entity_id(self.id()) else {
            return;
        };
        if !ptr::eq(player.as_ref(), self) {
            return;
        }
        let Some(pending_token) = player.begin_pending_world_change() else {
            return;
        };

        assert_eq!(
            player.remove_all_menus(),
            MenuRemovalStatus::Complete,
            "End credits menu removal must run outside a menu callback"
        );
        let detached = world.detach_player_for_respawn(&player, false);
        player.finish_pending_world_change(pending_token);
        if !detached {
            return;
        }

        player.set_removed(RemovalReason::ChangedWorld);
        player.living().recheck_combat_status();
        player.set_won_game(true);
        player.send_packet(CGameEvent {
            event: GameEventType::WinGame,
            data: 0.0,
        });
        player.set_seen_credits(true);
    }

    fn respawn_after_end_credits(self: &Arc<Self>) {
        if !self.has_won_game() {
            return;
        }

        let source_world = self.get_world();
        let Some(server) = self.server.upgrade() else {
            log::error!(
                "Failed to schedule End credits respawn for player {}: server is gone",
                self.gameprofile.name()
            );
            return;
        };
        if !server.owns_online_player(self) {
            return;
        }
        let Some(pending_token) = self.begin_respawn_request(RespawnRequestKind::EndCredits) else {
            return;
        };
        let (target_world, respawn_data) =
            match server.respawn_world_and_data_for_domain(source_world.domain()) {
                Ok(resolved) => resolved,
                Err(error) => {
                    self.finish_respawn_request(pending_token);
                    log::error!(
                        "Failed to schedule End credits respawn for player {}: {error}",
                        self.gameprofile.name()
                    );
                    return;
                }
            };
        let personal_respawn = self.personal_respawn(&server, &source_world);

        let mut job = match PlayerRespawnJob::new(
            Arc::clone(self),
            source_world,
            target_world,
            respawn_data,
            personal_respawn,
            RespawnRequestKind::EndCredits,
            pending_token,
        ) {
            Ok(job) => job,
            Err(error) => {
                self.finish_respawn_request(pending_token);
                log::error!(
                    "Failed to schedule End credits respawn for player {}: {error}",
                    self.gameprofile.name()
                );
                return;
            }
        };
        let Some(packet_transition) = server.begin_player_packet_transition(self) else {
            self.finish_respawn_request(pending_token);
            return;
        };
        job.packet_transition = Some(packet_transition);
        server.jobs.spawn(job);
    }
}

#[cfg(test)]
mod tests {
    use steel_utils::{BlockPos, ChunkPos};

    use super::PlayerRespawnJob;

    #[test]
    fn personal_respawn_loads_only_chunks_touched_by_standup_search() {
        assert_eq!(
            PlayerRespawnJob::personal_respawn_chunk_positions(BlockPos::new(8, 64, 8)),
            [ChunkPos::new(0, 0)]
        );

        assert_eq!(
            PlayerRespawnJob::personal_respawn_chunk_positions(BlockPos::new(13, 64, 13)),
            [
                ChunkPos::new(0, 0),
                ChunkPos::new(0, 1),
                ChunkPos::new(1, 0),
                ChunkPos::new(1, 1),
            ]
        );
    }
}
