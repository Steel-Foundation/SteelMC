use steel_macros::{ClientPacket, WriteTo};
use steel_registry::packets::config::C_UPDATE_ENABLED_FEATURES;
use steel_utils::Identifier;

#[derive(ClientPacket, WriteTo, Clone, Debug)]
#[packet_id(Config = C_UPDATE_ENABLED_FEATURES)]
pub struct CUpdateEnabledFeatures {
    #[write(as = Prefixed(VarInt))]
    pub packs: Vec<Identifier>,
}

impl CUpdateEnabledFeatures {
    #[must_use]
    pub const fn new(packs: Vec<Identifier>) -> Self {
        Self { packs }
    }
}
