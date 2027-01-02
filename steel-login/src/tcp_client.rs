//! Pre-play TCP client connection handler.
//!
//! Handles the connection lifecycle from handshake through login and configuration,
//! until the connection is upgraded to play state.

use std::{
    cmp::Ordering,
    fmt::{self, Debug, Formatter},
    future::{Future, pending},
    io::Cursor,
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use crossbeam::atomic::AtomicCell;
use text_components::{
    TextComponent, content::Resolvable, custom::CustomData, resolving::TextResolutor,
};
use tokio::{
    io::{BufReader, BufWriter},
    net::TcpStream,
    select,
    sync::{
        Notify,
        broadcast::{self, Sender, error::RecvError},
        mpsc::{self, UnboundedReceiver, UnboundedSender, error::TryRecvError},
    },
    time::timeout,
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use uuid::Uuid;

use steel_core::player::{
    ClientInformation, PlayerConnection,
    connection::{
        JavaNetworkReader, JavaNetworkWriter, JavaTransportRead, JavaTransportWrite,
        OUTBOUND_BATCH_SIZE, OutboundPacket, write_outbound_batch,
    },
};
use steel_core::{config::ProxyConfig, server::Server};
use steel_crypto::session::StreamKey;
use steel_protocol::{
    packet_reader::TCPNetworkDecoder,
    packet_traits::{
        ClientPacket, CompressionInfo, EncodedPacket, ServerPacket, ensure_fully_read,
    },
    packet_writer::TCPNetworkEncoder,
    packets::{
        common::{CDisconnect, SClientInformation, SCustomPayload, SPingRequest},
        config::{SFinishConfiguration, SSelectKnownPacks},
        handshake::{ClientIntent, MAX_HOST_LENGTH, SClientIntention},
        login::{CLoginDisconnect, SCustomQueryAnswer, SHello, SKey, SLoginAcknowledged},
        status::SStatusRequest,
    },
    utils::{ConnectionProtocol, PacketError, RawPacket},
};
use steel_registry::packets::{
    CURRENT_MC_PROTOCOL, config, handshake, login as login_packets, status,
};
use steel_utils::{
    MC_VERSION,
    locks::{AsyncMutex, SyncMutex},
    translations,
};

use crate::{
    forwarding::{PlayerInfoForwarder, builtin_forwarder},
    pre_play_state::{PacketSequenceError, PrePlayPacket, PrePlayState},
    read_timeout::LastRead,
};

const MAX_TICKS_BEFORE_LOGIN: u64 = 600;
const DISCONNECT_FLUSH_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct LoginDeadline {
    expires_at_tick: u64,
}

impl LoginDeadline {
    pub(crate) const fn from_start_tick(start_tick: u64) -> Self {
        Self {
            // Vanilla initializes its counter to zero and checks `tick++ == 600`.
            expires_at_tick: start_tick.saturating_add(MAX_TICKS_BEFORE_LOGIN + 1),
        }
    }

    pub(crate) const fn expires_at_tick(self) -> u64 {
        self.expires_at_tick
    }
}

enum LoginOperationResult<T> {
    Completed(T),
    Cancelled,
    TimedOut,
}

enum IncomingEvent {
    Packet(Result<RawPacket, PacketError>),
    ConnectionUpdate(Result<ConnectionUpdate, RecvError>),
}

async fn await_login_operation<T, O, D>(
    cancel_token: &CancellationToken,
    login_deadline: &AtomicCell<Option<LoginDeadline>>,
    operation: O,
    deadline: D,
) -> LoginOperationResult<T>
where
    O: Future<Output = T>,
    D: Future<Output = ()>,
{
    tokio::pin!(operation);
    tokio::pin!(deadline);

    tokio::select! {
        biased;
        () = cancel_token.cancelled() => LoginOperationResult::Cancelled,
        result = &mut operation => LoginOperationResult::Completed(result),
        () = &mut deadline => {
            if login_deadline.load().is_some() {
                LoginOperationResult::TimedOut
            } else {
                tokio::select! {
                    biased;
                    () = cancel_token.cancelled() => LoginOperationResult::Cancelled,
                    result = &mut operation => LoginOperationResult::Completed(result),
                }
            }
        }
    }
}

/// Represents updates to the connection state.
#[derive(Clone)]
pub enum ConnectionUpdate {
    /// Enable encryption on the connection.
    EnableEncryption(StreamKey),
    /// Upgrade the connection to the play state.
    Upgrade(Arc<PlayerConnection>),
}

impl Debug for ConnectionUpdate {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::EnableEncryption(arg0) => f.debug_tuple("EnableEncryption").field(arg0).finish(),
            Self::Upgrade(_) => f.debug_tuple("Upgrade").finish(),
        }
    }
}

