//! This module contains the `JavaConnection` struct, which is used to represent a connection to a Java client.
use std::io::Cursor;
use std::iter::from_fn;
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use text_components::TextComponent;
use text_components::content::Resolvable;
use text_components::custom::CustomData;
use text_components::resolving::TextResolutor;
use tokio::io::{AsyncRead, AsyncWrite, BufReader, BufWriter};
use tokio::select;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use steel_protocol::packet_reader::TCPNetworkDecoder;
use steel_protocol::packet_traits::{ClientPacket, CompressionInfo, EncodedPacket, ServerPacket};
use steel_protocol::packet_writer::TCPNetworkEncoder;
use steel_protocol::packets::common::{
    CDisconnect, CKeepAlive, CPongResponse, SClientInformation, SCustomPayload, SKeepAlive,
    SPingRequest,
};
use steel_protocol::packets::game::{
    CBundleDelimiter, CCommandSuggestions, ClientCommandAction, PlayerAction, PlayerCommandAction,
    SAcceptTeleportation, SAttack, SChangeDifficulty, SChangeGameMode, SChat, SChatAck,
    SChatCommand, SChatCommandSigned, SChatSessionUpdate, SChunkBatchReceived, SClientCommand,
    SClientTickEnd, SCommandSuggestion, SContainerButtonClick, SContainerClick, SContainerClose,
    SContainerSlotStateChanged, SInteract, SMovePlayer, SMovePlayerPos, SMovePlayerPosRot,
    SMovePlayerRot, SMovePlayerStatusOnly, SMoveVehicle, SPickItemFromBlock, SPickItemFromEntity,
    SPlayerAbilities, SPlayerAction, SPlayerCommand, SPlayerInput, SPlayerLoad, SPunch,
    SRenameItem, SSeenAdvancement, SSetBeacon, SSetCarriedItem, SSetCreativeModeSlot, SSignUpdate,
    SSpectatorAction, SUseItem, SUseItemOn,
};
use steel_protocol::utils::{ConnectionProtocol, PacketError, RawPacket};
use steel_registry::packets::play;
use steel_utils::locks::{AsyncMutex, SyncMutex};
use steel_utils::text::DisplayResolutor;
use steel_utils::translations;

use crate::command::handle_client_request;
use crate::player::connection::{
    NetworkConnection, OUTBOUND_BATCH_SIZE, OUTBOUND_WRITE_TIMEOUT, WriteTimeout,
    write_outbound_batch,
};
use crate::player::{Player, PlayerSession};
use crate::server::Server;

/// Boxed read half of a Java client transport (a TCP socket or an in-memory pipe).
pub type JavaTransportRead = Box<dyn AsyncRead + Send + Unpin>;
/// Boxed write half of a Java client transport.
pub type JavaTransportWrite = Box<dyn AsyncWrite + Send + Unpin>;
/// Packet decoder over the read half of a Java client transport.
pub type JavaNetworkReader = TCPNetworkDecoder<BufReader<JavaTransportRead>>;
/// Shared Java socket writer.
pub type JavaNetworkWriter =
    Arc<AsyncMutex<Option<TCPNetworkEncoder<BufWriter<WriteTimeout<JavaTransportWrite>>>>>>;

/// Play queue budget per connection, excluding the batch being written.
const MAX_OUTBOUND_QUEUED_BYTES: usize = 64 * 1024 * 1024;

const DISCONNECT_FLUSH_TIMEOUT: Duration = Duration::from_secs(1);

/// Payload of an outbound queue message for Java connections.
pub(crate) enum OutboundPacketKind {
    /// Normal packet write that may be interrupted by connection shutdown.
    Packet(EncodedPacket),
    /// An atomic bundle: delimiters and sub-packets written consecutively, without
    /// interleaving other messages.
    Bundle(Vec<EncodedPacket>),
    /// Final disconnect packet that is flushed on a bounded best-effort basis.
    Disconnect {
        packet: EncodedPacket,
        source: DisconnectSource,
    },
}

pub(crate) enum DisconnectSource {
    Requested,
    OutboundBudget,
}

/// Outbound packet queue message for Java connections.
pub struct OutboundPacket {
    pub(crate) kind: OutboundPacketKind,
    tracked_bytes: usize,
}

impl OutboundPacket {
    /// Creates an untracked single-packet message (e.g. for pre-play phases).
    #[must_use]
    pub const fn packet(packet: EncodedPacket) -> Self {
        Self {
            kind: OutboundPacketKind::Packet(packet),
            tracked_bytes: 0,
        }
    }

    #[must_use]
    pub(crate) const fn bundle(bundle: Vec<EncodedPacket>) -> Self {
        Self {
            kind: OutboundPacketKind::Bundle(bundle),
            tracked_bytes: 0,
        }
    }

    #[must_use]
    pub(crate) const fn disconnect(packet: EncodedPacket, source: DisconnectSource) -> Self {
        Self {
            kind: OutboundPacketKind::Disconnect { packet, source },
            tracked_bytes: 0,
        }
    }

    /// Returns whether this message is a disconnect packet.
    #[must_use]
    pub const fn is_disconnect(&self) -> bool {
        matches!(self.kind, OutboundPacketKind::Disconnect { .. })
    }

    /// Consumes the message and returns the encoded disconnect packet if it is one.
    #[must_use]
    pub fn into_disconnect(self) -> Option<EncodedPacket> {
        match self.kind {
            OutboundPacketKind::Disconnect { packet, .. } => Some(packet),
            OutboundPacketKind::Packet(_) | OutboundPacketKind::Bundle(_) => None,
        }
    }

    fn encoded_bytes(&self) -> usize {
        match &self.kind {
            OutboundPacketKind::Packet(packet) => packet.encoded_data.len(),
            OutboundPacketKind::Bundle(bundle) => {
                bundle.iter().map(|packet| packet.encoded_data.len()).sum()
            }

            // The final disconnect must fit even when the queue is full.
            OutboundPacketKind::Disconnect { .. } => 0,
        }
    }

    const fn tracked_bytes(&self) -> usize {
        self.tracked_bytes
    }
}

/// A decoded play packet whose handler runs in the server's inter-tick packet phase.
pub(crate) struct ScheduledPlayPacket(ScheduledPlayPacketKind);

/// Cross-player concurrency permitted for a scheduled packet handler.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ScheduledPacketExecution {
    /// The handler may overlap handlers for other players, but never its own player lane.
    ///
    /// Shared mutations must be fully linearized by their resource locks, and the handler must
    /// tolerate cross-player execution order differing from packet submission order.
    PlayerLocal,
    /// The handler may overlap player-local work, but not another serialized handler. Serialized
    /// handlers start in global packet submission order.
    Serialized,
    /// The handler is a global submission-order barrier and must not overlap scheduled work.
    Exclusive,
}

enum ScheduledPlayPacketKind {
    AcceptTeleportation(SAcceptTeleportation),
    Attack(SAttack),
    Interact(SInteract),
    CustomPayload(SCustomPayload),
    Chat(Box<SChat>),
    ChatAck(SChatAck),
    ChatSessionUpdate(SChatSessionUpdate),
    ClientInformation(SClientInformation),
    ClientTickEnd,
    MovePlayer(SMovePlayer),
    MoveVehicle(SMoveVehicle),
    PlayerLoaded,
    ChatCommand(SChatCommand),
    ChatCommandSigned(SChatCommandSigned),
    CommandSuggestion(SCommandSuggestion),
    ContainerButtonClick(SContainerButtonClick),
    ContainerClick(SContainerClick),
    ContainerClose(SContainerClose),
    ContainerSlotStateChanged(SContainerSlotStateChanged),
    SetCreativeModeSlot(SSetCreativeModeSlot),
    PlayerInput(SPlayerInput),
    PlayerCommand(SPlayerCommand),
    PlayerAbilities(SPlayerAbilities),
    RenameItem(SRenameItem),
    UseItemOn(SUseItemOn),
    UseItem(SUseItem),
    SetBeacon(SSetBeacon),
    SetCarriedItem(SSetCarriedItem),
    Punch(SPunch),
    PlayerAction(SPlayerAction),
    PickItemFromBlock(SPickItemFromBlock),
    PickItemFromEntity(SPickItemFromEntity),
    SignUpdate(SSignUpdate),
    SpectatorAction(SSpectatorAction),
    ClientCommand(SClientCommand),
    ChangeGameMode(SChangeGameMode),
    ChangeDifficulty(SChangeDifficulty),
    UpdateSelectedTab(SSeenAdvancement),
}

enum ImmediatePlayPacket {
    KeepAlive(SKeepAlive),
    PingRequest(SPingRequest),
    ChunkBatchReceived(SChunkBatchReceived),
    Unknown(i32),
}

