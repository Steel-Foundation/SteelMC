use steel_macros::{ReadFrom, ServerPacket};

/// Serverbound request to pick an item from an entity or one of its parts.
#[derive(ReadFrom, ServerPacket, Clone, Debug)]
pub struct SPickItemFromEntity {
    #[read(as = VarInt)]
    pub entity_id: i32,
    pub include_data: bool,
}
