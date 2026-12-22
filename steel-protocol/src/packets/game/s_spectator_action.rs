use std::io::{Cursor, Result};

use steel_macros::ServerPacket;
use steel_utils::codec::VarInt;
use steel_utils::serial::ReadFrom;

#[derive(ServerPacket, Clone, Debug)]
pub struct SSpectatorAction {
    pub spectate_entity_id: Option<i32>,
}

impl ReadFrom for SSpectatorAction {
    fn read(data: &mut Cursor<&[u8]>) -> Result<Self> {
        let raw = VarInt::read(data)?.0;
        if raw == 0 {
            Ok(Self {
                spectate_entity_id: None,
            })
        } else {
            Ok(Self {
                spectate_entity_id: Some(raw.wrapping_sub(1)),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_absent_entity_id() {
        let mut data = Cursor::new([0].as_slice());
        let packet = SSpectatorAction::read(&mut data).expect("packet should parse");

        assert_eq!(packet.spectate_entity_id, None);
    }

    #[test]
    fn reads_present_entity_id_as_varint() {
        // [0xc8, 0x01] = Varint(200)
        let mut data = Cursor::new([0xc8, 0x01].as_slice());
        let packet = SSpectatorAction::read(&mut data).expect("packet should parse");

        assert_eq!(packet.spectate_entity_id, Some(199));
    }

    #[test]
    fn min_varint_does_not_overflow() {
        let mut data = Cursor::new([0x80, 0x80, 0x80, 0x80, 0x08].as_slice());
        let packet = SSpectatorAction::read(&mut data).expect("packet should parse");

        assert_eq!(packet.spectate_entity_id, Some(i32::MAX));
    }
}