enum DecodedPlayPacket {
    Scheduled(ScheduledPlayPacket),
    Immediate(ImmediatePlayPacket),
}

impl ScheduledPlayPacket {
    /// Returns whether this packet acknowledges target-world synchronization.
    pub(crate) const fn is_domain_handshake_packet(&self) -> bool {
        matches!(
            self.0,
            ScheduledPlayPacketKind::AcceptTeleportation(_) | ScheduledPlayPacketKind::PlayerLoaded
        )
    }

    /// Returns whether this is the death screen's one-shot respawn request.
    pub(crate) const fn is_perform_respawn(&self) -> bool {
        matches!(
            self.0,
            ScheduledPlayPacketKind::ClientCommand(SClientCommand {
                action: ClientCommandAction::PerformRespawn,
            })
        )
    }

    #[cfg(test)]
    pub(crate) const fn perform_respawn_for_test() -> Self {
        Self(ScheduledPlayPacketKind::ClientCommand(SClientCommand {
            action: ClientCommandAction::PerformRespawn,
        }))
    }

    /// Returns the handler's audited cross-player concurrency class.
    ///
    /// This match is intentionally exhaustive so every newly implemented packet requires an
    /// explicit concurrency decision.
    pub(crate) const fn execution(&self) -> ScheduledPacketExecution {
        match &self.0 {
            // These handlers touch player-owned state or use an individually linearizable shared
            // operation. The player lane preserves same-player order.
            ScheduledPlayPacketKind::ChatSessionUpdate(_)
            | ScheduledPlayPacketKind::ClientInformation(_)
            | ScheduledPlayPacketKind::ClientTickEnd
            | ScheduledPlayPacketKind::PlayerLoaded
            | ScheduledPlayPacketKind::ChatCommand(_)
            | ScheduledPlayPacketKind::ChatCommandSigned(_)
            | ScheduledPlayPacketKind::CommandSuggestion(_)
            | ScheduledPlayPacketKind::SetCreativeModeSlot(_)
            | ScheduledPlayPacketKind::PlayerInput(_)
            | ScheduledPlayPacketKind::PlayerAbilities(_)
            | ScheduledPlayPacketKind::Punch(_)
            | ScheduledPlayPacketKind::PickItemFromBlock(_)
            | ScheduledPlayPacketKind::ClientCommand(_) => ScheduledPacketExecution::PlayerLocal,
            ScheduledPlayPacketKind::PlayerCommand(packet) => match packet.action {
                PlayerCommandAction::StartSprinting
                | PlayerCommandAction::StopSprinting
                | PlayerCommandAction::StartFallFlying => ScheduledPacketExecution::PlayerLocal,
                PlayerCommandAction::LeaveBed => ScheduledPacketExecution::Serialized,
                // These handlers are not implemented, so their eventual vehicle transaction
                // cannot yet be audited against concurrently player-local work.
                PlayerCommandAction::StartRidingJump
                | PlayerCommandAction::StopRidingJump
                | PlayerCommandAction::OpenVehicleInventory => ScheduledPacketExecution::Exclusive,
            },
            ScheduledPlayPacketKind::PlayerAction(packet) => match packet.action {
                PlayerAction::AbortDestroyBlock => ScheduledPacketExecution::PlayerLocal,
                PlayerAction::StartDestroyBlock
                | PlayerAction::ChangeDestroyDirection
                | PlayerAction::StopDestroyBlock
                | PlayerAction::DropAllItems
                | PlayerAction::DropItem
                | PlayerAction::CancelUseItem
                | PlayerAction::SwapItemWithOffhand => ScheduledPacketExecution::Serialized,
                // Active-use release may invoke item behavior and mutate inventory, while stab
                // spans independently locked targets; neither can overlap player-local work.
                PlayerAction::ReleaseUseItem | PlayerAction::Stab => {
                    ScheduledPacketExecution::Exclusive
                }
            },
            // Position, world, menu, chat, and domain mutations may overlap player-local work but
            // retain one global mutation order matching the packet submission order.
            ScheduledPlayPacketKind::AcceptTeleportation(_)
            | ScheduledPlayPacketKind::Chat(_)
            | ScheduledPlayPacketKind::ChatAck(_)
            | ScheduledPlayPacketKind::MovePlayer(_)
            | ScheduledPlayPacketKind::MoveVehicle(_)
            | ScheduledPlayPacketKind::ContainerClick(_)
            | ScheduledPlayPacketKind::ContainerClose(_)
            | ScheduledPlayPacketKind::SetCarriedItem(_)
            | ScheduledPlayPacketKind::RenameItem(_)
            | ScheduledPlayPacketKind::UseItemOn(_)
            | ScheduledPlayPacketKind::UseItem(_)
            | ScheduledPlayPacketKind::PickItemFromEntity(_)
            | ScheduledPlayPacketKind::SignUpdate(_)
            | ScheduledPlayPacketKind::SpectatorAction(_)
            | ScheduledPlayPacketKind::ChangeGameMode(_)
            | ScheduledPlayPacketKind::ChangeDifficulty(_)
            | ScheduledPlayPacketKind::UpdateSelectedTab(_) => ScheduledPacketExecution::Serialized,
            // Combat spans source and target state, custom payloads have no constrained resource
            // contract, and the unimplemented menu handlers have no auditable transaction yet.
            ScheduledPlayPacketKind::Attack(_)
            | ScheduledPlayPacketKind::Interact(_)
            | ScheduledPlayPacketKind::CustomPayload(_)
            | ScheduledPlayPacketKind::ContainerButtonClick(_)
            | ScheduledPlayPacketKind::SetBeacon(_)
            | ScheduledPlayPacketKind::ContainerSlotStateChanged(_) => {
                ScheduledPacketExecution::Exclusive
            }
        }
    }

    pub(crate) const fn can_process_before_join(&self) -> bool {
        matches!(
            &self.0,
            ScheduledPlayPacketKind::AcceptTeleportation(_)
                | ScheduledPlayPacketKind::ClientInformation(_)
                | ScheduledPlayPacketKind::ClientTickEnd
                | ScheduledPlayPacketKind::CustomPayload(_)
                | ScheduledPlayPacketKind::ChatAck(_)
                | ScheduledPlayPacketKind::ChatSessionUpdate(_)
                | ScheduledPlayPacketKind::PlayerLoaded
        )
    }

