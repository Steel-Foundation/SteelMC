use steel_macros::{ClientPacket, WriteTo};
use steel_registry::packets::login::C_KEY;

/// Starts the key exchange with the server's half of it.
#[derive(ClientPacket, WriteTo, Clone, Debug)]
#[packet_id(Login = C_KEY)]
pub struct CKey<'a> {
    pub salt: i64,
    #[write(as = Prefixed(VarInt), bound = 20)]
    pub server_id: &'a str,
    /// X25519 key in DER-encoded X.509 format.
    #[write(as = Prefixed(VarInt))]
    pub public_key: &'a [u8],
    pub should_authenticate: bool,
}

impl<'a> CKey<'a> {
    #[must_use]
    pub const fn new(
        salt: i64,
        server_id: &'a str,
        public_key: &'a [u8],
        should_authenticate: bool,
    ) -> Self {
        Self {
            salt,
            server_id,
            public_key,
            should_authenticate,
        }
    }
}
