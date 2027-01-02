//! Login and configuration packet sequencing.

use std::{
    fmt::{self, Display, Formatter},
    mem,
};

use steel_core::player::GameProfile;
use steel_crypto::session::{SessionKeyExchange, SessionKeys};
use steel_protocol::utils::ConnectionProtocol;

use crate::forwarding::ForwardedPlayer;

/// Exact state within the broad login protocol.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LoginPhase {
    Hello,
    Key,
    Forwarding,
    Authenticating,
    ApplyingEncryption,
    ProtocolSwitching,
}

/// Active vanilla configuration task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConfigurationPhase {
    SynchronizeRegistries,
    JoinWorld,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PrePlayPhase {
    Handshake,
    Status,
    Login(LoginPhase),
    Configuration(ConfigurationPhase),
    Play,
}

impl Display for PrePlayPhase {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Handshake => formatter.write_str("handshake"),
            Self::Status => formatter.write_str("status"),
            Self::Login(LoginPhase::Hello) => formatter.write_str("login hello"),
            Self::Login(LoginPhase::Key) => formatter.write_str("login key"),
            Self::Login(LoginPhase::Forwarding) => formatter.write_str("login proxy forwarding"),
            Self::Login(LoginPhase::Authenticating) => formatter.write_str("login authentication"),
            Self::Login(LoginPhase::ApplyingEncryption) => {
                formatter.write_str("login encryption setup")
            }
            Self::Login(LoginPhase::ProtocolSwitching) => {
                formatter.write_str("login protocol switching")
            }
            Self::Configuration(ConfigurationPhase::SynchronizeRegistries) => {
                formatter.write_str("known-pack negotiation")
            }
            Self::Configuration(ConfigurationPhase::JoinWorld) => {
                formatter.write_str("configuration finish")
            }
            Self::Play => formatter.write_str("play"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PrePlayPacket {
    ClientIntention,
    Hello,
    Key,
    CustomQueryAnswer,
    OptionsApplied,
    LoginAcknowledged,
    SelectKnownPacks,
    FinishConfiguration,
}

impl Display for PrePlayPacket {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::ClientIntention => formatter.write_str("client intention"),
            Self::Hello => formatter.write_str("hello packet"),
            Self::Key => formatter.write_str("key packet"),
            Self::CustomQueryAnswer => formatter.write_str("custom query answer"),
            Self::OptionsApplied => formatter.write_str("options acknowledgement"),
            Self::LoginAcknowledged => formatter.write_str("login acknowledgement"),
            Self::SelectKnownPacks => formatter.write_str("known-pack selection"),
            Self::FinishConfiguration => formatter.write_str("configuration acknowledgement"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PacketSequenceError {
    packet: PrePlayPacket,
    phase: PrePlayPhase,
}

impl Display for PacketSequenceError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(formatter, "received {} during {}", self.packet, self.phase)
    }
}

#[derive(Debug)]
enum LoginState {
    Hello {
        /// Player data a proxy forwarded in the handshake, handed to the forwarder at hello.
        handshake_forwarding: Option<ForwardedPlayer>,
    },
    Key {
        requested_username: String,
        key_exchange: SessionKeyExchange,
    },
    Forwarding {
        transaction_id: i32,
        requested_username: String,
    },
    Authenticating,
    ApplyingEncryption {
        authenticated_profile: GameProfile,
        session_keys: SessionKeys,
    },
    ProtocolSwitching {
        authenticated_profile: GameProfile,
    },
}

#[derive(Debug)]
enum State {
    Handshake,
    Status,
    Login(LoginState),
    Configuration {
        phase: ConfigurationPhase,
        authenticated_profile: GameProfile,
    },
    Play,
}

/// Semantic state for the pre-play protocol.
///
/// The broad connection protocol still selects packet IDs. This state additionally
/// owns login identity and the exact response expected from the client, preventing
/// an unauthenticated or partially configured connection from reaching play.
#[derive(Debug)]
pub(crate) struct PrePlayState {
    state: State,
}

impl PrePlayState {
    pub(crate) const fn new() -> Self {
        Self {
            state: State::Handshake,
        }
    }

    pub(crate) const fn phase(&self) -> PrePlayPhase {
        match &self.state {
            State::Handshake => PrePlayPhase::Handshake,
            State::Status => PrePlayPhase::Status,
            State::Login(LoginState::Hello { .. }) => PrePlayPhase::Login(LoginPhase::Hello),
            State::Login(LoginState::Key { .. }) => PrePlayPhase::Login(LoginPhase::Key),
            State::Login(LoginState::Forwarding { .. }) => {
                PrePlayPhase::Login(LoginPhase::Forwarding)
            }
            State::Login(LoginState::Authenticating) => {
                PrePlayPhase::Login(LoginPhase::Authenticating)
            }
            State::Login(LoginState::ApplyingEncryption { .. }) => {
                PrePlayPhase::Login(LoginPhase::ApplyingEncryption)
            }
            State::Login(LoginState::ProtocolSwitching { .. }) => {
                PrePlayPhase::Login(LoginPhase::ProtocolSwitching)
            }
            State::Configuration { phase, .. } => PrePlayPhase::Configuration(*phase),
            State::Play => PrePlayPhase::Play,
        }
    }

    pub(crate) fn select_protocol(
        &mut self,
        protocol: ConnectionProtocol,
    ) -> Result<(), PacketSequenceError> {
        if !matches!(&self.state, State::Handshake) {
            return Err(self.unexpected(PrePlayPacket::ClientIntention));
        }

        self.state = match protocol {
            ConnectionProtocol::Status => State::Status,
            ConnectionProtocol::Login => State::Login(LoginState::Hello {
                handshake_forwarding: None,
            }),
            _ => return Err(self.unexpected(PrePlayPacket::ClientIntention)),
        };
        Ok(())
    }

    pub(crate) const fn expect(&self, packet: PrePlayPacket) -> Result<(), PacketSequenceError> {
        let expected = matches!(
            (&self.state, packet),
            (State::Login(LoginState::Hello { .. }), PrePlayPacket::Hello)
                | (State::Login(LoginState::Key { .. }), PrePlayPacket::Key)
                | (
                    State::Login(LoginState::Forwarding { .. }),
                    PrePlayPacket::CustomQueryAnswer
                )
                | (
                    State::Login(LoginState::ApplyingEncryption { .. }),
                    PrePlayPacket::OptionsApplied
                )
                | (
                    State::Login(LoginState::ProtocolSwitching { .. }),
                    PrePlayPacket::LoginAcknowledged
                )
                | (
                    State::Configuration {
                        phase: ConfigurationPhase::SynchronizeRegistries,
                        ..
                    },
                    PrePlayPacket::SelectKnownPacks
                )
                | (
                    State::Configuration {
                        phase: ConfigurationPhase::JoinWorld,
                        ..
                    },
                    PrePlayPacket::FinishConfiguration
                )
        );
        if expected {
            Ok(())
        } else {
            Err(self.unexpected(packet))
        }
    }

    /// Stores player data a proxy forwarded in the login handshake.
    pub(crate) fn set_handshake_forwarding(
        &mut self,
        player: ForwardedPlayer,
    ) -> Result<(), PacketSequenceError> {
        let State::Login(LoginState::Hello {
            handshake_forwarding,
        }) = &mut self.state
        else {
            return Err(self.unexpected(PrePlayPacket::ClientIntention));
        };
        *handshake_forwarding = Some(player);
        Ok(())
    }

    /// Takes the handshake-forwarded player data when hello arrives.
    pub(crate) const fn take_handshake_forwarding(
        &mut self,
    ) -> Result<Option<ForwardedPlayer>, PacketSequenceError> {
        let State::Login(LoginState::Hello {
            handshake_forwarding,
        }) = &mut self.state
        else {
            return Err(self.unexpected(PrePlayPacket::Hello));
        };
        Ok(handshake_forwarding.take())
    }

    pub(crate) fn wait_for_key(
        &mut self,
        requested_username: String,
        key_exchange: SessionKeyExchange,
    ) -> Result<(), PacketSequenceError> {
        self.expect(PrePlayPacket::Hello)?;
        self.state = State::Login(LoginState::Key {
            requested_username,
            key_exchange,
        });
        Ok(())
    }

    /// Accepts the client's key, returning the username from hello and the pending exchange.
    pub(crate) fn begin_authentication(
        &mut self,
    ) -> Result<(String, SessionKeyExchange), PacketSequenceError> {
        self.expect(PrePlayPacket::Key)?;
        let authenticating = State::Login(LoginState::Authenticating);
        match mem::replace(&mut self.state, authenticating) {
            State::Login(LoginState::Key {
                requested_username,
                key_exchange,
            }) => Ok((requested_username, key_exchange)),
            previous => {
                self.state = previous;
                Err(self.unexpected(PrePlayPacket::Key))
            }
        }
    }

    /// Waits for the client to confirm that it switched to `session_keys`.
    pub(crate) fn wait_for_encryption(
        &mut self,
        authenticated_profile: GameProfile,
        session_keys: SessionKeys,
    ) -> Result<(), PacketSequenceError> {
        if !matches!(&self.state, State::Login(LoginState::Authenticating)) {
            return Err(self.unexpected(PrePlayPacket::OptionsApplied));
        }
        self.state = State::Login(LoginState::ApplyingEncryption {
            authenticated_profile,
            session_keys,
        });
        Ok(())
    }

    /// Accepts the encryption confirmation, leaving the profile to be verified.
    pub(crate) fn finish_encryption(
        &mut self,
    ) -> Result<(GameProfile, SessionKeys), PacketSequenceError> {
        self.expect(PrePlayPacket::OptionsApplied)?;
        let authenticating = State::Login(LoginState::Authenticating);
        match mem::replace(&mut self.state, authenticating) {
            State::Login(LoginState::ApplyingEncryption {
                authenticated_profile,
                session_keys,
            }) => Ok((authenticated_profile, session_keys)),
            previous => {
                self.state = previous;
                Err(self.unexpected(PrePlayPacket::OptionsApplied))
            }
        }
    }

    /// Waits for the proxy's answer to the forwarding query sent with `transaction_id`.
    pub(crate) fn wait_for_forwarding(
        &mut self,
        transaction_id: i32,
        requested_username: String,
    ) -> Result<(), PacketSequenceError> {
        self.expect(PrePlayPacket::Hello)?;
        self.state = State::Login(LoginState::Forwarding {
            transaction_id,
            requested_username,
        });
        Ok(())
    }

    /// Accepts the forwarding answer only for the outstanding query's transaction id, returning
    /// the username from hello.
    pub(crate) fn begin_forwarded_authentication(
        &mut self,
        transaction_id: i32,
    ) -> Result<String, PacketSequenceError> {
        let State::Login(LoginState::Forwarding {
            transaction_id: expected,
            requested_username,
        }) = &mut self.state
        else {
            return Err(self.unexpected(PrePlayPacket::CustomQueryAnswer));
        };
        if *expected != transaction_id {
            return Err(self.unexpected(PrePlayPacket::CustomQueryAnswer));
        }
        let requested_username = mem::take(requested_username);
        self.state = State::Login(LoginState::Authenticating);
        Ok(requested_username)
    }

    pub(crate) fn complete_login(
        &mut self,
        authenticated_profile: GameProfile,
    ) -> Result<(), PacketSequenceError> {
        if !matches!(
            &self.state,
            State::Login(LoginState::Hello { .. } | LoginState::Authenticating)
        ) {
            return Err(self.unexpected(PrePlayPacket::LoginAcknowledged));
        }
        self.state = State::Login(LoginState::ProtocolSwitching {
            authenticated_profile,
        });
        Ok(())
    }

    pub(crate) fn acknowledge_login(&mut self) -> Result<(), PacketSequenceError> {
        self.expect(PrePlayPacket::LoginAcknowledged)?;
        let previous = mem::replace(&mut self.state, State::Play);
        match previous {
            State::Login(LoginState::ProtocolSwitching {
                authenticated_profile,
            }) => {
                self.state = State::Configuration {
                    phase: ConfigurationPhase::SynchronizeRegistries,
                    authenticated_profile,
                };
                Ok(())
            }
            previous => {
                self.state = previous;
                Err(self.unexpected(PrePlayPacket::LoginAcknowledged))
            }
        }
    }

    pub(crate) fn select_known_packs(&mut self) -> Result<(), PacketSequenceError> {
        self.expect(PrePlayPacket::SelectKnownPacks)?;
        let State::Configuration { phase, .. } = &mut self.state else {
            return Err(self.unexpected(PrePlayPacket::SelectKnownPacks));
        };
        *phase = ConfigurationPhase::JoinWorld;
        Ok(())
    }

    pub(crate) fn finish_configuration(&mut self) -> Result<GameProfile, PacketSequenceError> {
        self.expect(PrePlayPacket::FinishConfiguration)?;
        let previous = mem::replace(&mut self.state, State::Play);
        match previous {
            State::Configuration {
                authenticated_profile,
                ..
            } => Ok(authenticated_profile),
            previous => {
                self.state = previous;
                Err(self.unexpected(PrePlayPacket::FinishConfiguration))
            }
        }
    }

    const fn unexpected(&self, packet: PrePlayPacket) -> PacketSequenceError {
        PacketSequenceError {
            packet,
            phase: self.phase(),
        }
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use steel_core::player::{GameProfile, offline_uuid};
    use steel_crypto::session::{
        STREAM_KEY_BYTES, SessionKeyExchange, SessionKeyStore, SessionKeys, SessionParameters,
        StreamKey,
    };
    use steel_protocol::utils::ConnectionProtocol;

    use super::{ConfigurationPhase, LoginPhase, PrePlayPacket, PrePlayPhase, PrePlayState};

    fn profile(id: Uuid, name: &str) -> GameProfile {
        GameProfile::new(id, name.to_owned(), Vec::new()).expect("valid test profile")
    }

    fn key_exchange() -> SessionKeyExchange {
        SessionKeyStore::create().begin_exchange(SessionParameters {
            server_name: "server",
            protocol_version: 0,
            authentication_requested: true,
        })
    }

    fn session_keys() -> SessionKeys {
        let stream_key = StreamKey {
            key: [1; STREAM_KEY_BYTES],
            iv: [2; STREAM_KEY_BYTES],
        };
        SessionKeys {
            inbound: stream_key,
            outbound: stream_key,
            authentication_digest: String::new(),
        }
    }

    fn login_state() -> PrePlayState {
        let mut state = PrePlayState::new();
        state
            .select_protocol(ConnectionProtocol::Login)
            .expect("handshake should enter login");
        state
    }

    #[test]
    fn online_flow_uses_only_the_authenticated_profile() {
        let mut state = login_state();
        let authenticated_id = Uuid::from_u128(1);

        state
            .wait_for_key("Steve".to_string(), key_exchange())
            .expect("hello should start key exchange");
        assert_eq!(
            state
                .begin_authentication()
                .expect("key should start authentication")
                .0,
            "Steve"
        );
        state
            .wait_for_encryption(profile(authenticated_id, "Steve"), session_keys())
            .expect("Mojang profile should start encryption");
        assert!(state.acknowledge_login().is_err());
        assert!(
            state
                .complete_login(profile(authenticated_id, "Steve"))
                .is_err()
        );
        let (authenticated_profile, _) = state
            .finish_encryption()
            .expect("client should confirm encryption");
        assert!(state.finish_encryption().is_err());
        state
            .complete_login(authenticated_profile)
            .expect("encrypted connection should complete login");
        state
            .acknowledge_login()
            .expect("client should acknowledge login");
        state
            .select_known_packs()
            .expect("client should select known packs");
        let accepted = state
            .finish_configuration()
            .expect("client should finish configuration");

        assert_eq!(accepted.id(), authenticated_id);
        assert_eq!(state.phase(), PrePlayPhase::Play);
    }

    #[test]
    fn offline_flow_uses_the_server_derived_profile() {
        let mut state = login_state();
        let offline_id = offline_uuid("Steve");

        state
            .complete_login(profile(offline_id, "Steve"))
            .expect("offline profile should complete login after hello");
        state
            .acknowledge_login()
            .expect("client should acknowledge login");
        state
            .select_known_packs()
            .expect("client should select known packs");
        let accepted = state
            .finish_configuration()
            .expect("client should finish configuration");

        assert_eq!(accepted.id(), offline_id);
        assert_eq!(state.phase(), PrePlayPhase::Play);
    }

    #[test]
    fn forwarding_flow_requires_the_matching_query_answer() {
        let mut state = login_state();
        state
            .wait_for_forwarding(7, "Steve".to_owned())
            .expect("hello should start forwarding");

        assert!(state.acknowledge_login().is_err());
        assert!(
            state
                .complete_login(profile(Uuid::from_u128(1), "Steve"))
                .is_err()
        );
        assert!(state.begin_forwarded_authentication(8).is_err());
        assert_eq!(state.phase(), PrePlayPhase::Login(LoginPhase::Forwarding));

        state
            .begin_forwarded_authentication(7)
            .expect("matching answer should start authentication");
        assert!(state.begin_forwarded_authentication(7).is_err());
        state
            .complete_login(profile(Uuid::from_u128(1), "Steve"))
            .expect("forwarded profile should complete login");
        assert_eq!(
            state.phase(),
            PrePlayPhase::Login(LoginPhase::ProtocolSwitching)
        );
    }

    #[test]
    fn skipped_authentication_does_not_advance_login() {
        let mut state = login_state();

        assert!(state.acknowledge_login().is_err());
        assert_eq!(state.phase(), PrePlayPhase::Login(LoginPhase::Hello));

        state
            .wait_for_key("Steve".to_string(), key_exchange())
            .expect("hello should start key exchange");

        assert!(state.expect(PrePlayPacket::LoginAcknowledged).is_err());
        assert!(state.acknowledge_login().is_err());
        assert_eq!(state.phase(), PrePlayPhase::Login(LoginPhase::Key));
    }

    #[test]
    fn skipped_known_pack_negotiation_does_not_finish_configuration() {
        let mut state = login_state();
        state
            .complete_login(profile(offline_uuid("Steve"), "Steve"))
            .expect("offline profile should complete login");
        state
            .acknowledge_login()
            .expect("client should acknowledge login");

        assert!(state.expect(PrePlayPacket::FinishConfiguration).is_err());
        assert!(state.finish_configuration().is_err());
        assert_eq!(
            state.phase(),
            PrePlayPhase::Configuration(ConfigurationPhase::SynchronizeRegistries)
        );
    }

    #[test]
    fn repeated_packets_do_not_advance_the_sequence() {
        let mut state = login_state();
        state
            .wait_for_key("Steve".to_string(), key_exchange())
            .expect("hello should start key exchange");
        assert!(state.expect(PrePlayPacket::Hello).is_err());
        assert_eq!(state.phase(), PrePlayPhase::Login(LoginPhase::Key));

        assert_eq!(
            state
                .begin_authentication()
                .expect("key should start authentication")
                .0,
            "Steve"
        );
        assert!(state.begin_authentication().is_err());
        assert_eq!(
            state.phase(),
            PrePlayPhase::Login(LoginPhase::Authenticating)
        );

        state
            .complete_login(profile(Uuid::from_u128(1), "Steve"))
            .expect("authentication should complete login");
        state
            .acknowledge_login()
            .expect("client should acknowledge login");
        assert!(state.acknowledge_login().is_err());
        assert_eq!(
            state.phase(),
            PrePlayPhase::Configuration(ConfigurationPhase::SynchronizeRegistries)
        );

        state
            .select_known_packs()
            .expect("client should select known packs");
        assert!(state.select_known_packs().is_err());
        assert_eq!(
            state.phase(),
            PrePlayPhase::Configuration(ConfigurationPhase::JoinWorld)
        );

        state
            .finish_configuration()
            .expect("client should finish configuration");
        assert!(state.finish_configuration().is_err());
        assert_eq!(state.phase(), PrePlayPhase::Play);
    }
}