    #[expect(
        clippy::too_many_lines,
        reason = "single match dispatch over all implemented play packets keeps protocol routing auditable"
    )]
    pub(crate) fn handle(self, player: Arc<Player>, server: &Arc<Server>) {
        if !player.has_joined_world() && !self.can_process_before_join() {
            return;
        }

        match self.0 {
            ScheduledPlayPacketKind::AcceptTeleportation(packet) => {
                player.handle_accept_teleportation(packet);
            }
            ScheduledPlayPacketKind::Attack(packet) => player.handle_attack(packet),
            ScheduledPlayPacketKind::Interact(packet) => player.handle_interact(packet),
            ScheduledPlayPacketKind::CustomPayload(packet) => {
                player.handle_custom_payload(packet);
            }
            ScheduledPlayPacketKind::Chat(packet) => {
                player.handle_chat(*packet);
            }
            ScheduledPlayPacketKind::ChatAck(packet) => player.handle_chat_ack(packet),
            ScheduledPlayPacketKind::ChatSessionUpdate(packet) => {
                player.handle_chat_session_update(packet);
            }
            ScheduledPlayPacketKind::ClientInformation(packet) => {
                player.handle_client_information(packet);
            }
            ScheduledPlayPacketKind::ClientTickEnd => player.handle_client_tick_end(),
            ScheduledPlayPacketKind::MovePlayer(packet) => player.handle_move_player(packet),
            ScheduledPlayPacketKind::MoveVehicle(packet) => player.handle_move_vehicle(packet),
            ScheduledPlayPacketKind::PlayerLoaded => {
                if player.mark_client_loaded_from_network() {
                    player.send_inventory_to_remote();
                }
            }
            ScheduledPlayPacketKind::ChatCommand(packet) => {
                player.handle_command(packet, server);
            }
            ScheduledPlayPacketKind::ChatCommandSigned(packet) => {
                player.handle_signed_command(packet, server);
            }
            ScheduledPlayPacketKind::CommandSuggestion(packet) => {
                if server
                    .submit_command_suggestions(Arc::clone(&player), packet.id, packet.command)
                    .is_err()
                {
                    player.send_packet(CCommandSuggestions::new(packet.id, 0, 0, Vec::new()));
                }
            }
            ScheduledPlayPacketKind::ContainerButtonClick(packet) => {
                player.handle_container_button_click(packet);
            }
            ScheduledPlayPacketKind::SetBeacon(packet) => {
                player.handle_set_beacon_packet(packet);
            }
            ScheduledPlayPacketKind::ContainerClick(packet) => {
                player.handle_container_click(packet);
            }
            ScheduledPlayPacketKind::ContainerClose(packet) => {
                player.handle_container_close(packet);
            }
            ScheduledPlayPacketKind::ContainerSlotStateChanged(packet) => {
                player.handle_container_slot_state_changed(packet);
            }
            ScheduledPlayPacketKind::SetCreativeModeSlot(packet) => {
                player.handle_set_creative_mode_slot(packet);
            }
            ScheduledPlayPacketKind::PlayerInput(packet) => player.handle_player_input(packet),
            ScheduledPlayPacketKind::PlayerCommand(packet) => {
                player.handle_player_command(packet);
            }
            ScheduledPlayPacketKind::PlayerAbilities(packet) => {
                player.handle_player_abilities(packet);
            }
            ScheduledPlayPacketKind::RenameItem(packet) => player.handle_rename_item(packet),
            ScheduledPlayPacketKind::UseItemOn(packet) => player.handle_use_item_on(packet),
            ScheduledPlayPacketKind::UseItem(packet) => player.handle_use_item(packet),
            ScheduledPlayPacketKind::SetCarriedItem(packet) => {
                player.handle_set_carried_item(packet);
            }
            ScheduledPlayPacketKind::Punch(packet) => player.handle_punch(&packet),
            ScheduledPlayPacketKind::PlayerAction(packet) => {
                player.handle_player_action(packet);
            }
            ScheduledPlayPacketKind::PickItemFromBlock(packet) => {
                player.handle_pick_item_from_block(packet);
            }
            ScheduledPlayPacketKind::PickItemFromEntity(packet) => {
                player.handle_pick_item_from_entity(packet);
            }
            ScheduledPlayPacketKind::SignUpdate(packet) => player.handle_sign_update(packet),
            ScheduledPlayPacketKind::SpectatorAction(packet) => {
                player.handle_spectator_action(packet);
            }
            ScheduledPlayPacketKind::ClientCommand(packet) => {
                player.handle_client_command(packet.action);
            }
            ScheduledPlayPacketKind::ChangeGameMode(packet) => {
                handle_client_request(&player, server, packet.gamemode);
            }
            ScheduledPlayPacketKind::ChangeDifficulty(packet) => {
                player.handle_change_difficulty(packet.difficulty);
            }
            ScheduledPlayPacketKind::UpdateSelectedTab(packet) => {
                player.handle_seen_advancement(packet);
            }
        }
    }
}

/// Builder for creating packet bundles.
///
/// Used with [`JavaConnection::send_bundle`] to send multiple packets atomically.
pub struct BundleBuilder {
    packets: Vec<EncodedPacket>,
    compression: Option<CompressionInfo>,
}

impl BundleBuilder {
    /// Creates a new `BundleBuilder` with the given compression settings.
    #[must_use]
    pub const fn new(compression: Option<CompressionInfo>) -> Self {
        Self {
            packets: Vec::new(),
            compression,
        }
    }

    /// Adds a packet to the bundle.
    ///
    /// # Panics
    /// Panics if the packet fails to encode.
    pub fn add<P: ClientPacket>(&mut self, packet: P) {
        let encoded = EncodedPacket::from_bare(packet, self.compression, ConnectionProtocol::Play)
            .expect("Failed to encode packet");
        self.packets.push(encoded);
    }

    /// Consumes the builder and returns the collected encoded packets.
    #[must_use]
    pub fn into_packets(self) -> Vec<EncodedPacket> {
        self.packets
    }
}

#[expect(
    clippy::struct_field_names,
    reason = "alive_ prefix is intentional to group related keep-alive fields"
)]
struct KeepAliveTracker {
    alive_time: u64,
    alive_pending: bool,
    alive_id: u64,
}

/// A connection to a Java client.
pub struct JavaConnection {
    outgoing_packets: UnboundedSender<OutboundPacket>,
    cancel_token: CancellationToken,
    compression: Option<CompressionInfo>,
    network_writer: JavaNetworkWriter,
    id: u64,
    outbound_queued_bytes: AtomicUsize,
    remote_address: IpAddr,

    session: Arc<PlayerSession>,
    keep_alive_tracker: SyncMutex<KeepAliveTracker>,
    latency: SyncMutex<u32>,
}

impl JavaConnection {
    /// builds the shared packet writer used from handshake through play
    #[must_use]
    pub fn new_network_writer(transport: JavaTransportWrite) -> JavaNetworkWriter {
        let transport = WriteTimeout::new(transport, OUTBOUND_WRITE_TIMEOUT);

        Arc::new(AsyncMutex::new(Some(TCPNetworkEncoder::new(
            BufWriter::new(transport),
        ))))
    }

    /// Creates a new `JavaConnection`.
    pub const fn new(
        outgoing_packets: UnboundedSender<OutboundPacket>,
        cancel_token: CancellationToken,
        compression: Option<CompressionInfo>,
        network_writer: JavaNetworkWriter,
        id: u64,
        remote_address: IpAddr,
        session: Arc<PlayerSession>,
    ) -> Self {
        Self {
            outgoing_packets,
            cancel_token,
            compression,
            network_writer,
            id,
            outbound_queued_bytes: AtomicUsize::new(0),
            session,
            remote_address,
            keep_alive_tracker: SyncMutex::new(KeepAliveTracker {
                alive_time: 0,
                alive_pending: false,
                alive_id: 0,
            }),
            latency: SyncMutex::new(0),
        }
    }

