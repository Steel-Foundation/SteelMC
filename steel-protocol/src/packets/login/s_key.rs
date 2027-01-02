use steel_macros::{ReadFrom, ServerPacket};

#[derive(ReadFrom, ServerPacket, Clone, Debug)]
pub struct SKey {
    /// X25519 key in DER-encoded X.509 format.
    #[read(as = Prefixed(VarInt), bound = 128)]
    pub public_key: Vec<u8>,
    /// Proves that the client derived the same session keys.
    pub integrity_digest: [u8; 32],
}
