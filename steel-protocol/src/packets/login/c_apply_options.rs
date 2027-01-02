use steel_macros::{ClientPacket, WriteTo};
use steel_registry::packets::login::C_APPLY_OPTIONS;

use super::ConnectionOptions;

/// Asks the client to switch on `options` and confirm with
/// [`SOptionsApplied`](super::SOptionsApplied).
#[derive(ClientPacket, WriteTo, Clone, Debug)]
#[packet_id(Login = C_APPLY_OPTIONS)]
pub struct CApplyOptions {
    pub options: ConnectionOptions,
}

impl CApplyOptions {
    #[must_use]
    pub const fn new(options: ConnectionOptions) -> Self {
        Self { options }
    }
}
