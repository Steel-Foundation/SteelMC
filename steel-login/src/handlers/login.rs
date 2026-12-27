//! Login state packet handlers.

use text_components::TextComponent;

use steel_core::{player::GameProfile, server::DuplicatePlayerWaitError};
use steel_crypto::session::{SessionKeys, SessionParameters};
use steel_protocol::{
    packets::login::{
        CApplyOptions, CCustomQuery, CKey, CLoginFinished, CSetupCompression, ConnectionOptions,
        SCustomQueryAnswer, SHello, SKey,
    },
    utils::ConnectionProtocol,
};
use steel_registry::packets::CURRENT_MC_PROTOCOL;
use steel_utils::translations;

use crate::{
    AuthError,
    forwarding::{
        ForwardedPlayer, ForwardedProfile, ForwardingRejection, ForwardingStep, LoginQuery,
    },
    is_valid_player_name, mojang_authenticate, offline_uuid,
    tcp_client::{ConnectionAction, ConnectionUpdate, JavaTcpClient, LoginDeadline},
};

/// The name vanilla servers use in the key exchange.
const KEY_EXCHANGE_SERVER_NAME: &str = "server";

impl JavaTcpClient {
    async fn disconnect_duplicate_player(&self, profile: &GameProfile) -> bool {
        let Some(login_deadline) = self.login_deadline.load() else {
            log::error!(
                "Client {} reached duplicate login handling without a deadline",
                self.id
            );
            self.close();
            return false;
        };

        match self
            .server
            .disconnect_duplicate_player_and_wait(
                profile.id(),
                &self.cancel_token,
                login_deadline.expires_at_tick(),
            )
            .await
        {
            Ok(()) => true,
            Err(DuplicatePlayerWaitError::Cancelled) => {
                self.close();
                false
            }
            Err(DuplicatePlayerWaitError::TimedOut) => false,
        }
    }

    async fn finish_verified_login(&self, profile: GameProfile) -> ConnectionAction {
        // A forwarded address is only known by now; check it before evicting an existing session.
        let access_control = &self.server.access_control;
        if let Err(denial) = access_control
            .check_player(&profile.id())
            .and_then(|()| access_control.check_ip(&self.address().ip()))
        {
            self.kick(*denial).await;
            return ConnectionAction::none();
        }

        // Reject full-server logins before evicting an existing session.
        if self.server.is_player_limit_reached(profile.id()) {
            self.kick(TextComponent::translated(
                translations::MULTIPLAYER_DISCONNECT_SERVER_FULL.msg(),
            ))
            .await;
            return ConnectionAction::none();
        }
        self.send_setup_compression().await;
        if !self.disconnect_duplicate_player(&profile).await {
            return ConnectionAction::none();
        }
        self.send_login_finished(&profile).await;
        let sequence_result = self.pre_play_state.lock().complete_login(profile);
        if let Err(error) = sequence_result {
            return self.reject_unexpected_packet(error).await;
        }
        ConnectionAction::none()
    }

    /// Handles the hello packet during the login state.
    pub(crate) async fn handle_hello(&self, packet: SHello) -> ConnectionAction {
        // The hello UUID is client supplied; only authentication or offline derivation is trusted.
        let requested_username = packet.name;
        if !is_valid_player_name(&requested_username) {
            self.kick("Invalid player name".into()).await;
            return ConnectionAction::none();
        }

        if let Some(forwarder) = self.connection_session.player_info_forwarder() {
            let handshake = self.pre_play_state.lock().take_handshake_forwarding();
            let handshake = match handshake {
                Ok(handshake) => handshake,
                Err(error) => return self.reject_unexpected_packet(error).await,
            };
            return match forwarder.on_hello(handshake) {
                Ok(ForwardingStep::Query(query)) => {
                    self.send_forwarding_query(query, requested_username).await
                }
                Ok(ForwardingStep::Complete(player)) => {
                    self.finish_forwarded_login(Ok(player), requested_username)
                        .await
                }
                Err(rejection) => {
                    self.finish_forwarded_login(Err(rejection), requested_username)
                        .await
                }
            };
        }

        if self.server.config.encryption {
            return self.start_key_exchange(requested_username).await;
        }

        let Ok(profile) = GameProfile::new(
            offline_uuid(&requested_username),
            requested_username,
            Vec::new(),
        ) else {
            self.kick("Invalid player name".into()).await;
            return ConnectionAction::none();
        };
        self.finish_verified_login(profile).await
    }

