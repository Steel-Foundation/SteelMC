use steel_macros::{ReadFrom, ServerPacket};

/// A recipe-book click, naming the recipe by its display id.
#[derive(ServerPacket, ReadFrom, Clone, Debug)]
pub struct SPlaceRecipe {
    #[read(as = VarInt)]
    pub container_id: i32,
    #[read(as = VarInt)]
    pub recipe: i32,
    pub use_max_items: bool,
}
