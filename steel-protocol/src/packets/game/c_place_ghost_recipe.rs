use steel_macros::{ClientPacket, WriteTo};
use steel_registry::packets::play::C_PLACE_GHOST_RECIPE;
use steel_registry::recipe::RecipeDisplay;

/// Shows a recipe in the open menu without placing its ingredients.
#[derive(ClientPacket, WriteTo, Clone, Debug)]
#[packet_id(Play = C_PLACE_GHOST_RECIPE)]
pub struct CPlaceGhostRecipe {
    #[write(as = VarInt)]
    pub container_id: i32,
    pub recipe_display: &'static RecipeDisplay,
}