    async fn finish_disconnect(&self, disconnect_packet: Option<EncodedPacket>) {
        let finish = async {
            let Some(mut network_writer) = self.network_writer.lock().await.take() else {
                return Ok(());
            };
            let Some(packet) = disconnect_packet else {
                return Ok(());
            };
            network_writer.write_packet(&packet).await
        };

        match timeout(DISCONNECT_FLUSH_TIMEOUT, finish).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => log::debug!(
                "Best-effort disconnect write for client {} failed: {error}",
                self.id
            ),
            Err(_) => log::debug!(
                "Best-effort disconnect write for client {} timed out",
                self.id
            ),
        }
    }

    /// Ticks the connection.
    pub fn tick(&self) {
        self.keep_connection_alive();
    }

    fn keep_connection_alive(&self) {
        let mut tracker = self.keep_alive_tracker.lock();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("System time before UNIX EPOCH")
            .as_millis() as u64;

        if now - tracker.alive_time >= 15000 {
            if tracker.alive_pending {
                tracing::warn!(
                    player = %self.log_name(),
                    challenge = tracker.alive_id,
                    elapsed_ms = now - tracker.alive_time,
                    latency_ms = self.latency(),
                    "Keep-alive timeout: no reply to challenge"
                );
                self.disconnect(translations::DISCONNECT_TIMEOUT.msg());
            } else {
                tracker.alive_pending = true;
                tracker.alive_id = now;
                tracker.alive_time = now;
                self.send_packet(CKeepAlive::new(tracker.alive_id as i64));
            }
        }
    }

    /// Handles a keep alive packet.
    #[expect(
        clippy::cast_possible_truncation,
        reason = "latency saturates at u32::MAX ms (~49 days), which is unreachable in practice"
    )]
    fn handle_keep_alive(&self, packet: SKeepAlive) {
        let mut tracker = self.keep_alive_tracker.lock();
        if tracker.alive_pending && packet.id as u64 == tracker.alive_id {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("System time before UNIX EPOCH")
                .as_millis() as u64;

            let time = now.saturating_sub(tracker.alive_time) as u32;
            tracker.alive_pending = false;
            drop(tracker);
            let mut latency = self.latency.lock();
            *latency = (*latency * 3 + time) / 4;
        } else {
            tracing::warn!(
                player = %self.log_name(),
                received = packet.id,
                expected = tracker.alive_id,
                pending = tracker.alive_pending,
                "Unexpected keep-alive reply"
            );
            drop(tracker);
            self.disconnect(translations::DISCONNECT_TIMEOUT.msg());
        }
    }

    fn log_name(&self) -> String {
        self.session.current_player().map_or_else(
            || format!("client {}", self.id),
            |player| player.gameprofile.name().to_owned(),
        )
    }

    /// Returns the current latency in milliseconds.
    /// This is a smoothed average calculated from keep-alive round-trip times.
    #[must_use]
    pub fn latency(&self) -> i32 {
        *self.latency.lock() as i32
    }

    /// Disconnects the client.
    pub fn disconnect(&self, reason: impl Into<TextComponent>) {
        self.disconnect_with_source(reason.into(), DisconnectSource::Requested);
    }

    fn disconnect_with_source(&self, reason: TextComponent, source: DisconnectSource) {
        if !self.closed() {
            tracing::info!(
                player = %self.log_name(),
                reason = %reason.to_plain(&DisplayResolutor),
                "Lost connection"
            );
        }
        let packet = match EncodedPacket::from_bare(
            CDisconnect::new(&reason, self),
            self.compression,
            ConnectionProtocol::Play,
        ) {
            Ok(packet) => packet,
            Err(err) => {
                log::warn!(
                    "Failed to encode disconnect packet for client {}: {err}",
                    self.id
                );
                self.close();
                return;
            }
        };
        if self
            .outgoing_packets
            .send(OutboundPacket::disconnect(packet, source))
            .is_err()
        {
            self.close();
            return;
        }
        self.close();
    }

    fn queue_outbound(&self, mut outbound: OutboundPacket) {
        if self.closed() {
            return;
        }

        let bytes = outbound.encoded_bytes();
        if self
            .outbound_queued_bytes
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |queued| {
                queued
                    .checked_add(bytes)
                    .filter(|&total| total <= MAX_OUTBOUND_QUEUED_BYTES)
            })
            .is_err()
        {
            log::warn!(
                "Disconnecting client {} exceeding outbound buffer limit",
                self.id
            );

            self.disconnect_with_source(
                translations::DISCONNECT_TIMEOUT.msg().into(),
                DisconnectSource::OutboundBudget,
            );

            return;
        }

        outbound.tracked_bytes = bytes;
        if self.outgoing_packets.send(outbound).is_err() {
            self.outbound_queued_bytes
                .fetch_sub(bytes, Ordering::Relaxed);
            self.close();
        }
    }

    fn release_dequeued_bytes(&self, batch: &[OutboundPacket]) {
        let dequeued: usize = batch.iter().map(OutboundPacket::tracked_bytes).sum();
        if dequeued > 0 {
            self.outbound_queued_bytes
                .fetch_sub(dequeued, Ordering::Relaxed);
        }
    }

    /// Sends a packet to the client.
    ///
    /// # Panics
    /// - If the packet fails to be encoded.
    pub fn send_packet<P: ClientPacket>(&self, packet: P) {
        let packet = EncodedPacket::from_bare(packet, self.compression, ConnectionProtocol::Play)
            .expect("Failed to encode packet");
        self.send_encoded_packet(packet);
    }

    /// Sends an encoded packet to the client.
    pub fn send_encoded_packet(&self, packet: EncodedPacket) {
        self.queue_outbound(OutboundPacket::packet(packet));
    }

    /// Closes the connection.
    pub fn close(&self) {
        self.cancel_token.cancel();
    }

    /// Returns whether the connection is closed.
    #[must_use]
    pub fn closed(&self) -> bool {
        self.cancel_token.is_cancelled()
    }

    /// Waits for the connection to be closed.
    pub async fn wait_for_close(&self) {
        self.cancel_token.cancelled().await;
    }

    const fn can_process_before_join(packet_id: i32) -> bool {
        matches!(
            packet_id,
            play::S_ACCEPT_TELEPORTATION
                | play::S_KEEP_ALIVE
                | play::S_PING_REQUEST
                | play::S_CLIENT_INFORMATION
                | play::S_CUSTOM_PAYLOAD
                | play::S_CHUNK_BATCH_RECEIVED
                | play::S_CHAT_SESSION_UPDATE
                | play::S_CHAT_ACK
                | play::S_CLIENT_TICK_END
                | play::S_PLAYER_LOADED
        )
    }

    const fn can_process_during_domain_handshake(packet_id: i32) -> bool {
        matches!(
            packet_id,
            play::S_ACCEPT_TELEPORTATION | play::S_CHUNK_BATCH_RECEIVED | play::S_PLAYER_LOADED
        )
    }

    /// Decodes and dispatches one packet received from the client.
    fn process_packet(
        &self,
        packet: RawPacket,
        player: Arc<Player>,
        server: &Server,
    ) -> Result<(), PacketError> {
        if !player.has_joined_world() && !Self::can_process_before_join(packet.id) {
            return Ok(());
        }

        let payload_bytes = packet.payload().len();
        let Some(packet) = Self::decode_domain_gated_packet(packet, &player)? else {
            return Ok(());
        };

        match packet {
            DecodedPlayPacket::Scheduled(packet) => {
                server.schedule_play_packet(player, packet, payload_bytes);
            }
            DecodedPlayPacket::Immediate(packet) => {
                self.handle_immediate_packet(packet);
            }
        }
        Ok(())
    }

    fn decode_domain_gated_packet(
        packet: RawPacket,
        player: &Player,
    ) -> Result<Option<DecodedPlayPacket>, PacketError> {
        let maintenance_packet = matches!(packet.id, play::S_KEEP_ALIVE | play::S_PING_REQUEST);
        let handshake_packet = Self::can_process_during_domain_handshake(packet.id);
        if packet.id == play::S_CLIENT_COMMAND {
            let decoded = Self::decode_play_packet(packet)?;
            let perform_respawn = matches!(
                &decoded,
                DecodedPlayPacket::Scheduled(packet) if packet.is_perform_respawn()
            );
            if player.gate_domain_switch_packet(false, perform_respawn) {
                return Ok(Some(decoded));
            }
            return Ok(None);
        }

        if !maintenance_packet && !player.gate_domain_switch_packet(handshake_packet, false) {
            return Ok(None);
        }

        Self::decode_play_packet(packet).map(Some)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "single match decode over all implemented play packets keeps protocol routing auditable"
    )]
    fn decode_play_packet(packet: RawPacket) -> Result<DecodedPlayPacket, PacketError> {
        let data = &mut Cursor::new(packet.payload());
        let scheduled = |packet| DecodedPlayPacket::Scheduled(ScheduledPlayPacket(packet));

        Ok(match packet.id {
            play::S_ACCEPT_TELEPORTATION => {
                scheduled(ScheduledPlayPacketKind::AcceptTeleportation(
                    SAcceptTeleportation::read_packet(data)?,
                ))
            }
            play::S_ATTACK => {
                scheduled(ScheduledPlayPacketKind::Attack(SAttack::read_packet(data)?))
            }
            play::S_INTERACT => scheduled(ScheduledPlayPacketKind::Interact(
                SInteract::read_packet(data)?,
            )),
            play::S_CUSTOM_PAYLOAD => scheduled(ScheduledPlayPacketKind::CustomPayload(
                SCustomPayload::read_packet(data)?,
            )),
            play::S_CHAT => scheduled(ScheduledPlayPacketKind::Chat(Box::new(SChat::read_packet(
                data,
            )?))),
            play::S_CHAT_SESSION_UPDATE => scheduled(ScheduledPlayPacketKind::ChatSessionUpdate(
                SChatSessionUpdate::read_packet(data)?,
            )),
            play::S_CHAT_ACK => scheduled(ScheduledPlayPacketKind::ChatAck(SChatAck::read_packet(
                data,
            )?)),
            play::S_CLIENT_INFORMATION => scheduled(ScheduledPlayPacketKind::ClientInformation(
                SClientInformation::read_packet(data)?,
            )),
            play::S_CLIENT_TICK_END => {
                let _ = SClientTickEnd::read_packet(data)?;
                scheduled(ScheduledPlayPacketKind::ClientTickEnd)
            }
            play::S_CHUNK_BATCH_RECEIVED => DecodedPlayPacket::Immediate(
                ImmediatePlayPacket::ChunkBatchReceived(SChunkBatchReceived::read_packet(data)?),
            ),
            play::S_KEEP_ALIVE => DecodedPlayPacket::Immediate(ImmediatePlayPacket::KeepAlive(
                SKeepAlive::read_packet(data)?,
            )),
            play::S_MOVE_PLAYER_POS => scheduled(ScheduledPlayPacketKind::MovePlayer(
                SMovePlayerPos::read_packet(data)?.into(),
            )),
            play::S_MOVE_PLAYER_POS_ROT => scheduled(ScheduledPlayPacketKind::MovePlayer(
                SMovePlayerPosRot::read_packet(data)?.into(),
            )),
            play::S_MOVE_PLAYER_ROT => scheduled(ScheduledPlayPacketKind::MovePlayer(
                SMovePlayerRot::read_packet(data)?.into(),
            )),
            play::S_MOVE_PLAYER_STATUS_ONLY => scheduled(ScheduledPlayPacketKind::MovePlayer(
                SMovePlayerStatusOnly::read_packet(data)?.into(),
            )),
            play::S_MOVE_VEHICLE => scheduled(ScheduledPlayPacketKind::MoveVehicle(
                SMoveVehicle::read_packet(data)?,
            )),
            play::S_PLAYER_LOADED => {
                let _ = SPlayerLoad::read_packet(data)?;
                scheduled(ScheduledPlayPacketKind::PlayerLoaded)
            }
            play::S_CHAT_COMMAND => scheduled(ScheduledPlayPacketKind::ChatCommand(
                SChatCommand::read_packet(data)?,
            )),
            play::S_CHAT_COMMAND_SIGNED => scheduled(ScheduledPlayPacketKind::ChatCommandSigned(
                SChatCommandSigned::read_packet(data)?,
            )),
            play::S_COMMAND_SUGGESTION => scheduled(ScheduledPlayPacketKind::CommandSuggestion(
                SCommandSuggestion::read_packet(data)?,
            )),
            play::S_CONTAINER_BUTTON_CLICK => {
                scheduled(ScheduledPlayPacketKind::ContainerButtonClick(
                    SContainerButtonClick::read_packet(data)?,
                ))
            }
            play::S_CONTAINER_CLICK => scheduled(ScheduledPlayPacketKind::ContainerClick(
                SContainerClick::read_packet(data)?,
            )),
            play::S_CONTAINER_CLOSE => scheduled(ScheduledPlayPacketKind::ContainerClose(
                SContainerClose::read_packet(data)?,
            )),
            play::S_CONTAINER_SLOT_STATE_CHANGED => {
                scheduled(ScheduledPlayPacketKind::ContainerSlotStateChanged(
                    SContainerSlotStateChanged::read_packet(data)?,
                ))
            }
            play::S_SET_CREATIVE_MODE_SLOT => {
                scheduled(ScheduledPlayPacketKind::SetCreativeModeSlot(
                    SSetCreativeModeSlot::read_packet(data)?,
                ))
            }
            play::S_SET_BEACON => scheduled(ScheduledPlayPacketKind::SetBeacon(
                SSetBeacon::read_packet(data)?,
            )),
            play::S_PLAYER_INPUT => scheduled(ScheduledPlayPacketKind::PlayerInput(
                SPlayerInput::read_packet(data)?,
            )),
            play::S_PLAYER_COMMAND => scheduled(ScheduledPlayPacketKind::PlayerCommand(
                SPlayerCommand::read_packet(data)?,
            )),
            play::S_PLAYER_ABILITIES => scheduled(ScheduledPlayPacketKind::PlayerAbilities(
                SPlayerAbilities::read_packet(data)?,
            )),
            play::S_RENAME_ITEM => scheduled(ScheduledPlayPacketKind::RenameItem(
                SRenameItem::read_packet(data)?,
            )),
            play::S_USE_ITEM_ON => scheduled(ScheduledPlayPacketKind::UseItemOn(
                SUseItemOn::read_packet(data)?,
            )),
            play::S_USE_ITEM => scheduled(ScheduledPlayPacketKind::UseItem(SUseItem::read_packet(
                data,
            )?)),
            play::S_SET_CARRIED_ITEM => scheduled(ScheduledPlayPacketKind::SetCarriedItem(
                SSetCarriedItem::read_packet(data)?,
            )),
            play::S_PUNCH => scheduled(ScheduledPlayPacketKind::Punch(SPunch::read_packet(data)?)),
            play::S_PLAYER_ACTION => scheduled(ScheduledPlayPacketKind::PlayerAction(
                SPlayerAction::read_packet(data)?,
            )),
            play::S_PICK_ITEM_FROM_BLOCK => scheduled(ScheduledPlayPacketKind::PickItemFromBlock(
                SPickItemFromBlock::read_packet(data)?,
            )),
            play::S_PICK_ITEM_FROM_ENTITY => {
                scheduled(ScheduledPlayPacketKind::PickItemFromEntity(
                    SPickItemFromEntity::read_packet(data)?,
                ))
            }
            play::S_SIGN_UPDATE => scheduled(ScheduledPlayPacketKind::SignUpdate(
                SSignUpdate::read_packet(data)?,
            )),
            play::S_SPECTATOR_ACTION => scheduled(ScheduledPlayPacketKind::SpectatorAction(
                SSpectatorAction::read_packet(data)?,
            )),
            play::S_CLIENT_COMMAND => scheduled(ScheduledPlayPacketKind::ClientCommand(
                SClientCommand::read_packet(data)?,
            )),
            play::S_PING_REQUEST => DecodedPlayPacket::Immediate(ImmediatePlayPacket::PingRequest(
                SPingRequest::read_packet(data)?,
            )),
            play::S_CHANGE_GAME_MODE => scheduled(ScheduledPlayPacketKind::ChangeGameMode(
                SChangeGameMode::read_packet(data)?,
            )),
            play::S_CHANGE_DIFFICULTY => scheduled(ScheduledPlayPacketKind::ChangeDifficulty(
                SChangeDifficulty::read_packet(data)?,
            )),
            play::S_SEEN_ADVANCEMENTS => scheduled(ScheduledPlayPacketKind::UpdateSelectedTab(
                SSeenAdvancement::read_packet(data)?,
            )),
            id => DecodedPlayPacket::Immediate(ImmediatePlayPacket::Unknown(id)),
        })
    }

    fn handle_immediate_packet(&self, packet: ImmediatePlayPacket) {
        match packet {
            ImmediatePlayPacket::KeepAlive(packet) => self.handle_keep_alive(packet),
            ImmediatePlayPacket::PingRequest(packet) => {
                self.send_packet(CPongResponse::new(packet.time));
            }
            ImmediatePlayPacket::ChunkBatchReceived(packet) => {
                self.session
                    .chunk_sender
                    .lock()
                    .on_chunk_batch_received_by_client(packet.desired_chunks_per_tick);
            }
            ImmediatePlayPacket::Unknown(id) => log::info!("play packet id {id} is not known"),
        }
    }

    /// Listens for packets from the client.
    pub async fn listener(&self, mut reader: JavaNetworkReader, server: Arc<Server>) {
        loop {
            select! {
                () = self.wait_for_close() => {
                    break;
                }
                packet = reader.get_raw_packet() => {
                    match packet {
                        Ok(packet) => {
                            let Some(player) = self.session.current_player() else {
                                tracing::info!(
                                    client = self.id,
                                    packet_id = packet.id,
                                    "Dropping packet: no bound player"
                                );
                                continue;
                            };
                            if let Err(err) = self.process_packet(packet, player, &server) {
                                log::warn!("Failed to process packet from client {}: {err}", self.id);
                                self.disconnect(TextComponent::translated(
                                    translations::DISCONNECT_GENERIC_REASON
                                        .message([format!("Internal Exception: {err}")]),
                                ));
                                break;
                            }
                        }
                        Err(err) => {
                            tracing::info!(player = %self.log_name(), %err, "Lost connection");
                            self.close();
                        }
                    }
                }
            }
        }
    }

    /// Sends packets to the client.
    pub async fn sender(&self, mut sender_recv: UnboundedReceiver<OutboundPacket>) {
        let mut batch = Vec::with_capacity(OUTBOUND_BATCH_SIZE);
        let disconnect_packet = loop {
            select! {
                biased;
                () = self.wait_for_close() => {
                    break Self::take_queued_disconnect(&mut batch, &mut sender_recv);
                }
                received = sender_recv.recv_many(&mut batch, OUTBOUND_BATCH_SIZE) => {
                    if received == 0 {
                        // The channel closed without a disconnect; drop the connection.
                        self.close();
                        continue;
                    }

                    self.release_dequeued_bytes(&batch);

                    if batch.iter().any(OutboundPacket::is_disconnect) {
                        self.close();
                        break Self::take_queued_disconnect(&mut batch, &mut sender_recv);
                    }
                    let result = select! {
                        biased;
                        () = self.wait_for_close() => {
                            break Self::take_queued_disconnect(&mut batch, &mut sender_recv);
                        }
                        result = write_outbound_batch(&self.network_writer, &mut batch) => result,
                    };

                    if let Err(err) = result {
                        log::warn!("Failed to send packet to client {}: {err}", self.id);
                        self.close();

                        break None;
                    }
                }
            }
        };

        self.finish_disconnect(disconnect_packet).await;
    }

    fn take_queued_disconnect(
        batch: &mut Vec<OutboundPacket>,
        sender_recv: &mut UnboundedReceiver<OutboundPacket>,
    ) -> Option<EncodedPacket> {
        // The queue budget is no longer used after shutdown.
        let mut requested_disconnect = None;
        let mut budget_disconnect = None;

        let queued = from_fn(|| sender_recv.try_recv().ok());
        for outbound in batch.drain(..).chain(queued) {
            let OutboundPacketKind::Disconnect { packet, source } = outbound.kind else {
                continue;
            };

            match source {
                DisconnectSource::Requested => requested_disconnect = Some(packet),
                DisconnectSource::OutboundBudget => budget_disconnect = Some(packet),
            }
        }

        requested_disconnect.or(budget_disconnect)
    }
}