    /// Offers the server's half of the key exchange to the client.
    async fn start_key_exchange(&self, requested_username: String) -> ConnectionAction {
        let authenticate = self.server.config.online_mode;
        let key_exchange = self.server.session_keys.begin_exchange(SessionParameters {
            server_name: KEY_EXCHANGE_SERVER_NAME,
            protocol_version: CURRENT_MC_PROTOCOL,
            authentication_requested: authenticate,
        });
        let salt = key_exchange.salt();
        let public_key = *key_exchange.public_key_der();

        let sequence_result = self
            .pre_play_state
            .lock()
            .wait_for_key(requested_username, key_exchange);
        if let Err(error) = sequence_result {
            return self.reject_unexpected_packet(error).await;
        }

        self.send_bare_packet_now(CKey::new(
            salt,
            KEY_EXCHANGE_SERVER_NAME,
            &public_key,
            authenticate,
        ))
        .await;
        ConnectionAction::none()
    }

    /// Sends the forwarder's login query to the proxy, with a fresh transaction id.
    async fn send_forwarding_query(
        &self,
        query: LoginQuery,
        requested_username: String,
    ) -> ConnectionAction {
        let transaction_id: i32 = rand::random();
        let sequence_result = self
            .pre_play_state
            .lock()
            .wait_for_forwarding(transaction_id, requested_username);
        if let Err(error) = sequence_result {
            return self.reject_unexpected_packet(error).await;
        }
        self.send_bare_packet_now(CCustomQuery::new(
            transaction_id,
            query.channel,
            &query.payload,
        ))
        .await;
        ConnectionAction::none()
    }

    /// Handles the proxy's answer to the forwarder's login query.
    pub(crate) async fn handle_custom_query_answer(
        &self,
        packet: SCustomQueryAnswer,
    ) -> ConnectionAction {
        let Some(forwarder) = self.connection_session.player_info_forwarder() else {
            return self.reject_unexpected_query_answer().await;
        };
        let sequence_result = self
            .pre_play_state
            .lock()
            .begin_forwarded_authentication(packet.transaction_id);
        let Ok(requested_username) = sequence_result else {
            return self.reject_unexpected_query_answer().await;
        };
        let result = forwarder.on_query_answer(packet.payload.as_deref());
        self.finish_forwarded_login(result, requested_username)
            .await
    }

    /// Vanilla rejects every login query answer it did not expect.
    pub(crate) async fn reject_unexpected_query_answer(&self) -> ConnectionAction {
        self.kick(TextComponent::translated(
            translations::MULTIPLAYER_DISCONNECT_UNEXPECTED_QUERY_RESPONSE.msg(),
        ))
        .await;
        ConnectionAction::none()
    }

    /// Completes login with the identity the proxy forwarded, or kicks with its rejection.
    async fn finish_forwarded_login(
        &self,
        result: Result<ForwardedPlayer, ForwardingRejection>,
        requested_username: String,
    ) -> ConnectionAction {
        let result = result.and_then(|player| {
            let profile = match player.profile {
                ForwardedProfile::Complete(profile) => profile,
                ForwardedProfile::NameFromHello { id, properties } => {
                    GameProfile::new(id, requested_username, properties).map_err(|error| {
                        ForwardingRejection::new(
                            format!("invalid forwarded player profile: {error}"),
                            "Invalid forwarded player profile",
                        )
                    })?
                }
            };
            Ok((player.address, profile))
        });
        let (address, profile) = match result {
            Ok(accepted) => accepted,
            Err(rejection) => {
                self.log_forwarding_rejection(&rejection.log_reason);
                self.kick(*rejection.disconnect).await;
                return ConnectionAction::none();
            }
        };
        self.set_forwarded_ip(address);
        self.finish_verified_login(profile).await
    }

