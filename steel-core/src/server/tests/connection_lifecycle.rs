use std::net::{IpAddr, Ipv4Addr};
use std::{
    io::Cursor,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::Poll,
};

use text_components::TextComponent;
use tokio::{io::BufReader, runtime::Builder, sync::mpsc};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use steel_protocol::{
    packet_reader::TCPNetworkDecoder,
    packet_traits::{CompressionInfo, EncodedPacket},
};
use steel_registry::packets::play;
use steel_utils::{
    codec::VarInt,
    locks::{AsyncMutex, SyncMutex},
    serial::WriteTo,
    translations,
};

use crate::server::Server;
use crate::server::player_admission::PlayerAdmissionState;
use crate::server::tests::test_server;
use crate::test_support::fresh_test_world;
use crate::{
    player::connection::{
        JavaConnection, JavaNetworkWriter, JavaTransportRead, NetworkConnection, OutboundPacket,
    },
    player::{ClientInformation, GameProfile, Player, PlayerConnection, PlayerSession},
    server::DuplicatePlayerWaitError,
    world::World,
};

fn java_test_player(
    server: &Arc<Server>,
    world: Arc<World>,
    uuid: Uuid,
) -> (
    Arc<Player>,
    mpsc::UnboundedReceiver<OutboundPacket>,
    JavaNetworkWriter,
) {
    let (outgoing_packets, receiver) = mpsc::unbounded_channel();
    let cancel_token = CancellationToken::new();
    let network_writer = Arc::new(AsyncMutex::new(None));
    let session = Arc::new(PlayerSession::new(10, 10, ClientInformation::default()));
    let connection = Arc::new(PlayerConnection::Java(JavaConnection::new(
        outgoing_packets,
        cancel_token,
        None,
        Arc::clone(&network_writer),
        1,
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        Arc::clone(&session),
    )));
    let player = Player::new(
        GameProfile::new(uuid, "TestPlayer".to_owned(), Vec::new()).expect("valid test profile"),
        connection,
        Arc::clone(&session),
        world,
        Arc::downgrade(server),
        Arc::clone(&server.config),
        1,
    );
    assert!(session.bind_initial_player(&player));
    (player, receiver, network_writer)
}

#[test]
fn malformed_play_payload_queues_disconnect() {
    let world_fixture = fresh_test_world("malformed_play_payload");
    let world = &world_fixture.world;
    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime should initialize");
    runtime.block_on(async {
        let server = test_server(Arc::clone(world), super::PermissionSubjectIndex::new())
            .await
            .expect("test server should initialize");
        let (player, mut receiver, _) =
            java_test_player(&server, Arc::clone(world), Uuid::from_u128(1));
        let PlayerConnection::Java(connection) = player.connection.as_ref() else {
            panic!("test player should use a Java connection");
        };

        // A complete frame containing the keep-alive ID but missing its payload.
        let mut frame = Vec::new();
        VarInt::from(VarInt::written_size(play::S_KEEP_ALIVE))
            .write(&mut frame)
            .expect("frame length should encode");
        VarInt(play::S_KEEP_ALIVE)
            .write(&mut frame)
            .expect("packet ID should encode");
        let transport: JavaTransportRead = Box::new(Cursor::new(frame));
        let reader = TCPNetworkDecoder::new(BufReader::new(transport));
        connection.listener(reader, server).await;

        assert!(connection.closed());
        let packet = receiver
            .try_recv()
            .expect("listener should queue a packet before closing")
            .into_disconnect()
            .expect("queued packet should be a disconnect");
        let mut decoder = TCPNetworkDecoder::new(packet.encoded_data.as_slice());
        let packet = decoder
            .get_raw_packet()
            .await
            .expect("disconnect packet should decode");
        assert_eq!(packet.id, play::C_DISCONNECT);
    });
}