/// State shared by every connection of the active server connection listener.
pub struct ServerConnectionSession {
    session_id: SyncMutex<Option<Uuid>>,
    player_info_forwarder: Option<Box<dyn PlayerInfoForwarder>>,
}

impl ServerConnectionSession {
    /// Creates a session whose logins use the proxy forwarding from `proxy`.
    ///
    /// The forwarder is always derived from the server's proxy config, so the session can never
    /// accept direct logins while the config reports proxy-authenticated identities.
    #[must_use]
    pub fn new(proxy: &ProxyConfig) -> Self {
        Self {
            session_id: SyncMutex::new(None),
            player_info_forwarder: builtin_forwarder(&proxy.forwarding),
        }
    }

    /// The proxy forwarder every login goes through, or `None` for direct connections.
    #[must_use]
    pub fn player_info_forwarder(&self) -> Option<&dyn PlayerInfoForwarder> {
        self.player_info_forwarder.as_deref()
    }

    /// Returns the listener session id generating it on first use
    #[must_use]
    pub fn session_id(&self) -> Uuid {
        let mut session_id = self.session_id.lock();
        *session_id.get_or_insert_with(Uuid::new_v4)
    }
}

#[derive(Default)]
pub(crate) struct ConnectionAction {
    reader_encryption: Option<StreamKey>,
    reader_compression: Option<CompressionInfo>,
    upgrade: Option<Arc<PlayerConnection>>,
}

impl ConnectionAction {
    pub(crate) const fn none() -> Self {
        Self {
            reader_encryption: None,
            reader_compression: None,
            upgrade: None,
        }
    }

    pub(crate) const fn reader_compression(compression: CompressionInfo) -> Self {
        Self {
            reader_encryption: None,
            reader_compression: Some(compression),
            upgrade: None,
        }
    }

    pub(crate) const fn upgrade(connection: Arc<PlayerConnection>) -> Self {
        Self {
            reader_encryption: None,
            reader_compression: None,
            upgrade: Some(connection),
        }
    }

    pub(crate) const fn with_reader_encryption(mut self, key: StreamKey) -> Self {
        self.reader_encryption = Some(key);
        self
    }
}

/// Connection for pre-play packets.
///
/// Gets dropped by `incoming_packet_task` if closed or upgraded to play connection.
pub struct JavaTcpClient {
    /// The unique ID of the client.
    pub id: u64,
    /// The client's settings (view distance, language, etc.) received during config.
    pub client_information: AsyncMutex<ClientInformation>,
    /// The current connection state of the client (e.g., Handshaking, Status, Play).
    pub protocol: Arc<AtomicCell<ConnectionProtocol>>,
    /// The client's address. Starts as the socket peer and is replaced by the forwarded
    /// client IP once a proxy's forwarding data is accepted.
    address: AtomicCell<SocketAddr>,
    /// A token to cancel the client's operations. Called when the connection is closed.
    pub cancel_token: CancellationToken,

    /// A queue of encoded packets to send to the network.
    pub outgoing_queue: UnboundedSender<OutboundPacket>,
    /// The packet encoder for outgoing packets.
    pub network_writer: JavaNetworkWriter,
    /// Current compression settings.
    pub compression: Arc<AtomicCell<Option<CompressionInfo>>>,

    /// The shared server state.
    pub server: Arc<Server>,
    /// The session id state for the active server connection listener
    pub connection_session: Arc<ServerConnectionSession>,

    /// Channel for broadcasting connection state updates.
    pub connection_updates: Sender<ConnectionUpdate>,
    /// Notification for when connection updates are processed.
    #[expect(
        clippy::disallowed_types,
        reason = "single-producer permit ack without a shared state predicate"
    )]
    pub connection_updated: Arc<Notify>,

    pub(crate) pre_play_state: SyncMutex<PrePlayState>,
    pub(crate) login_deadline: AtomicCell<Option<LoginDeadline>>,
    last_read: LastRead,
    status_requested: AtomicCell<bool>,
    task_tracker: TaskTracker,
}

