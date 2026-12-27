use std::io::{Result, Write};

use steel_macros::{ClientPacket, WriteTo};
use steel_registry::packets::play::C_RECIPE_BOOK_ADD;
use steel_registry::recipe::RecipeDisplayEntry;
use steel_utils::serial::WriteTo;

const FLAG_NOTIFICATION: u8 = 1;
const FLAG_HIGHLIGHT: u8 = 2;

#[derive(ClientPacket, WriteTo, Clone, Debug)]
#[packet_id(Play = C_RECIPE_BOOK_ADD)]
pub struct CRecipeBookAdd {
    #[write(as = Prefixed(VarInt))]
    pub entries: Vec<RecipeBookAddEntry>,
    pub replace: bool,
}

#[derive(Clone, Debug)]
pub struct RecipeBookAddEntry {
    pub contents: &'static RecipeDisplayEntry,
    pub notification: bool,
    pub highlight: bool,
}

impl WriteTo for RecipeBookAddEntry {
    fn write(&self, writer: &mut impl Write) -> Result<()> {
        self.contents.write(writer)?;
        let mut flags = 0;
        if self.notification {
            flags |= FLAG_NOTIFICATION;
        }
        if self.highlight {
            flags |= FLAG_HIGHLIGHT;
        }
        flags.write(writer)
    }
}