impl TextResolutor for JavaConnection {
    fn resolve_content(&self, _resolvable: &Resolvable) -> TextComponent {
        TextComponent::new()
    }

    fn resolve_custom(&self, _data: &CustomData) -> Option<TextComponent> {
        None
    }

    fn translate(&self, _key: &str) -> Option<String> {
        None
    }
}

impl NetworkConnection for JavaConnection {
    fn compression(&self) -> Option<CompressionInfo> {
        self.compression
    }

    fn send_encoded(&self, packet: EncodedPacket) {
        self.send_encoded_packet(packet);
    }

    fn send_encoded_bundle(&self, packets: Vec<EncodedPacket>) {
        let mut bundle = Vec::with_capacity(packets.len() + 2);
        bundle.push(
            EncodedPacket::from_bare(CBundleDelimiter, self.compression, ConnectionProtocol::Play)
                .expect("Failed to encode bundle delimiter"),
        );
        bundle.extend(packets);
        bundle.push(
            EncodedPacket::from_bare(CBundleDelimiter, self.compression, ConnectionProtocol::Play)
                .expect("Failed to encode bundle delimiter"),
        );
        self.queue_outbound(OutboundPacket::bundle(bundle));
    }

    fn disconnect_with_reason(&self, reason: TextComponent) {
        self.disconnect(reason);
    }

