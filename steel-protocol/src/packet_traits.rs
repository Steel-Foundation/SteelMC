//! # Steel Protocol Packet Traits
//!
//! This module contains the traits for the packets.
use std::{
    cell::RefCell,
    io::{Cursor, Write},
    num::NonZeroU32,
    sync::Arc,
};

use flate2::{Compress, Compression, FlushCompress, Status};
use serde::Deserialize;

use steel_utils::{
    FrontVec,
    codec::VarInt,
    serial::{ReadFrom, WriteTo},
};

use crate::utils::{ConnectionProtocol, MAX_PACKET_DATA_SIZE, MAX_PACKET_SIZE, PacketError};

const COMPRESSION_HEADROOM_DIVISOR: usize = 16;
const COMPRESSION_HEADER_TRAILER_BYTES: usize = 64;

// These are the network read/write traits
/// A trait for packets sent from the server to the client.
pub trait ServerPacket: ReadFrom {
    /// Reads a packet that takes up all of the remaining data.
    fn read_packet(data: &mut Cursor<&[u8]>) -> Result<Self, PacketError> {
        let packet = Self::read(data)?;
        ensure_fully_read(data)?;
        Ok(packet)
    }

    /// Validates a packet whose contents the caller has no use for.
    ///
    /// # Errors
    /// - If [`Self::read_packet`] rejects the data.
    fn validate_packet(data: &mut Cursor<&[u8]>) -> Result<(), PacketError> {
        Self::read_packet(data)?;
        Ok(())
    }
}

/// Rejects a packet with bytes left over after its last field.
///
/// # Errors
/// - If `data` has unread bytes.
pub fn ensure_fully_read(data: &Cursor<&[u8]>) -> Result<(), PacketError> {
    let remaining = (data.get_ref().len() as u64).saturating_sub(data.position());
    if remaining == 0 {
        return Ok(());
    }
    Err(PacketError::MalformedValue(format!(
        "{remaining} bytes left over after packet"
    )))
}

/// A trait for packets sent from the client to the server.
pub trait ClientPacket: WriteTo {
    /// Writes the packet to the given writer.
    ///
    /// # Errors
    /// - If the packet fails to write.
    /// - If the protocol is invalid.
    fn write_packet(
        &self,
        writer: &mut impl Write,
        protocol: ConnectionProtocol,
    ) -> Result<(), PacketError> {
        let packet_id = self
            .get_id(protocol)
            .ok_or(PacketError::InvalidProtocol(format!(
                "Invalid protocol {protocol:?}"
            )))?;
        VarInt(packet_id).write(writer)?;
        self.write(writer).map_err(PacketError::from)
    }

    /// Gets the ID of the packet for the given protocol.
    fn get_id(&self, protocol: ConnectionProtocol) -> Option<i32>;
}

/// Information about compression.
#[derive(Copy, Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct CompressionInfo {
    /// The compression threshold used when compression is enabled.
    /// Its an `NonZeroU32` to allow for nullptr optimization in `Option<Self>` cases
    pub threshold: NonZeroU32,
    /// A value between `0..9`.
    /// `1` = Optimize for the best speed of encoding.
    /// `9` = Optimize for the size of data being encoded.
    pub level: i32,
}

impl CompressionInfo {
    /// Vanilla default compression threshold in bytes.
    pub const DEFAULT_THRESHOLD: u32 = 256;
    /// Steel's default zlib compression level.
    ///
    /// Lower levels trade slightly larger packets for less compression CPU per
    /// send.
    pub const DEFAULT_LEVEL: i32 = 2;
}

impl Default for CompressionInfo {
    #[expect(
        clippy::unwrap_used,
        reason = "the default threshold is a known nonzero compression threshold"
    )]
    fn default() -> Self {
        Self {
            threshold: NonZeroU32::new(Self::DEFAULT_THRESHOLD).unwrap(),
            level: Self::DEFAULT_LEVEL,
        }
    }
}

/// Represents an encoded clientbound packet, optionally applying compression based on threshold and level.
///
/// # Packet Size Limits
/// - Maximum packet size: 2097151 bytes (2^21 - 1, max 3-byte `VarInt`)
/// - Maximum uncompressed size for compressed packets: 8388608 bytes (2^23)
/// - Length field must not exceed 3 bytes
///
/// # Packet Encoding Format
///
/// **Without Compression:**
/// ```text
/// [Length: VarInt]     Length of (Packet ID + Data)
/// [Packet ID: VarInt]  Protocol ID from packet report
/// [Data: Byte Array]   Packet payload
/// ```
///
/// **With Compression (size >= threshold):**
/// ```text
/// [Length: VarInt]     Length of (Data Length + compressed data)
/// [Data Length: VarInt] Length of uncompressed (Packet ID + Data)
/// [Compressed Data]    zlib compressed (Packet ID + Data)
/// ```
///
/// **With Compression (size < threshold):**
/// ```text
/// [Length: VarInt]     Length of (Data Length + uncompressed data)
/// [Data Length: VarInt] 0 to indicate uncompressed
/// [Packet ID: VarInt]  Protocol ID from packet report
/// [Data: Byte Array]   Uncompressed packet payload
/// ```
///
/// Compression is only applied when:
/// 1. Compression is enabled via Set Compression packet
/// 2. The uncompressed data length meets/exceeds the threshold
/// 3. The threshold is non-negative
#[derive(Clone)]
pub struct EncodedPacket {
    // This is optimized for reduces allocation
    /// The encoded data.
    pub encoded_data: Arc<FrontVec>,
}