    /// Handles the client's half of the key exchange and authenticates the player.
    pub(crate) async fn handle_key(&self, packet: SKey) -> ConnectionAction {
        let sequence_result = self.pre_play_state.lock().begin_authentication();
        let (requested_username, key_exchange) = match sequence_result {
            Ok(accepted) => accepted,
            Err(error) => return self.reject_unexpected_packet(error).await,
        };

        let session_keys = match key_exchange.finish(
            &requested_username,
            &packet.public_key,
            &packet.integrity_digest,
        ) {
            Ok(session_keys) => session_keys,
            Err(error) => {
                log::warn!("Client {} failed the key exchange: {error}", self.id);
                self.kick("Invalid key".into()).await;
                return ConnectionAction::none();
            }
        };

        let profile = if self.server.config.online_mode {
            match mojang_authenticate(
                &requested_username,
                &session_keys.authentication_digest,
                self.server.config.auth_server.as_deref(),
            )
            .await
            {
                Ok(profile) => profile,
                Err(error) => {
                    self.kick(match error {
                        AuthError::FailedResponse => TextComponent::translated(
                            translations::MULTIPLAYER_DISCONNECT_AUTHSERVERS_DOWN.msg(),
                        ),
                        AuthError::UnverifiedUsername => TextComponent::translated(
                            translations::MULTIPLAYER_DISCONNECT_UNVERIFIED_USERNAME.msg(),
                        ),
                        AuthError::InvalidAuthServer(auth_server) => {
                            log::error!(
                                "Invalid authentication server URL configured: {auth_server}"
                            );
                            TextComponent::translated(
                                translations::MULTIPLAYER_DISCONNECT_AUTHSERVERS_DOWN.msg(),
                            )
                        }
                        e => e.to_string().into(),
                    })
                    .await;
                    return ConnectionAction::none();
                }
            }
        } else {
            let Ok(profile) = GameProfile::new(
                offline_uuid(&requested_username),
                requested_username,
                Vec::new(),
            ) else {
                self.kick("Invalid player name".into()).await;
                return ConnectionAction::none();
            };
            profile
        };

        self.request_encryption(profile, session_keys).await
    }

    /// Asks the client to encrypt the connection with the exchanged keys.
    async fn request_encryption(
        &self,
        profile: GameProfile,
        session_keys: SessionKeys,
    ) -> ConnectionAction {
        let sequence_result = self
            .pre_play_state
            .lock()
            .wait_for_encryption(profile, session_keys);
        if let Err(error) = sequence_result {
            return self.reject_unexpected_packet(error).await;
        }
        self.send_bare_packet_now(CApplyOptions::new(ConnectionOptions::ENCRYPTION))
            .await;
        ConnectionAction::none()
    }

    /// Encrypts both directions once the client has done the same, then finishes the login.
    pub(crate) async fn handle_options_applied(&self) -> ConnectionAction {
        let sequence_result = self.pre_play_state.lock().finish_encryption();
        let (profile, session_keys) = match sequence_result {
            Ok(accepted) => accepted,
            Err(error) => return self.reject_unexpected_packet(error).await,
        };

        let Ok(_) = self
            .connection_updates
            .send(ConnectionUpdate::EnableEncryption(session_keys.outbound))
        else {
            self.kick("Failed to send connection update".into()).await;
            return ConnectionAction::none();
        };

        tokio::select! {
            () = self.connection_updated.notified() => {}
            () = self.cancel_token.cancelled() => return ConnectionAction::none(),
        }

        self.finish_verified_login(profile)
            .await
            .with_reader_encryption(session_keys.inbound)
    }

    /// Announces the compression threshold before the successful login response.
    async fn send_setup_compression(&self) {
        let Some(compression) = self.server.config.compression else {
            return;
        };
        // No packet reaches `i32::MAX` bytes, so saturating never changes which ones are compressed.
        let threshold = i32::try_from(compression.threshold.get()).unwrap_or(i32::MAX);
        self.send_bare_packet_now(CSetupCompression::new(threshold))
            .await;
    }

    /// Sends the successful login response.
    async fn send_login_finished(&self, profile: &GameProfile) {
        let options = if self.server.config.compression.is_some() {
            ConnectionOptions::COMPRESSION
        } else {
            ConnectionOptions::empty()
        };
        self.send_bare_packet_now(CLoginFinished::new(
            profile,
            self.connection_session.session_id(),
            options,
        ))
        .await;
    }

    /// Starts compression and the configuration state once the client acknowledged the login.
    pub(crate) async fn handle_login_acknowledged(&self) -> ConnectionAction {
        let sequence_result = self.pre_play_state.lock().acknowledge_login();
        if let Err(error) = sequence_result {
            return self.reject_unexpected_packet(error).await;
        }
        self.login_deadline
            .store(Some(LoginDeadline::from_start_tick(
                self.server.current_tick(),
            )));
        self.protocol.store(ConnectionProtocol::Config);

        let compression = self.server.config.compression;
        self.compression.store(compression);
        self.start_configuration().await;
        compression.map_or_else(ConnectionAction::none, ConnectionAction::reader_compression)
    }
}