#[test]
fn blocked_disconnect_write_does_not_delay_player_removal() {
    let world_fixture = fresh_test_world("blocked_disconnect_write");
    let world = &world_fixture.world;
    let runtime = Builder::new_current_thread().enable_all().build();
    let Ok(runtime) = runtime else {
        panic!("test runtime should initialize");
    };

    runtime.block_on(async {
        let server = test_server(Arc::clone(world), super::PermissionSubjectIndex::new()).await;
        let Ok(server) = server else {
            panic!("test server should initialize");
        };
        let (player, receiver, network_writer) =
            java_test_player(&server, Arc::clone(world), Uuid::from_u128(1));

        assert!(server.online_players.insert(Arc::clone(&player)));
        assert!(world.add_player(Arc::clone(&player), super::ResetReason::InitialJoin));
        let _ = player.mark_joined_world();
        assert!(player.has_joined_world());

        let writer_guard = network_writer.lock().await;
        {
            let PlayerConnection::Java(connection) = player.connection.as_ref() else {
                panic!("test player should use a Java connection");
            };
            let sender = connection.sender(receiver);
            tokio::pin!(sender);

            player.disconnect("test disconnect");
            assert!(matches!(futures::poll!(&mut sender), Poll::Pending));

            let pending = server.process_player_disconnects();
            assert_eq!(pending.len(), 1);
            assert!(
                server
                    .online_players
                    .get_by_uuid(&player.gameprofile.id())
                    .is_none()
            );
            assert!(
                world
                    .players
                    .get_by_uuid(&player.gameprofile.id())
                    .is_none()
            );
            assert!(matches!(futures::poll!(&mut sender), Poll::Pending));

            drop(pending);
            drop(writer_guard);
            sender.await;
        }

        drop(player);
        drop(network_writer);
        drop(server);
    });
}

struct DisconnectRecordingConnection {
    reasons: Arc<SyncMutex<Vec<TextComponent>>>,
    closed: AtomicBool,
}

impl NetworkConnection for DisconnectRecordingConnection {
    fn compression(&self) -> Option<CompressionInfo> {
        None
    }

    fn send_encoded(&self, _packet: EncodedPacket) {}

    fn send_encoded_bundle(&self, _packets: Vec<EncodedPacket>) {}

    fn disconnect_with_reason(&self, reason: TextComponent) {
        self.reasons.lock().push(reason);
        self.close();
    }

    fn tick(&self) {}

    fn latency(&self) -> i32 {
        0
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Release);
    }

    fn closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }
}

#[test]
fn duplicate_login_evicts_relocating_player_and_waits_for_disconnect_admission_release() {
    let world_fixture = fresh_test_world("duplicate_relocation_wait");
    let world = &world_fixture.world;
    let runtime = Builder::new_current_thread().enable_all().build();
    let Ok(runtime) = runtime else {
        panic!("test runtime should initialize");
    };

    runtime.block_on(async {
        let server = test_server(Arc::clone(world), super::PermissionSubjectIndex::new()).await;
        let Ok(server) = server else {
            panic!("test server should initialize");
        };
        let uuid = Uuid::from_u128(1);
        let reasons = Arc::new(SyncMutex::new(Vec::new()));
        let connection = Arc::new(PlayerConnection::Other(Box::new(
            DisconnectRecordingConnection {
                reasons: Arc::clone(&reasons),
                closed: AtomicBool::new(false),
            },
        )));
        let session = Arc::new(PlayerSession::new(10, 10, ClientInformation::default()));
        let player = Player::new(
            GameProfile::new(uuid, "TestPlayer".to_owned(), Vec::new())
                .expect("valid test profile"),
            connection,
            Arc::clone(&session),
            Arc::clone(world),
            Arc::downgrade(&server),
            Arc::clone(&server.config),
            1,
        );
        assert!(session.bind_initial_player(&player));

        assert!(server.online_players.insert(Arc::clone(&player)));
        assert!(world.add_player(Arc::clone(&player), super::ResetReason::InitialJoin));
        let _ = player.mark_joined_world();
        assert!(player.has_joined_world());
        assert!(
            server
                .player_admissions
                .lock()
                .insert(uuid, PlayerAdmissionState::Relocating)
                .is_none()
        );

        let pending = {
            let replacement_cancel = CancellationToken::new();
            let replacement =
                server.disconnect_duplicate_player_and_wait(uuid, &replacement_cancel, 601);
            tokio::pin!(replacement);

            assert!(matches!(futures::poll!(&mut replacement), Poll::Pending));
            assert_eq!(
                reasons.lock().as_slice(),
                &[TextComponent::translated(
                    translations::MULTIPLAYER_DISCONNECT_DUPLICATE_LOGIN.msg(),
                )]
            );

            server.release_player_admission(uuid, PlayerAdmissionState::Relocating);
            let pending = server.process_player_disconnects();
            assert_eq!(pending.len(), 1);
            assert_eq!(
                server.player_admissions.lock().get(&uuid),
                Some(&PlayerAdmissionState::Disconnecting)
            );
            assert!(matches!(futures::poll!(&mut replacement), Poll::Pending));

            server.release_player_admission(uuid, PlayerAdmissionState::Disconnecting);
            assert!(matches!(
                futures::poll!(&mut replacement),
                Poll::Ready(Ok(()))
            ));
            pending
        };

        let first_reservation = server.try_reserve_player_join(uuid);
        let Some(first_reservation) = first_reservation else {
            panic!("configuration should reserve the released UUID");
        };
        assert!(server.try_reserve_player_join(uuid).is_none());
        drop(first_reservation);
        let second_reservation = server.try_reserve_player_join(uuid);
        assert!(second_reservation.is_some());
        drop(second_reservation);

        drop(pending);
        drop(player);
        drop(server);
    });
}

