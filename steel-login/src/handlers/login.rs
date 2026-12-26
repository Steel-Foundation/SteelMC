//! Login state packet handlers.

use sha1::Sha1;
use sha2::Digest;
use text_components::TextComponent;

use steel_core::{player::GameProfile, server::DuplicatePlayerWaitError};
use steel_crypto::key_store::{DecryptError, KeyStore};
use steel_protocol::{
    packets::login::{
        CCustomQuery, CHello, CLoginCompression, CLoginFinished, SCustomQueryAnswer, SHello, SKey,
    },
    utils::ConnectionProtocol,
};
use steel_utils::translations;

use crate::{
    AuthError,
    forwarding::{
        ForwardedPlayer, ForwardedProfile, ForwardingRejection, ForwardingStep, LoginQuery,
    },
    is_valid_player_name, mojang_authenticate, offline_uuid, signed_bytes_be_to_hex,
    tcp_client::{ConnectionAction, ConnectionUpdate, JavaTcpClient, LoginDeadline},
};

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

    async fn finish_verified_login(
        &self,
        profile: GameProfile,
        reader_encryption: Option<[u8; 16]>,
    ) -> ConnectionAction {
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
        let action = self.send_login_compression().await;
        if !self.disconnect_duplicate_player(&profile).await {
            return ConnectionAction::none();
        }
        self.send_login_finished(&profile).await;
        let sequence_result = self.pre_play_state.lock().complete_login(profile);
        if let Err(error) = sequence_result {
            return self.reject_unexpected_packet(error).await;
        }
        match reader_encryption {
            Some(key) => action.with_reader_encryption(key),
            None => action,
        }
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
            let sequence_result = self.pre_play_state.lock().wait_for_key(requested_username);
            if let Err(error) = sequence_result {
                return self.reject_unexpected_packet(error).await;
            }

            let challenge: [u8; 4] = rand::random();
            self.challenge.store(challenge);

            self.send_bare_packet_now(CHello::new(
                String::new(),
                &self.server.key_store.public_key_der,
                challenge,
                self.server.config.online_mode,
            ))
            .await;
            return ConnectionAction::none();
        }

        let Ok(profile) = GameProfile::new(
            offline_uuid(&requested_username),
            requested_username,
            Vec::new(),
        ) else {
            self.kick("Invalid player name".into()).await;
            return ConnectionAction::none();
        };
        self.finish_verified_login(profile, None).await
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
        self.finish_verified_login(profile, None).await
    }

    /// Handles the key packet during the login state, used for encryption.
    pub(crate) async fn handle_key(&self, packet: SKey) -> ConnectionAction {
        let sequence_result = self.pre_play_state.lock().begin_authentication();
        let requested_username = match sequence_result {
            Ok(requested_username) => requested_username,
            Err(error) => return self.reject_unexpected_packet(error).await,
        };
        let challenge = self.challenge.load();

        let Ok(secret_key) =
            Self::decrypt_shared_secret(&self.server.key_store, &packet, challenge)
        else {
            self.kick("Invalid key".into()).await;
            return ConnectionAction::none();
        };

        let Ok(_) = self
            .connection_updates
            .send(ConnectionUpdate::EnableEncryption(secret_key))
        else {
            self.kick("Failed to send connection update".into()).await;
            return ConnectionAction::none();
        };

        tokio::select! {
            () = self.connection_updated.notified() => {}
            () = self.cancel_token.cancelled() => return ConnectionAction::none(),
        }

        let profile = if self.server.config.online_mode {
            let server_hash = &Sha1::new()
                .chain_update(secret_key)
                .chain_update(&self.server.key_store.public_key_der)
                .finalize();

            let server_hash = signed_bytes_be_to_hex(server_hash);

            match mojang_authenticate(
                &requested_username,
                &server_hash,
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

        self.finish_verified_login(profile, Some(secret_key)).await
    }

    /// Decrypts the shared secret and checks the challenge response.
    ///
    /// Every failure must get the same disconnect to avoid a padding oracle.
    /// Both are decrypted up front so rejections cost equal RSA work (not constant time).
    fn decrypt_shared_secret(
        key_store: &KeyStore,
        packet: &SKey,
        challenge: [u8; 4],
    ) -> Result<[u8; 16], DecryptError> {
        let challenge_response = key_store.decrypt(&packet.challenge);
        let secret_key = key_store.decrypt(&packet.key);

        if challenge_response? != challenge {
            return Err(DecryptError);
        }

        secret_key?.try_into().map_err(|_| DecryptError)
    }

    /// Negotiates packet compression before the successful login response.
    ///
    /// # Panics
    /// This function will panic if the compression threshold cannot be converted to an i32.
    async fn send_login_compression(&self) -> ConnectionAction {
        let mut action = ConnectionAction::none();
        if let Some(compression) = self.server.config.compression {
            self.send_bare_packet_now(CLoginCompression::new(
                compression
                    .threshold
                    .get()
                    .try_into()
                    .expect("Failed to convert compression threshold to i32"),
            ))
            .await;
            self.compression.store(Some(compression));
            action = ConnectionAction::reader_compression(compression);
        }

        action
    }

    /// Sends the successful login response.
    async fn send_login_finished(&self, profile: &GameProfile) {
        self.send_bare_packet_now(CLoginFinished::new(
            profile,
            self.connection_session.session_id(),
        ))
        .await;
    }

    /// Handles the login acknowledged packet and transitions to the configuration state.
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

        self.start_configuration().await;
        ConnectionAction::none()
    }
}

#[cfg(test)]
mod tests {
    use rsa::Pkcs1v15Encrypt;

    use super::*;

    const CHALLENGE: [u8; 4] = [1, 2, 3, 4];
    const SECRET: [u8; 16] = [7; 16];

    fn encrypt(key_store: &KeyStore, data: &[u8]) -> Vec<u8> {
        steel_crypto::public_key_from_bytes(&key_store.public_key_der)
            .expect("server public key should parse")
            .encrypt(&mut rand::rng(), Pkcs1v15Encrypt, data)
            .expect("encryption should succeed")
    }

    #[test]
    fn decrypt_shared_secret_accepts_valid_packet() {
        let key_store = KeyStore::create();
        let packet = SKey {
            key: encrypt(&key_store, &SECRET),
            challenge: encrypt(&key_store, &CHALLENGE),
        };

        let secret = JavaTcpClient::decrypt_shared_secret(&key_store, &packet, CHALLENGE)
            .expect("valid packet should decrypt");
        assert_eq!(secret, SECRET);
    }

    // Implicit rejection can return synthetic plaintext for invalid padding.
    // Use invalid ciphertext lengths to exercise the RSA error path.
    #[test]
    fn decrypt_shared_secret_rejects_all_failures_alike() {
        let key_store = KeyStore::create();
        let cases = [
            (
                "invalid secret ciphertext length",
                Vec::new(),
                encrypt(&key_store, &CHALLENGE),
            ),
            (
                "invalid challenge ciphertext length",
                encrypt(&key_store, &SECRET),
                Vec::new(),
            ),
            (
                "wrong challenge",
                encrypt(&key_store, &SECRET),
                encrypt(&key_store, &[9, 9, 9, 9]),
            ),
            (
                "wrong secret length",
                encrypt(&key_store, &[7; 8]),
                encrypt(&key_store, &CHALLENGE),
            ),
        ];

        for (case, key, challenge) in cases {
            let packet = SKey { key, challenge };
            let result = JavaTcpClient::decrypt_shared_secret(&key_store, &packet, CHALLENGE);
            assert!(matches!(result, Err(DecryptError)), "{case}");
        }
    }
}
