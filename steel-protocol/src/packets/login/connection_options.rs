use std::io::{Result, Write};

use bitflags::bitflags;

use steel_utils::serial::WriteTo;

bitflags! {
    /// Transport features both sides switch on together.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct ConnectionOptions: u8 {
        const ENCRYPTION = 1;
        const COMPRESSION = 1 << 1;
    }
}

impl WriteTo for ConnectionOptions {
    fn write(&self, writer: &mut impl Write) -> Result<()> {
        self.bits().write(writer)
    }
}