#[test]
fn duplicate_login_wait_matches_vanillas_deadline_ordering() {
    let world_fixture = fresh_test_world("duplicate_login_deadline");
    let world = &world_fixture.world;
    let runtime = Builder::new_current_thread().enable_all().build();
    let Ok(runtime) = runtime else {
        panic!("test runtime should initialize");
    };

    runtime.block_on(async {
        let server = test_server(Arc::clone(world), super::PermissionSubjectIndex::new()).await;
        let Ok(server) = server else {
            panic!("test server should initialize");
        };
        let uuid = Uuid::from_u128(1);
        assert!(
            server
                .player_admissions
                .lock()
                .insert(uuid, PlayerAdmissionState::Disconnecting)
                .is_none()
        );

        {
            let replacement_cancel = CancellationToken::new();
            let replacement =
                server.disconnect_duplicate_player_and_wait(uuid, &replacement_cancel, 601);
            tokio::pin!(replacement);

            assert!(matches!(futures::poll!(&mut replacement), Poll::Pending));
            for _ in 0..600 {
                let _ = server.advance_server_tick();
            }
            assert_eq!(server.current_tick(), 600);
            assert!(matches!(futures::poll!(&mut replacement), Poll::Pending));

            let _ = server.advance_server_tick();
            assert!(matches!(
                futures::poll!(&mut replacement),
                Poll::Ready(Err(DuplicatePlayerWaitError::TimedOut))
            ));
        }

        server.release_player_admission(uuid, PlayerAdmissionState::Disconnecting);

        let boundary_uuid = Uuid::from_u128(2);
        assert!(
            server
                .player_admissions
                .lock()
                .insert(boundary_uuid, PlayerAdmissionState::Disconnecting)
                .is_none()
        );
        {
            let replacement_cancel = CancellationToken::new();
            let replacement = server.disconnect_duplicate_player_and_wait(
                boundary_uuid,
                &replacement_cancel,
                602,
            );
            tokio::pin!(replacement);

            assert!(matches!(futures::poll!(&mut replacement), Poll::Pending));
            server.release_player_admission(boundary_uuid, PlayerAdmissionState::Disconnecting);
            let _ = server.advance_server_tick();
            assert!(matches!(
                futures::poll!(&mut replacement),
                Poll::Ready(Ok(()))
            ));
        }

        drop(server);
    });
}
