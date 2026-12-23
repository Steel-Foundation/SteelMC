use steel_macros::{ClientPacket, WriteTo};
use steel_registry::packets::login::C_SETUP_COMPRESSION;

/// Announces the compression threshold. Compression starts once
/// [`ConnectionOptions::COMPRESSION`](super::ConnectionOptions::COMPRESSION) is applied.
#[derive(ClientPacket, WriteTo, Clone, Debug)]
#[packet_id(Login = C_SETUP_COMPRESSION)]
pub struct CSetupCompression {
    #[write(as = VarInt)]
    pub threshold: i32,
}

impl CSetupCompression {
    #[must_use]
    pub const fn new(threshold: i32) -> Self {
        Self { threshold }
    }
}