thread_local! {
    static COMPRESSOR: RefCell<ReusableCompressor> = RefCell::new(ReusableCompressor::new());
}

struct ReusableCompressor {
    level: u32,
    compressor: Compress,
}

impl ReusableCompressor {
    fn new() -> Self {
        let level = CompressionInfo::DEFAULT_LEVEL as u32;
        Self {
            level,
            compressor: Compress::new(Compression::new(level), true),
        }
    }

    fn for_level(&mut self, level: u32) -> &mut Compress {
        if self.level == level {
            self.compressor.reset();
        } else {
            self.level = level;
            self.compressor = Compress::new(Compression::new(level), true);
        }
        &mut self.compressor
    }
}

fn compress_reusing(level: u32, input: &[u8], output: &mut Vec<u8>) -> Result<(), PacketError> {
    output.reserve(
        input.len() + input.len() / COMPRESSION_HEADROOM_DIVISOR + COMPRESSION_HEADER_TRAILER_BYTES,
    );
    COMPRESSOR.with(|compressor| {
        let mut compressor = compressor.borrow_mut();
        let status = compressor
            .for_level(level)
            .compress_vec(input, output, FlushCompress::Finish)
            .map_err(|e| PacketError::CompressionFailed(e.to_string()))?;
        if status != Status::StreamEnd {
            return Err(PacketError::CompressionFailed(format!(
                "incomplete deflate stream ({status:?})"
            )));
        }
        Ok(())
    })
}

impl EncodedPacket {
    const HEADER_RESERVE: usize = VarInt::MAX_SIZE * 2;
    const INITIAL_PACKET_CAPACITY: usize = 256;

    fn from_data_uncompressed(mut packet_data: FrontVec) -> Result<Self, PacketError> {
        let data_len = packet_data.len();
        let varint_size = VarInt::written_size(data_len as i32);

        let complete_len = varint_size + data_len;
        if complete_len > MAX_PACKET_SIZE {
            return Err(PacketError::TooLong(complete_len));
        }

        VarInt(data_len as i32).set_in_front(&mut packet_data, varint_size);

        Ok(Self {
            encoded_data: Arc::new(packet_data),
        })
    }

    fn from_packet_data(
        mut packet_data: FrontVec,
        compression: CompressionInfo,
    ) -> Result<Self, PacketError> {
        let data_len = packet_data.len();
        // We dont need any more size check to convert to i32 as MAX_PACKET_DATA_SIZE < i32::MAX
        if data_len + VarInt::MAX_SIZE * 2 > MAX_PACKET_DATA_SIZE {
            return Err(PacketError::TooLong(data_len));
        }

        if data_len >= compression.threshold.get() as _ {
            let mut buf = vec![0u8; Self::HEADER_RESERVE];
            compress_reusing(compression.level as u32, &packet_data, &mut buf)?;

            let payload_len = buf.len() - Self::HEADER_RESERVE;
            let varint_size = VarInt::written_size(data_len as i32);
            let full_len = varint_size + payload_len;
            let full_varint_size = VarInt::written_size(full_len as i32);

            let data_len_start = Self::HEADER_RESERVE - varint_size;
            let mut header = &mut buf[data_len_start..Self::HEADER_RESERVE];
            VarInt(data_len as i32).write(&mut header)?;
            let full_start = data_len_start - full_varint_size;
            let mut header = &mut buf[full_start..data_len_start];
            VarInt(full_len as i32).write(&mut header)?;

            Ok(Self {
                encoded_data: Arc::new(FrontVec::from_vec(buf, full_start)),
            })
        } else {
            // Pushed before data:
            // Length of (Data Length) + length of compressed (Packet ID + Data)
            // 0 to indicate uncompressed

            let data_len_with_header = data_len + 1;
            let varint_size = VarInt::written_size(data_len_with_header as i32);

            VarInt(0).set_in_front(&mut packet_data, 1);
            VarInt(data_len_with_header as i32).set_in_front(&mut packet_data, varint_size);

            Ok(Self {
                encoded_data: Arc::new(packet_data),
            })
        }
    }

    /// Creates a new `EncodedPacket` from a bare packet.
    ///
    /// # Errors
    /// - If the packet fails to write.
    /// - If the packet fails to compress.
    pub fn from_bare<P: ClientPacket>(
        packet: P,
        compression: Option<CompressionInfo>,
        protocol: ConnectionProtocol,
    ) -> Result<Self, PacketError> {
        let buf = Self::write_vec(packet, protocol)?;
        Self::from_data(buf, compression)
    }

    fn write_vec<P: ClientPacket>(
        packet: P,
        protocol: ConnectionProtocol,
    ) -> Result<FrontVec, PacketError> {
        let mut buf = FrontVec::capacity(VarInt::MAX_SIZE + 1, Self::INITIAL_PACKET_CAPACITY);
        packet.write_packet(&mut buf, protocol)?;
        Ok(buf)
    }

    fn from_data(buf: FrontVec, compression: Option<CompressionInfo>) -> Result<Self, PacketError> {
        if let Some(compression) = compression {
            Self::from_packet_data(buf, compression)
        } else {
            Self::from_data_uncompressed(buf)
        }
    }
}