impl JavaTcpClient {
    /// Creates a new `JavaTcpClient` over a TCP socket.
    #[must_use]
    pub fn new(
        tcp_stream: TcpStream,
        address: SocketAddr,
        id: u64,
        cancel_token: CancellationToken,
        server: Arc<Server>,
        connection_session: Arc<ServerConnectionSession>,
        task_tracker: TaskTracker,
    ) -> (Self, UnboundedReceiver<OutboundPacket>, JavaNetworkReader) {
        let (read, write) = tcp_stream.into_split();
        Self::from_transport(
            Box::new(read),
            Box::new(write),
            address,
            id,
            cancel_token,
            server,
            connection_session,
            task_tracker,
        )
    }

    /// Creates a new `JavaTcpClient` over an already-established transport.
    ///
    /// `read` and `write` are the two halves of a byte stream that speaks the Java Edition
    /// protocol from the handshake onward. [`Self::new`] uses this with a split `TcpStream`;
    /// an embedder running the server in-process can pass the halves of an in-memory pipe.
    /// `address` is what the server logs and reports as the client's address.
    #[must_use]
    #[expect(
        clippy::too_many_arguments,
        reason = "same parameters as `new` with the stream split into its two halves"
    )]
    pub fn from_transport(
        read: JavaTransportRead,
        write: JavaTransportWrite,
        address: SocketAddr,
        id: u64,
        cancel_token: CancellationToken,
        server: Arc<Server>,
        connection_session: Arc<ServerConnectionSession>,
        task_tracker: TaskTracker,
    ) -> (Self, UnboundedReceiver<OutboundPacket>, JavaNetworkReader) {
        let (outgoing_queue, recv) = mpsc::unbounded_channel();
        let (connection_updates, _) = broadcast::channel(128);
        let (last_read, read) = LastRead::track(read);

        let client = Self {
            id,
            client_information: AsyncMutex::new(ClientInformation::default()),
            address: AtomicCell::new(address),
            protocol: Arc::new(AtomicCell::new(ConnectionProtocol::Handshake)),
            cancel_token,

            outgoing_queue,
            network_writer: Arc::new(AsyncMutex::new(Some(TCPNetworkEncoder::new(
                BufWriter::new(write),
            )))),
            compression: Arc::new(AtomicCell::new(None)),
            server,
            connection_session,
            connection_updates,
            #[expect(
                clippy::disallowed_types,
                reason = "single-producer permit ack without a shared state predicate"
            )]
            connection_updated: Arc::new(Notify::new()),
            pre_play_state: SyncMutex::new(PrePlayState::new()),
            login_deadline: AtomicCell::new(None),
            last_read,
            status_requested: AtomicCell::new(false),
            task_tracker,
        };

        (client, recv, TCPNetworkDecoder::new(BufReader::new(read)))
    }

    /// The client's address: the forwarded client IP behind a proxy, otherwise the socket peer.
    #[must_use]
    pub fn address(&self) -> SocketAddr {
        self.address.load()
    }

    /// Replaces the client IP with one forwarded by the proxy, keeping the socket port like
    /// Paper and Spigot do.
    pub(crate) fn set_forwarded_ip(&self, ip: IpAddr) {
        let socket = self.address.load();
        if socket.ip() == ip {
            return;
        }
        log::debug!("Client {} forwarded by proxy {socket} as {ip}", self.id);
        self.address.store(SocketAddr::new(ip, socket.port()));
    }

    /// Closes the connection.
    pub fn close(&self) {
        self.cancel_token.cancel();
    }

    /// Sends a packet immediately, without queuing.
    ///
    /// # Panics
    /// This function will panic if the packet cannot be encoded. Should never happen.
    pub async fn send_bare_packet_now<P: ClientPacket>(&self, packet: P) {
        let compression = self.compression.load();
        let protocol = self.protocol.load();
        let packet = EncodedPacket::from_bare(packet, compression, protocol)
            .expect("Failed to encode packet");

        if let Err(err) = Self::write_network_packet(&self.network_writer, &packet).await
            && !self.cancel_token.is_cancelled()
        {
            log::warn!("Failed to send packet to client {}: {}", self.id, err);
            self.close();
        }
    }

    /// Sends an already encoded packet immediately, without queuing.
    pub async fn send_packet_now(&self, packet: &EncodedPacket) {
        if let Err(err) = Self::write_network_packet(&self.network_writer, packet).await
            && !self.cancel_token.is_cancelled()
        {
            log::warn!("Failed to send packet to client {}: {}", self.id, err);
            self.close();
        }
    }

    async fn write_network_packet(
        network_writer: &JavaNetworkWriter,
        packet: &EncodedPacket,
    ) -> Result<(), PacketError> {
        let mut network_writer = network_writer.lock().await;
        let Some(mut writer) = network_writer.take() else {
            return Err(PacketError::ConnectionClosed);
        };
        // Cancellation or failure drops the encoder instead of reusing a partial encrypted write.
        match writer.write_packet(packet).await {
            Ok(()) => {
                *network_writer = Some(writer);
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    async fn release_network_writer(network_writer: &JavaNetworkWriter) {
        network_writer.lock().await.take();
    }

    /// Queues an already encoded packet to be sent.
    pub fn send_packet(&self, packet: EncodedPacket) -> Result<(), PacketError> {
        self.outgoing_queue
            .send(OutboundPacket::Packet(packet))
            .map_err(|e| {
                PacketError::SendError(format!(
                    "Failed to send packet to client {}: {}",
                    self.id, e
                ))
            })?;
        Ok(())
    }

    /// Starts a task that will send packets to the client from the outgoing packet queue.
    /// This task will run until the client is closed or the cancellation token is cancelled.
    pub fn start_outgoing_packet_task(
        self: &Arc<Self>,
        mut sender_recv: UnboundedReceiver<OutboundPacket>,
    ) {
        let cancel_token = self.cancel_token.clone();
        let network_writer = Arc::clone(&self.network_writer);
        let id = self.id;
        let mut connection_updates_recv = self.connection_updates.subscribe();
        let connection_updated = Arc::clone(&self.connection_updated);

        self.task_tracker.spawn(async move {
            let mut connection = None;
            let mut batch = Vec::with_capacity(OUTBOUND_BATCH_SIZE);
            loop {
                select! {
                    biased;
                    () = cancel_token.cancelled() => {
                        Self::write_queued_disconnect(&network_writer, &mut batch, &mut sender_recv, id).await;
                        break;
                    }
                    received = sender_recv.recv_many(&mut batch, OUTBOUND_BATCH_SIZE) => {
                        if received == 0 {
                            cancel_token.cancel();
                            continue;
                        }

                        let has_disconnect = batch
                            .iter()
                            .any(|outbound| matches!(outbound, OutboundPacket::Disconnect(_)));
                        let result = select! {
                            biased;
                            () = cancel_token.cancelled() => {
                                Self::write_queued_disconnect(&network_writer, &mut batch, &mut sender_recv, id).await;
                                break;
                            }
                            result = write_outbound_batch(&network_writer, &mut batch) => result,
                        };
                        match result {
                            Ok(close_after_write) => {
                                if close_after_write {
                                    cancel_token.cancel();
                                    break;
                                }
                            }
                            Err(err) => {
                                if has_disconnect {
                                    log::warn!(
                                        "Failed to send disconnect packet to client {id}: {err}"
                                    );
                                } else {
                                    log::warn!("Failed to send packet to client {id}: {err}");
                                }
                                cancel_token.cancel();
                            }
                        }
                    }
                    connection_update = connection_updates_recv.recv() => {
                        match connection_update {
                            Ok(connection_update) => {
                                match connection_update {
                                    ConnectionUpdate::EnableEncryption(key) => {
                                        let mut writer = network_writer.lock().await;
                                        let Some(writer) = writer.as_mut() else {
                                            cancel_token.cancel();
                                            continue;
                                        };
                                        writer.set_encryption(&key.key, &key.iv);
                                        connection_updated.notify_one();
                                    },
                                    ConnectionUpdate::Upgrade(upgrade) => {
                                        connection = Some(upgrade);
                                        connection_updated.notify_one();
                                        break;
                                    }
                                }
                            }
                            Err(err) => {
                                if err != RecvError::Closed {
                                    log::warn!("Internal connection_updates_recv channel closed for client {id}: {err}");
                                }
                                cancel_token.cancel();
                            }
                        }
                    }
                }
            }

            drop(cancel_token);
            drop(connection_updates_recv);
            drop(connection_updated);

            if let Some(connection) = connection {
                drop(network_writer);
                match &*connection {
                    PlayerConnection::Java(java) => java.sender(sender_recv).await,
                    PlayerConnection::Other(_) => unreachable!("Expected Java connection"),
                }
            } else {
                Self::release_network_writer(&network_writer).await;
                drop(network_writer);
            }
        });
    }

    async fn write_queued_disconnect(
        network_writer: &JavaNetworkWriter,
        batch: &mut Vec<OutboundPacket>,
        sender_recv: &mut UnboundedReceiver<OutboundPacket>,
        id: u64,
    ) {
        let mut disconnect_packet = None;
        for outbound in batch.drain(..) {
            if let OutboundPacket::Disconnect(packet) = outbound {
                disconnect_packet = Some(packet);
            }
        }
        loop {
            match sender_recv.try_recv() {
                Ok(OutboundPacket::Packet(_) | OutboundPacket::Bundle(_)) => {}
                Ok(OutboundPacket::Disconnect(packet)) => disconnect_packet = Some(packet),
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }

        let Some(packet) = disconnect_packet else {
            return;
        };
        if let Err(err) = Self::write_network_packet(network_writer, &packet).await {
            log::warn!("Failed to send disconnect packet to client {id} during close: {err}");
        }
    }

    /// Starts a task that will receive packets from the client.
    /// This task will run until the client is closed or the cancellation token is cancelled.
    pub fn start_incoming_packet_task(self: &Arc<Self>, mut reader: JavaNetworkReader) {
        let cancel_token = self.cancel_token.clone();
        let id = self.id;
        let mut connection_updates_recv = self.connection_updates.subscribe();

        let self_clone = Arc::clone(self);

        self.task_tracker.spawn(async move {
            let mut connection = None;
            loop {
                let incoming_event = self_clone
                    .next_incoming_event(&mut reader, &mut connection_updates_recv)
                    .await;

                match incoming_event {
                    LoginOperationResult::Completed(IncomingEvent::Packet(Ok(packet))) => {
                        match self_clone.process_packet_until_login_deadline(packet).await {
                            LoginOperationResult::Completed(Ok(action)) => {
                                if self_clone.login_deadline_expired() {
                                    self_clone.disconnect_slow_login().await;
                                    break;
                                }
                                if let Some(key) = action.reader_encryption {
                                    reader.set_encryption(&key.key, &key.iv);
                                }
                                if let Some(compression) = action.reader_compression {
                                    reader.set_compression(compression.threshold);
                                }
                                if let Some(upgrade) = action.upgrade {
                                    connection = Some(upgrade);
                                    break;
                                }
                            }
                            LoginOperationResult::Completed(Err(err)) => {
                                self_clone.reject_packet_decode_error(&err).await;
                                break;
                            }
                            LoginOperationResult::Cancelled => break,
                            LoginOperationResult::TimedOut => {
                                self_clone.disconnect_slow_login().await;
                                break;
                            }
                        }
                    }
                    LoginOperationResult::Completed(IncomingEvent::Packet(Err(err))) => {
                        log::info!("Failed to get raw packet from client {id}: {err}");
                        cancel_token.cancel();
                    }
                    LoginOperationResult::Completed(IncomingEvent::ConnectionUpdate(
                        connection_update,
                    )) => match connection_update {
                        Ok(ConnectionUpdate::EnableEncryption(_)) => {}
                        Ok(ConnectionUpdate::Upgrade(upgrade)) => {
                            connection = Some(upgrade);
                            break;
                        }
                        Err(err) => {
                            if err != RecvError::Closed {
                                log::info!(
                                    "Internal connection_updates_recv channel closed for client {id}: {err}"
                                );
                            }
                            cancel_token.cancel();
                        }
                    },
                    LoginOperationResult::Cancelled => break,
                    LoginOperationResult::TimedOut => {
                        if self_clone.login_deadline_expired() {
                            self_clone.disconnect_slow_login().await;
                        }
                        break;
                    }
                }
            }

            drop(cancel_token);
            drop(connection_updates_recv);

            if let Some(connection) = connection {
                self_clone.last_read.stop_tracking();

                let server = Arc::clone(&self_clone.server);
                drop(self_clone);

                match &*connection {
                    PlayerConnection::Java(java) => java.listener(reader, server).await,
                    PlayerConnection::Other(_) => unreachable!("Expected Java connection"),
                }
            }
        });
    }

    async fn wait_for_read_timeout(&self) {
        // TODO: Cover configuration once it sends keep-alives; until then a vanilla
        // client may stay silent there for longer than the timeout.
        if self.protocol.load() == ConnectionProtocol::Config {
            pending::<()>().await;
        }
        self.last_read.timed_out().await;
    }

    async fn next_incoming_event(
        &self,
        reader: &mut JavaNetworkReader,
        connection_updates_recv: &mut broadcast::Receiver<ConnectionUpdate>,
    ) -> LoginOperationResult<IncomingEvent> {
        if self.login_deadline_expired() {
            return LoginOperationResult::TimedOut;
        }

        let incoming_event = async {
            select! {
                packet = reader.get_raw_packet() => IncomingEvent::Packet(packet),
                connection_update = connection_updates_recv.recv() => {
                    IncomingEvent::ConnectionUpdate(connection_update)
                }
            }
        };
        let login_operation = await_login_operation(
            &self.cancel_token,
            &self.login_deadline,
            incoming_event,
            self.wait_for_login_deadline(),
        );
        select! {
            // Polled first so that bytes already waiting restart the timeout.
            biased;
            result = login_operation => result,
            () = self.wait_for_read_timeout() => {
                log::debug!("Client {} timed out", self.id);
                self.close();
                LoginOperationResult::Cancelled
            }
        }
    }

    fn login_deadline_expired(&self) -> bool {
        self.login_deadline
            .load()
            .is_some_and(|deadline| self.server.current_tick() >= deadline.expires_at_tick())
    }

    async fn wait_for_login_deadline(&self) {
        match self.login_deadline.load() {
            Some(deadline) => {
                self.server
                    .wait_until_tick(deadline.expires_at_tick())
                    .await;
            }
            None => pending().await,
        }
    }

    async fn process_packet_until_login_deadline(
        &self,
        packet: RawPacket,
    ) -> LoginOperationResult<Result<ConnectionAction, PacketError>> {
        if self.login_deadline_expired() {
            return LoginOperationResult::TimedOut;
        }

        await_login_operation(
            &self.cancel_token,
            &self.login_deadline,
            self.process_packet(packet),
            self.wait_for_login_deadline(),
        )
        .await
    }

    /// Kicks with `reason`, falling back to closing the socket if the write stalls.
    async fn kick_with_flush_timeout(&self, reason: TextComponent, context: &str) {
        if timeout(DISCONNECT_FLUSH_TIMEOUT, self.kick(reason))
            .await
            .is_err()
        {
            log::debug!(
                "Best-effort {context} disconnect write for client {} timed out",
                self.id
            );
            self.close();
        }
    }

    pub(crate) async fn disconnect_slow_login(&self) {
        self.kick_with_flush_timeout(
            TextComponent::translated(translations::MULTIPLAYER_DISCONNECT_SLOW_LOGIN.msg()),
            "slow-login",
        )
        .await;
    }

    async fn process_packet(&self, packet: RawPacket) -> Result<ConnectionAction, PacketError> {
        match self.protocol.load() {
            ConnectionProtocol::Handshake => {
                self.handle_handshake(packet).await?;
                Ok(ConnectionAction::none())
            }
            ConnectionProtocol::Status => {
                self.handle_status(packet).await?;
                Ok(ConnectionAction::none())
            }
            ConnectionProtocol::Login => self.handle_login(packet).await,
            ConnectionProtocol::Config => self.handle_config(packet).await,
            ConnectionProtocol::Play => Err(PacketError::InvalidProtocol("Play".to_string())),
        }
    }

    /// Handles a handshake packet.
    pub async fn handle_handshake(&self, packet: RawPacket) -> Result<(), PacketError> {
        let data = &mut Cursor::new(packet.payload());

        match packet.id {
            handshake::S_INTENTION => {
                let forwarder = self.connection_session.player_info_forwarder();
                let max_host_length = forwarder.map_or(MAX_HOST_LENGTH, |forwarder| {
                    forwarder.max_handshake_host_length()
                });
                let packet = SClientIntention::read_with_host_length(data, max_host_length)?;
                ensure_fully_read(data)?;
                let intent = match packet.intention {
                    ClientIntent::Status => ConnectionProtocol::Status,
                    ClientIntent::Login | ClientIntent::Transfer => ConnectionProtocol::Login,
                };
                let sequence_result = self.pre_play_state.lock().select_protocol(intent);
                if let Err(error) = sequence_result {
                    log::warn!("Client {} {error}", self.id);
                    self.kick(TextComponent::translated(
                        translations::MULTIPLAYER_DISCONNECT_INVALID_PACKET.msg(),
                    ))
                    .await;
                    return Ok(());
                }
                if intent == ConnectionProtocol::Status {
                    self.protocol.store(intent);
                } else {
                    let reason = match packet.protocol_version.cmp(&CURRENT_MC_PROTOCOL) {
                        Ordering::Equal => {
                            self.protocol.store(intent);
                            if let Some(forwarder) = forwarder
                                && let Err(reason) =
                                    self.accept_handshake_forwarding(forwarder, &packet.hostname)
                            {
                                self.kick(*reason).await;
                                return Ok(());
                            }
                            if let Err(denial) =
                                self.server.access_control.check_ip(&self.address().ip())
                            {
                                self.kick(*denial).await;
                                return Ok(());
                            }
                            let tick_manager = self.server.tick_rate_manager.read();
                            self.login_deadline
                                .store(Some(LoginDeadline::from_start_tick(
                                    tick_manager.tick_count,
                                )));
                            return Ok(());
                        }
                        Ordering::Less => TextComponent::translated(
                            translations::MULTIPLAYER_DISCONNECT_OUTDATED_CLIENT
                                .message([MC_VERSION]),
                        ),
                        Ordering::Greater => TextComponent::translated(
                            translations::MULTIPLAYER_DISCONNECT_INCOMPATIBLE.message([MC_VERSION]),
                        ),
                    };
                    self.protocol.store(intent);
                    self.kick(reason).await;
                    return Ok(());
                }
            }
            id => {
                log::error!("Received unexpected packet id: {id}");
                return Err(PacketError::InvalidProtocol(id.to_string()));
            }
        }
        Ok(())
    }

    /// Lets the proxy forwarder inspect a login handshake hostname.
    fn accept_handshake_forwarding(
        &self,
        forwarder: &dyn PlayerInfoForwarder,
        hostname: &str,
    ) -> Result<(), Box<TextComponent>> {
        match forwarder.on_handshake(hostname) {
            Ok(Some(player)) => {
                self.set_forwarded_ip(player.address);
                let sequence_result = self.pre_play_state.lock().set_handshake_forwarding(player);
                sequence_result.map_err(|error| {
                    log::warn!("Client {} {error}", self.id);
                    Box::new(TextComponent::translated(
                        translations::MULTIPLAYER_DISCONNECT_INVALID_PACKET.msg(),
                    ))
                })
            }
            Ok(None) => Ok(()),
            Err(rejection) => {
                self.log_forwarding_rejection(&rejection.log_reason);
                Err(rejection.disconnect)
            }
        }
    }

    pub(crate) fn log_forwarding_rejection(&self, reason: &str) {
        log::warn!(
            "Denied connection from {} (client {}): {reason}",
            self.address(),
            self.id
        );
    }

    /// Handles a status packet.
    pub async fn handle_status(&self, packet: RawPacket) -> Result<(), PacketError> {
        let data = &mut Cursor::new(packet.payload());

        match packet.id {
            status::S_STATUS_REQUEST => {
                // The packet has no fields; validating it rejects stray bytes.
                SStatusRequest::validate_packet(data)?;
                // Like vanilla, answer only one status request per connection.
                if self.status_requested.swap(true) {
                    self.close();
                } else {
                    self.handle_status_request().await;
                }
            }
            status::S_PING_REQUEST => {
                self.handle_ping_request(SPingRequest::read_packet(data)?)
                    .await;
            }
            _ => return Err(PacketError::InvalidProtocol("Status".to_string())),
        }
        Ok(())
    }

    /// Handles a login packet.
    pub(crate) async fn handle_login(
        &self,
        packet: RawPacket,
    ) -> Result<ConnectionAction, PacketError> {
        let data = &mut Cursor::new(packet.payload());

        match packet.id {
            login_packets::S_HELLO => {
                if let Err(error) = self.expect_pre_play_packet(PrePlayPacket::Hello) {
                    return Ok(self.reject_unexpected_packet(error).await);
                }
                Ok(self.handle_hello(SHello::read_packet(data)?).await)
            }
            login_packets::S_KEY => {
                if let Err(error) = self.expect_pre_play_packet(PrePlayPacket::Key) {
                    return Ok(self.reject_unexpected_packet(error).await);
                }
                Ok(self.handle_key(SKey::read_packet(data)?).await)
            }
            login_packets::S_CUSTOM_QUERY_ANSWER => {
                let packet = SCustomQueryAnswer::read_packet(data)?;
                if self
                    .expect_pre_play_packet(PrePlayPacket::CustomQueryAnswer)
                    .is_err()
                {
                    return Ok(self.reject_unexpected_query_answer().await);
                }
                Ok(self.handle_custom_query_answer(packet).await)
            }
            login_packets::S_OPTIONS_APPLIED => {
                if !packet.payload().is_empty() {
                    return Err(PacketError::MalformedValue(
                        "OptionsApplied requires an empty payload".to_owned(),
                    ));
                }

                if let Err(error) = self.expect_pre_play_packet(PrePlayPacket::OptionsApplied) {
                    return Ok(self.reject_unexpected_packet(error).await);
                }
                Ok(self.handle_options_applied().await)
            }
            login_packets::S_LOGIN_ACKNOWLEDGED => {
                // The packet has no fields; validating it rejects stray bytes.
                SLoginAcknowledged::validate_packet(data)?;
                if let Err(error) = self.expect_pre_play_packet(PrePlayPacket::LoginAcknowledged) {
                    return Ok(self.reject_unexpected_packet(error).await);
                }
                Ok(self.handle_login_acknowledged().await)
            }
            _ => Err(PacketError::InvalidProtocol("Login".to_string())),
        }
    }

    /// Handles a configuration packet.
    pub(crate) async fn handle_config(
        &self,
        packet: RawPacket,
    ) -> Result<ConnectionAction, PacketError> {
        let data = &mut Cursor::new(packet.payload());

        match packet.id {
            config::S_CUSTOM_PAYLOAD => {
                self.handle_config_custom_payload(SCustomPayload::read_packet(data)?);
                Ok(ConnectionAction::none())
            }
            config::S_CLIENT_INFORMATION => {
                self.handle_client_information(SClientInformation::read_packet(data)?)
                    .await;
                Ok(ConnectionAction::none())
            }
            config::S_SELECT_KNOWN_PACKS => {
                if let Err(error) = self.expect_pre_play_packet(PrePlayPacket::SelectKnownPacks) {
                    return Ok(self.reject_unexpected_packet(error).await);
                }
                self.handle_select_known_packs(SSelectKnownPacks::read_packet(data)?)
                    .await;
                Ok(ConnectionAction::none())
            }
            config::S_FINISH_CONFIGURATION => {
                // The packet has no fields; validating it rejects stray bytes.
                SFinishConfiguration::validate_packet(data)?;
                if let Err(error) = self.expect_pre_play_packet(PrePlayPacket::FinishConfiguration)
                {
                    return Ok(self.reject_unexpected_packet(error).await);
                }
                Ok(self.finish_configuration().await)
            }
            _ => Err(PacketError::InvalidProtocol("Config".to_string())),
        }
    }

    fn expect_pre_play_packet(&self, packet: PrePlayPacket) -> Result<(), PacketSequenceError> {
        self.pre_play_state.lock().expect(packet)
    }

    pub(crate) async fn reject_unexpected_packet(
        &self,
        error: PacketSequenceError,
    ) -> ConnectionAction {
        log::warn!("Client {} {error}", self.id);
        self.kick(TextComponent::translated(
            translations::MULTIPLAYER_DISCONNECT_INVALID_PACKET.msg(),
        ))
        .await;
        ConnectionAction::none()
    }

    /// Kick + close when `process_packet` returns `PacketError` (bad decode / unexpected id).
    /// Matches vanilla `Connection.exceptionCaught` (`disconnect.genericReason`).
    pub(crate) async fn reject_packet_decode_error(&self, error: &PacketError) {
        log::warn!("Failed to get packet from client {}: {error}", self.id);
        self.kick_with_flush_timeout(
            TextComponent::translated(
                translations::DISCONNECT_GENERIC_REASON
                    .message([format!("Internal Exception: {error}")]),
            ),
            "packet-decode",
        )
        .await;
    }

    /// Kicks the client with a given reason.
    pub async fn kick(&self, reason: TextComponent) {
        log::info!("Kicking client {}: {:p}", self.id, reason);
        match self.protocol.load() {
            ConnectionProtocol::Login => {
                let packet = CLoginDisconnect::new(&reason, self);
                self.send_bare_packet_now(packet).await;
            }
            ConnectionProtocol::Play | ConnectionProtocol::Config => {
                let packet = CDisconnect::new(&reason, self);
                self.send_bare_packet_now(packet).await;
            }
            ConnectionProtocol::Handshake | ConnectionProtocol::Status => (),
        }
        log::debug!("Closing connection for {}", self.id);
        self.close();
    }
}

impl TextResolutor for JavaTcpClient {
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

#[cfg(test)]
mod tests;
