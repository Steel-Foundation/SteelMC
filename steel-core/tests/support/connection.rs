use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use text_components::TextComponent;

use steel_protocol::packet_traits::{CompressionInfo, EncodedPacket};
use steel_utils::locks::SyncMutex;

use crate::player::connection::NetworkConnection;

#[derive(Default)]
pub(crate) struct TestConnection {
    closed: AtomicBool,
    packets: Option<Arc<SyncMutex<Vec<EncodedPacket>>>>,
}

impl TestConnection {
    pub(crate) fn recording(packets: Arc<SyncMutex<Vec<EncodedPacket>>>) -> Self {
        Self {
            packets: Some(packets),
            ..Self::default()
        }
    }
}

impl NetworkConnection for TestConnection {
    fn compression(&self) -> Option<CompressionInfo> {
        None
    }

    fn send_encoded(&self, packet: EncodedPacket) {
        if let Some(packets) = &self.packets {
            packets.lock().push(packet);
        }
    }

    fn send_encoded_bundle(&self, bundle: Vec<EncodedPacket>) {
        if let Some(packets) = &self.packets {
            packets.lock().extend(bundle);
        }
    }

    fn disconnect_with_reason(&self, _reason: TextComponent) {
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