    fn tick(&self) {
        self.keep_connection_alive();
    }

    fn latency(&self) -> i32 {
        *self.latency.lock() as i32
    }

    fn close(&self) {
        JavaConnection::close(self);
    }

    fn closed(&self) -> bool {
        self.cancel_token.is_cancelled()
    }
    fn ip_address(&self) -> IpAddr {
        self.remote_address
    }
}

#[cfg(test)]
mod tests {
    use std::array;
    use std::net::Ipv4Addr;
    use std::task::Poll;

    use rustc_hash::FxHashMap;
    use tokio::sync::mpsc::unbounded_channel;
    use tokio::{
        io::{AsyncReadExt as _, duplex},
        sync::mpsc,
        task,
    };
    use uuid::Uuid;

    use steel_protocol::packets::common::{ChatVisibility, HumanoidArm, ParticleStatus};
    use steel_protocol::packets::game::{
        ClickType, ClientCommandAction, HashedStack, LastSeenMessagesUpdate,
    };
    use steel_registry::{blocks::properties::Direction, item_stack::ItemStack};
    use steel_utils::{BlockPos, codec::VarInt, types::SignTextSlot};

    use super::*;
    use crate::entity::prelude::*;
    use crate::player::ClientInformation;
    use crate::test_support::{TestPlayerBuilder, fresh_test_world};

    fn test_session() -> Arc<PlayerSession> {
        steel_registry::init_vanilla_registry();
        Arc::new(PlayerSession::new(10, 10, ClientInformation::default()))
    }

    fn decode(packet: RawPacket) -> DecodedPlayPacket {
        let Ok(decoded) = JavaConnection::decode_play_packet(packet) else {
            panic!("test play packet should decode");
        };
        decoded
    }

    fn execution(kind: ScheduledPlayPacketKind) -> ScheduledPacketExecution {
        ScheduledPlayPacket(kind).execution()
    }

    #[test]
    fn pre_join_custom_payload_uses_serverbound_play_packet_id() {
        assert!(JavaConnection::can_process_before_join(
            play::S_CUSTOM_PAYLOAD
        ));
        assert!(!JavaConnection::can_process_before_join(
            play::C_CUSTOM_PAYLOAD
        ));
    }

    #[test]
    fn queued_domain_switch_records_only_perform_respawn_at_connection_gate() {
        let world_fixture = fresh_test_world("queued_domain_switch_respawn_packet");
        let world = &world_fixture.world;
        let player = TestPlayerBuilder::new(Arc::clone(world), "RespawnTester", 1).build();
        let Some(token) = player.begin_pending_world_change() else {
            panic!("test player should acquire a world-change token");
        };
        assert!(player.begin_domain_switch(token));
        player.living().set_health(0.0);

        let request_stats = JavaConnection::decode_domain_gated_packet(
            RawPacket::new(
                play::S_CLIENT_COMMAND,
                vec![ClientCommandAction::RequestStats as u8],
            ),
            &player,
        );
        assert!(matches!(request_stats, Ok(None)));
        assert!(!player.has_deferred_death_respawn_for_test());

        let perform_respawn = JavaConnection::decode_domain_gated_packet(
            RawPacket::new(
                play::S_CLIENT_COMMAND,
                vec![ClientCommandAction::PerformRespawn as u8],
            ),
            &player,
        );
        assert!(matches!(perform_respawn, Ok(None)));
        assert!(player.has_deferred_death_respawn_for_test());

        assert!(player.finish_domain_switch(token));
        assert!(player.finish_pending_world_change(token));
    }

    #[test]
    fn send_encoded_bundle_sends_one_atomic_bundle_message() {
        let (sender, mut receiver) = unbounded_channel();
        let network_writer: JavaNetworkWriter = Arc::new(AsyncMutex::new(None));
        let connection = JavaConnection::new(
            sender,
            CancellationToken::new(),
            None,
            network_writer,
            7,
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            test_session(),
        );

        let delimiter = || {
            EncodedPacket::from_bare(CBundleDelimiter, None, ConnectionProtocol::Play)
                .expect("bundle delimiter should encode")
        };
        let keep_alive =
            EncodedPacket::from_bare(CKeepAlive::new(42), None, ConnectionProtocol::Play)
                .expect("keep alive should encode");
        let keep_alive_bytes = Arc::clone(&keep_alive.encoded_data);

        connection.send_encoded_bundle(vec![keep_alive]);
        let Ok(OutboundPacket {
            kind: OutboundPacketKind::Bundle(bundle),
            ..
        }) = receiver.try_recv()
        else {
            panic!("bundle must arrive as a single atomic channel message");
        };
        assert!(
            receiver.try_recv().is_err(),
            "bundle must not be split into multiple channel messages"
        );

        assert_eq!(bundle.len(), 3);
        assert_eq!(bundle[0].encoded_data, delimiter().encoded_data);
        assert_eq!(bundle[1].encoded_data, keep_alive_bytes);
        assert_eq!(bundle[2].encoded_data, delimiter().encoded_data);
    }

    #[test]
    fn outbound_budget_overflow_kicks_the_client() {
        let (sender, mut receiver) = unbounded_channel();
        let network_writer: JavaNetworkWriter = Arc::new(AsyncMutex::new(None));
        let connection = JavaConnection::new(
            sender,
            CancellationToken::new(),
            None,
            network_writer,
            8,
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            test_session(),
        );

        let packet = EncodedPacket::from_bare(CKeepAlive::new(1), None, ConnectionProtocol::Play)
            .expect("keep alive should encode");
        connection.outbound_queued_bytes.store(
            MAX_OUTBOUND_QUEUED_BYTES - packet.encoded_data.len(),
            Ordering::Relaxed,
        );
        connection.send_encoded_packet(packet);
        assert!(!connection.closed());
        assert!(matches!(
            receiver.try_recv(),
            Ok(OutboundPacket {
                kind: OutboundPacketKind::Packet(_),
                ..
            })
        ));

        connection.send_packet(CKeepAlive::new(2));
        assert!(connection.closed());
        assert!(matches!(
            receiver.try_recv(),
            Ok(OutboundPacket {
                kind: OutboundPacketKind::Disconnect {
                    source: DisconnectSource::OutboundBudget,
                    ..
                },
                ..
            })
        ));
        connection.send_packet(CKeepAlive::new(3));
        assert!(receiver.try_recv().is_err());
        assert_eq!(
            connection.outbound_queued_bytes.load(Ordering::Relaxed),
            MAX_OUTBOUND_QUEUED_BYTES
        );
    }

