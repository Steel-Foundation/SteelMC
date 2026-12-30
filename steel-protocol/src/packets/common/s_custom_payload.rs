use std::io::{Cursor, Error, Read, Result};

use steel_macros::ServerPacket;
use steel_utils::Identifier;
use steel_utils::serial::ReadFrom;

/// Largest payload accepted on a channel the server does not decode, in bytes.
const MAX_PAYLOAD_SIZE: usize = 32_767;
/// Largest `minecraft:brand` payload: a `VarInt` length and a 32767 character UTF-8 string.
const MAX_BRAND_PAYLOAD_SIZE: usize = 3 + MAX_PAYLOAD_SIZE * 3;

#[derive(ServerPacket, Clone, Debug)]
pub struct SCustomPayload {
    pub identifier: Identifier,
    pub payload: Payload,
}

#[derive(Clone, Debug)]
pub struct Payload(pub Vec<u8>);

impl ReadFrom for SCustomPayload {
    fn read(data: &mut Cursor<&[u8]>) -> Result<Self> {
        let identifier = Identifier::read(data)?;
        let max_size = if identifier == Identifier::vanilla_static("brand") {
            MAX_BRAND_PAYLOAD_SIZE
        } else {
            MAX_PAYLOAD_SIZE
        };
        let mut payload = Vec::new();
        data.take(max_size as u64 + 1).read_to_end(&mut payload)?;
        if payload.len() > max_size {
            return Err(Error::other(format!(
                "Payload may not be larger than {max_size} bytes"
            )));
        }
        Ok(Self {
            identifier,
            payload: Payload(payload),
        })
    }
}