    #[test]
    fn dequeue_releases_only_tracked_bytes() {
        let (sender, mut receiver) = unbounded_channel();
        let network_writer: JavaNetworkWriter = Arc::new(AsyncMutex::new(None));
        let connection = JavaConnection::new(
            sender,
            CancellationToken::new(),
            None,
            network_writer,
            9,
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            test_session(),
        );

        connection.send_encoded_packet(
            EncodedPacket::from_bare(CKeepAlive::new(1), None, ConnectionProtocol::Play)
                .expect("keep alive should encode"),
        );
        connection.send_encoded_bundle(vec![
            EncodedPacket::from_bare(CKeepAlive::new(2), None, ConnectionProtocol::Play)
                .expect("keep alive should encode"),
        ]);
        connection.disconnect(translations::DISCONNECT_TIMEOUT.msg());

        let mut batch = Vec::new();
        while let Ok(outbound) = receiver.try_recv() {
            batch.push(outbound);
        }
        let [
            OutboundPacket {
                kind: OutboundPacketKind::Packet(packet),
                ..
            },
            OutboundPacket {
                kind: OutboundPacketKind::Bundle(bundle),
                ..
            },
            OutboundPacket {
                kind:
                    OutboundPacketKind::Disconnect {
                        source: DisconnectSource::Requested,
                        ..
                    },
                ..
            },
        ] = batch.as_slice()
        else {
            panic!("expected a packet, a bundle and a disconnect");
        };
        let bundle_bytes: usize = bundle.iter().map(|packet| packet.encoded_data.len()).sum();
        assert_eq!(
            connection.outbound_queued_bytes.load(Ordering::Relaxed),
            packet.encoded_data.len() + bundle_bytes
        );
        connection.release_dequeued_bytes(&batch);

        assert_eq!(
            connection.outbound_queued_bytes.load(Ordering::Relaxed),
            0,
            "dequeue must release exactly the tracked bytes"
        );
    }

    #[test]
    fn untracked_pre_play_packets_do_not_underflow_budget() {
        let (sender, mut receiver) = unbounded_channel();
        let network_writer: JavaNetworkWriter = Arc::new(AsyncMutex::new(None));
        let pre_play_packet =
            EncodedPacket::from_bare(CKeepAlive::new(1), None, ConnectionProtocol::Play)
                .expect("keep alive should encode");
        sender
            .send(OutboundPacket::packet(pre_play_packet))
            .expect("pre-play packet should enqueue");

        let connection = JavaConnection::new(
            sender,
            CancellationToken::new(),
            None,
            network_writer,
            10,
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            test_session(),
        );

        let batch = vec![receiver.try_recv().expect("pre-play packet should arrive")];
        connection.release_dequeued_bytes(&batch);
        assert_eq!(connection.outbound_queued_bytes.load(Ordering::Relaxed), 0);

        let first_play_packet =
            EncodedPacket::from_bare(CKeepAlive::new(2), None, ConnectionProtocol::Play)
                .expect("keep alive should encode");
        let expected_bytes = first_play_packet.encoded_data.len();
        connection.send_encoded_packet(first_play_packet);
        assert!(!connection.closed());
        assert_eq!(
            connection.outbound_queued_bytes.load(Ordering::Relaxed),
            expected_bytes
        );
        assert!(matches!(
            receiver.try_recv(),
            Ok(OutboundPacket {
                kind: OutboundPacketKind::Packet(_),
                ..
            })
        ));
    }

    #[test]
    fn custom_payload_defaults_to_global_exclusive_scheduling() {
        let channel = b"minecraft:brand";
        let mut payload = vec![channel.len() as u8];
        payload.extend_from_slice(channel);
        payload.extend_from_slice(b"steel");
        let decoded = decode(RawPacket::new(play::S_CUSTOM_PAYLOAD, payload));
        let DecodedPlayPacket::Scheduled(
            packet @ ScheduledPlayPacket(ScheduledPlayPacketKind::CustomPayload(_)),
        ) = decoded
        else {
            panic!("custom payload should use the scheduled packet path");
        };

        assert_eq!(packet.execution(), ScheduledPacketExecution::Exclusive);
    }

    #[test]
    fn pre_join_allows_initial_play_acknowledgements() {
        assert!(JavaConnection::can_process_before_join(
            play::S_ACCEPT_TELEPORTATION
        ));
        assert!(JavaConnection::can_process_before_join(
            play::S_CHUNK_BATCH_RECEIVED
        ));
        assert!(JavaConnection::can_process_before_join(
            play::S_PLAYER_LOADED
        ));
        assert!(JavaConnection::can_process_during_domain_handshake(
            play::S_ACCEPT_TELEPORTATION
        ));
        assert!(JavaConnection::can_process_during_domain_handshake(
            play::S_CHUNK_BATCH_RECEIVED
        ));
        assert!(JavaConnection::can_process_during_domain_handshake(
            play::S_PLAYER_LOADED
        ));
        assert!(!JavaConnection::can_process_during_domain_handshake(
            play::S_MOVE_PLAYER_POS
        ));
    }

    #[test]
    fn scheduled_domain_handshake_classification_is_narrow() {
        // Teleport id, then the acknowledged position and rotation.
        let mut accept_payload = vec![0];
        accept_payload.extend_from_slice(&[0; size_of::<f64>() * 3 + size_of::<f32>() * 2]);
        let accept = decode(RawPacket::new(play::S_ACCEPT_TELEPORTATION, accept_payload));
        let DecodedPlayPacket::Scheduled(accept) = accept else {
            panic!("teleport acknowledgement should be scheduled");
        };
        assert!(accept.is_domain_handshake_packet());

        let client_tick_end = decode(RawPacket::new(play::S_CLIENT_TICK_END, Vec::new()));
        let DecodedPlayPacket::Scheduled(client_tick_end) = client_tick_end else {
            panic!("client tick end should be scheduled");
        };
        assert!(!client_tick_end.is_domain_handshake_packet());
    }

    #[test]
    fn client_tick_end_is_scheduled_for_the_inter_tick_phase() {
        let decoded = decode(RawPacket::new(play::S_CLIENT_TICK_END, Vec::new()));

        assert!(matches!(
            decoded,
            DecodedPlayPacket::Scheduled(ScheduledPlayPacket(
                ScheduledPlayPacketKind::ClientTickEnd
            ))
        ));
    }

    #[test]
    fn packet_execution_classification_separates_local_and_serialized_work() {
        assert_eq!(
            execution(ScheduledPlayPacketKind::PlayerAbilities(SPlayerAbilities {
                flags: 0
            },)),
            ScheduledPacketExecution::PlayerLocal
        );
        assert_eq!(
            execution(ScheduledPlayPacketKind::MovePlayer(
                SMovePlayerStatusOnly { packed_byte: 0 }.into(),
            )),
            ScheduledPacketExecution::Serialized
        );
    }

    #[test]
    fn inventory_execution_reflects_complete_transaction_boundaries() {
        let click = SContainerClick {
            container_id: 0,
            state_id: 0,
            slot_num: 0,
            button_num: 0,
            click_type: ClickType::Pickup,
            changed_slots: FxHashMap::default(),
            carried_item: HashedStack::Empty,
        };

        assert_eq!(
            execution(ScheduledPlayPacketKind::ContainerClick(click)),
            ScheduledPacketExecution::Serialized
        );
        assert_eq!(
            execution(ScheduledPlayPacketKind::ContainerClose(SContainerClose {
                container_id: 0,
            })),
            ScheduledPacketExecution::Serialized
        );
        assert_eq!(
            execution(ScheduledPlayPacketKind::SetCreativeModeSlot(
                SSetCreativeModeSlot {
                    slot_num: 1,
                    item_stack: ItemStack::empty(),
                },
            )),
            ScheduledPacketExecution::PlayerLocal
        );
    }

    #[test]
    fn player_command_execution_is_action_sensitive() {
        let command = |action| {
            execution(ScheduledPlayPacketKind::PlayerCommand(SPlayerCommand {
                entity_id: 1,
                action,
                data: 0,
            }))
        };

        assert_eq!(
            command(PlayerCommandAction::StartSprinting),
            ScheduledPacketExecution::PlayerLocal
        );
        assert_eq!(
            command(PlayerCommandAction::StartFallFlying),
            ScheduledPacketExecution::PlayerLocal
        );
        assert_eq!(
            command(PlayerCommandAction::LeaveBed),
            ScheduledPacketExecution::Serialized
        );
        assert_eq!(
            command(PlayerCommandAction::OpenVehicleInventory),
            ScheduledPacketExecution::Exclusive
        );
    }

    #[test]
    fn player_action_execution_is_action_sensitive() {
        let action = |action| {
            execution(ScheduledPlayPacketKind::PlayerAction(SPlayerAction {
                action,
                pos: BlockPos::new(0, 64, 0),
                direction: Direction::Down,
                sequence: 0,
            }))
        };

        assert_eq!(
            action(PlayerAction::AbortDestroyBlock),
            ScheduledPacketExecution::PlayerLocal
        );
        assert_eq!(
            action(PlayerAction::SwapItemWithOffhand),
            ScheduledPacketExecution::Serialized
        );
        assert_eq!(
            action(PlayerAction::CancelUseItem),
            ScheduledPacketExecution::Serialized
        );
        assert_eq!(
            action(PlayerAction::StartDestroyBlock),
            ScheduledPacketExecution::Serialized
        );
        assert_eq!(
            action(PlayerAction::Stab),
            ScheduledPacketExecution::Exclusive
        );
    }

    #[test]
    fn chat_message_and_ack_share_the_serialized_commit_lane() {
        assert_eq!(
            execution(ScheduledPlayPacketKind::Chat(Box::new(SChat {
                message: "hello".to_owned(),
                timestamp: 0,
                salt: 0,
                signature: None,
                last_seen: LastSeenMessagesUpdate {
                    offset: VarInt(0),
                    acknowledged: [0; LastSeenMessagesUpdate::ACKNOWLEDGED_BYTES],
                    checksum: 0,
                },
            }))),
            ScheduledPacketExecution::Serialized
        );
        assert_eq!(
            execution(ScheduledPlayPacketKind::ChatAck(SChatAck {
                offset: VarInt(0),
            })),
            ScheduledPacketExecution::Serialized
        );
    }

    #[test]
    fn cross_player_and_unimplemented_handlers_remain_global_barriers() {
        assert_eq!(
            execution(ScheduledPlayPacketKind::Attack(SAttack { entity_id: 1 })),
            ScheduledPacketExecution::Exclusive
        );
        assert_eq!(
            execution(ScheduledPlayPacketKind::ContainerButtonClick(
                SContainerButtonClick {
                    container_id: 1,
                    button_id: 0,
                },
            )),
            ScheduledPacketExecution::Exclusive
        );
        assert_eq!(
            execution(ScheduledPlayPacketKind::PlayerAction(SPlayerAction {
                action: PlayerAction::ReleaseUseItem,
                pos: BlockPos::new(0, 64, 0),
                direction: Direction::Down,
                sequence: 0,
            })),
            ScheduledPacketExecution::Exclusive
        );
    }

    #[test]
    fn audited_handlers_use_the_narrowest_safe_execution_class() {
        assert_eq!(
            execution(ScheduledPlayPacketKind::AcceptTeleportation(
                SAcceptTeleportation {
                    teleport_id: 1,
                    x: 0.0,
                    y: 64.0,
                    z: 0.0,
                    y_rot: 0.0,
                    x_rot: 0.0,
                },
            )),
            ScheduledPacketExecution::Serialized
        );
        assert_eq!(
            execution(ScheduledPlayPacketKind::PlayerInput(SPlayerInput {
                flags: 0,
            })),
            ScheduledPacketExecution::PlayerLocal
        );
        assert_eq!(
            execution(ScheduledPlayPacketKind::ChatSessionUpdate(
                SChatSessionUpdate {
                    session_id: Uuid::nil(),
                    expires_at: 0,
                    public_key: Vec::new(),
                    key_signature: Vec::new(),
                },
            )),
            ScheduledPacketExecution::PlayerLocal
        );
        assert_eq!(
            execution(ScheduledPlayPacketKind::ClientInformation(
                SClientInformation {
                    language: "en_us".to_owned(),
                    view_distance: 8,
                    chat_visibility: ChatVisibility::Full,
                    chat_colors: true,
                    model_customization: 0,
                    main_hand: HumanoidArm::Right,
                    text_filtering_enabled: false,
                    allows_listing: true,
                    particle_status: ParticleStatus::All,
                },
            )),
            ScheduledPacketExecution::PlayerLocal
        );
        assert_eq!(
            execution(ScheduledPlayPacketKind::ChatCommand(SChatCommand {
                command: "help".to_owned(),
            })),
            ScheduledPacketExecution::PlayerLocal
        );
        assert_eq!(
            execution(ScheduledPlayPacketKind::PickItemFromBlock(
                SPickItemFromBlock {
                    pos: BlockPos::new(0, 64, 0),
                    include_data: false,
                },
            )),
            ScheduledPacketExecution::PlayerLocal
        );
        assert_eq!(
            execution(ScheduledPlayPacketKind::SignUpdate(SSignUpdate {
                pos: BlockPos::new(0, 64, 0),
                lines: array::from_fn(|_| String::new()),
                slot: SignTextSlot::Front,
            })),
            ScheduledPacketExecution::Serialized
        );
        assert_eq!(
            execution(ScheduledPlayPacketKind::Punch(SPunch {})),
            ScheduledPacketExecution::PlayerLocal
        );
        assert_eq!(
            execution(ScheduledPlayPacketKind::ClientCommand(SClientCommand {
                action: ClientCommandAction::PerformRespawn,
            })),
            ScheduledPacketExecution::PlayerLocal
        );
    }

    #[test]
    fn pick_item_from_entity_decodes_varint_and_data_flag_in_world_order() {
        let decoded = decode(RawPacket::new(
            play::S_PICK_ITEM_FROM_ENTITY,
            vec![0xac, 0x02, 1],
        ));
        let DecodedPlayPacket::Scheduled(packet) = decoded else {
            panic!("entity picks must be scheduled");
        };
        assert_eq!(packet.execution(), ScheduledPacketExecution::Serialized);
        assert!(matches!(
            packet.0,
            ScheduledPlayPacketKind::PickItemFromEntity(SPickItemFromEntity {
                entity_id: 300,
                include_data: true,
            })
        ));
    }

    #[test]
    fn keep_alive_remains_on_the_immediate_connection_path() {
        let decoded = decode(RawPacket::new(
            play::S_KEEP_ALIVE,
            42_i64.to_be_bytes().to_vec(),
        ));

        assert!(matches!(
            decoded,
            DecodedPlayPacket::Immediate(ImmediatePlayPacket::KeepAlive(SKeepAlive { id: 42 }))
        ));
    }

    #[test]
    fn chunk_batch_ack_uses_the_immediate_connection_path() {
        let decoded = decode(RawPacket::new(
            play::S_CHUNK_BATCH_RECEIVED,
            12.5_f32.to_be_bytes().to_vec(),
        ));

        assert!(matches!(
            decoded,
            DecodedPlayPacket::Immediate(ImmediatePlayPacket::ChunkBatchReceived(
                SChunkBatchReceived {
                    desired_chunks_per_tick: 12.5
                }
            ))
        ));
    }

    #[tokio::test]
    async fn sender_writes_packets_through_a_boxed_transport() {
        let (server_end, mut client_end) = duplex(1024);
        let network_writer = JavaConnection::new_network_writer(Box::new(server_end));
        let (outgoing_packets, outgoing_receiver) = mpsc::unbounded_channel();
        let cancel_token = CancellationToken::new();
        let connection = Arc::new(JavaConnection::new(
            outgoing_packets,
            cancel_token.clone(),
            None,
            network_writer,
            1,
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            test_session(),
        ));
        let sender = task::spawn({
            let connection = Arc::clone(&connection);
            async move { connection.sender(outgoing_receiver).await }
        });

        let Ok(packet) =
            EncodedPacket::from_bare(CKeepAlive { id: 7 }, None, ConnectionProtocol::Play)
        else {
            panic!("keep alive should encode");
        };
        let expected = packet.encoded_data.as_slice().to_vec();
        connection.send_encoded(packet);

        let mut received = vec![0; expected.len()];
        let Ok(_) = client_end.read_exact(&mut received).await else {
            panic!("client end should receive the framed packet");
        };
        assert_eq!(received, expected);

        cancel_token.cancel();
        let Ok(()) = sender.await else {
            panic!("sender task should finish after cancellation");
        };
    }

    #[tokio::test]
    async fn closing_cancels_a_blocked_batch_and_discards_the_encoder() {
        let (server_end, mut client_end) = duplex(1);
        let network_writer = JavaConnection::new_network_writer(Box::new(server_end));
        let (outgoing_packets, outgoing_receiver) = mpsc::unbounded_channel();
        let connection = JavaConnection::new(
            outgoing_packets,
            CancellationToken::new(),
            None,
            Arc::clone(&network_writer),
            1,
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            test_session(),
        );
        let Ok(packet) =
            EncodedPacket::from_bare(CKeepAlive { id: 7 }, None, ConnectionProtocol::Play)
        else {
            panic!("keep alive should encode");
        };
        connection.send_encoded(packet);

        let sender = connection.sender(outgoing_receiver);
        tokio::pin!(sender);
        assert!(futures::poll!(&mut sender).is_pending());
        let mut first_byte = [0];
        let start_of_packet = client_end.read_exact(&mut first_byte);
        tokio::pin!(start_of_packet);
        assert!(matches!(
            futures::poll!(&mut start_of_packet),
            Poll::Ready(Ok(1))
        ));

        connection.close();
        assert!(futures::poll!(&mut sender).is_ready());
        assert!(network_writer.lock().await.is_none());
    }
}
