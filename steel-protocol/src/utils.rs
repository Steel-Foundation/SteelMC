//! # Steel Protocol Utils
//! Utility functions and types for the protocol.

use std::{
    cell::RefCell,
    io, mem,
    pin::Pin,
    task::{Context, Poll},
};

use aes::cipher::BlockSizeUser;
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// An AES-128 CFB-8 encryptor.
pub type Aes128Cfb8Enc = cfb8::Encryptor<aes::Aes128>;
/// An AES-128 CFB-8 decryptor.
pub type Aes128Cfb8Dec = cfb8::Decryptor<aes::Aes128>;

/// The maximum size of a packet.
pub const MAX_PACKET_SIZE: usize = 2_097_152;
/// The maximum size of a packet's data.
pub const MAX_PACKET_DATA_SIZE: usize = 8_388_608;

/// Describes the set of packets a connection understands at a given point.
///
/// A connection always starts out in state [`ConnectionProtocol::Handshake`]. In this state,
/// the client sends its desired protocol using [`crate::packets::handshake::SClientIntention`]. The
/// server then either accepts the connection and switches to the desired
/// protocol, or it disconnects the client (for example, in case of an
/// outdated client).
///
/// Each protocol has a `PacketListener` implementation tied to it for
/// server and client respectively.
///
/// Every packet must correspond to exactly one protocol.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum ConnectionProtocol {
    /// The handshake protocol. This is the initial protocol, in which the client tells the server its intention (i.e. which protocol it wants to use).
    Handshake,
    /// The play protocol. This is the main protocol that is used while "in game" and most normal packets reside in here.
    Play,
    /// The status protocol. This protocol is used when a client pings a server while on the multiplayer screen.
    Status,
    /// The login protocol. This is the first protocol the client switches to to join a server. It handles authentication with the mojang servers. After it is complete, the connection is switched to the PLAY protocol.
    Login,
    /// The configuration protocol. Used for syncing registered registries.
    Config,
}

const MAX_POOLED_PACKET_BUFFERS: usize = 4;
const MAX_POOLED_PACKET_CAPACITY: usize = 256 * 1024;

thread_local! {
    static PACKET_BUFFER_POOL: RefCell<Vec<Vec<u8>>> = const { RefCell::new(Vec::new()) };
}

pub(crate) fn take_packet_buffer(capacity: usize) -> Vec<u8> {
    PACKET_BUFFER_POOL.with(|pool| {
        let mut pool = pool.borrow_mut();
        let index = pool
            .iter()
            .enumerate()
            .filter(|(_, buffer)| buffer.capacity() >= capacity)
            .min_by_key(|(_, buffer)| buffer.capacity())
            .map(|(index, _)| index);
        if let Some(index) = index {
            let mut buffer = pool.swap_remove(index);
            buffer.clear();
            buffer
        } else {
            Vec::with_capacity(capacity)
        }
    })
}

fn recycle_packet_buffer(buffer: Vec<u8>) {
    if buffer.capacity() > MAX_POOLED_PACKET_CAPACITY {
        return;
    }
    PACKET_BUFFER_POOL.with(|pool| {
        let mut pool = pool.borrow_mut();
        if pool.len() < MAX_POOLED_PACKET_BUFFERS {
            pool.push(buffer);
        }
    });
}

/// A raw packet.
///
/// Its receive buffer returns to a per thread pool on drop, so sustained
/// packet traffic does not pay a malloc/free per message.
#[derive(Debug)]
pub struct RawPacket {
    /// The ID of the packet.
    pub id: i32,
    buffer: Vec<u8>,
    payload_start: u32,
}

impl RawPacket {
    /// Creates a raw packet from an already-separated payload.
    #[must_use]
    pub const fn new(id: i32, payload: Vec<u8>) -> Self {
        Self {
            id,
            buffer: payload,
            payload_start: 0,
        }
    }

    #[expect(
        clippy::cast_possible_truncation,
        reason = "packet buffers are limited to MAX_PACKET_DATA_SIZE bytes"
    )]
    pub(crate) fn from_buffer(id: i32, buffer: Vec<u8>, payload_start: usize) -> Self {
        debug_assert!(payload_start <= buffer.len());
        debug_assert!(payload_start <= MAX_PACKET_DATA_SIZE);
        Self {
            id,
            buffer,
            payload_start: payload_start as u32,
        }
    }

    /// Returns the packet payload without its packet ID.
    #[must_use]
    pub fn payload(&self) -> &[u8] {
        &self.buffer[self.payload_start as usize..]
    }
}

impl Drop for RawPacket {
    fn drop(&mut self) {
        recycle_packet_buffer(mem::take(&mut self.buffer));
    }
}

/// An error that can occur when handling packets.
#[derive(Error, Debug)]
pub enum PacketError {
    #[error("failed to decode packet ID")]
    /// Failed to decode the packet ID.
    DecodeID,
    #[error("packet length {0} exceeds maximum length")]
    /// The packet length exceeds the maximum length.
    TooLong(usize),
    #[error("malformed packet length VarInt: {0}")]
    /// The packet length `VarInt` is malformed.
    MalformedLength(String),
    #[error("malformed packet value: {0}")]
    /// A value in the packet is malformed.
    MalformedValue(String),
    #[error("failed to decompress packet: {0}")]
    /// Failed to decompress the packet.
    DecompressionFailed(String),
    #[error("failed to compress packet: {0}")]
    /// Failed to compress the packet.
    CompressionFailed(String),
    #[error("badly compressed packet - size of {0} is below the server threshold")]
    /// The packet declares a compressed size below the server's compression threshold.
    BelowThreshold(usize),
    #[error("failed to decrypt packet: {0}")]
    /// Failed to decrypt the packet.
    DecryptionFailed(String),
    #[error("failed to encrypt packet: {0}")]
    /// Failed to encrypt the packet.
    EncryptionFailed(String),
    #[error("the connection has closed")]
    /// The connection has closed.
    ConnectionClosed,
    #[error("{0}")]
    /// An error occurred when sending a packet.
    SendError(String),
    #[error("Error: {0}")]
    /// An other error occurred.
    Other(String),
    #[error("Invalid protocol: {0}")]
    /// The protocol is invalid.
    InvalidProtocol(String),
}

impl From<io::Error> for PacketError {
    fn from(value: io::Error) -> Self {
        //Todo! Define & Handle all cases
        Self::MalformedValue(value.to_string())
    }
}

const ENCRYPTION_SCRATCH_LEN: usize = 16 * 1024;

/// Encrypts written data and forwards it to the transport in large batches.
pub struct StreamEncryptor<W: AsyncWrite + Unpin> {
    cipher: Aes128Cfb8Enc,
    write: W,
    scratch: Box<[u8]>,
    scratch_start: usize,
    scratch_end: usize,
}

impl<W: AsyncWrite + Unpin> StreamEncryptor<W> {
    /// Creates a new `StreamEncryptor`.
    pub fn new(cipher: Aes128Cfb8Enc, stream: W) -> Self {
        debug_assert_eq!(Aes128Cfb8Enc::block_size(), 1);
        Self {
            cipher,
            write: stream,
            scratch: vec![0; ENCRYPTION_SCRATCH_LEN].into_boxed_slice(),
            scratch_start: 0,
            scratch_end: 0,
        }
    }

    fn poll_write_pending(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        while self.scratch_start < self.scratch_end {
            let pending = &self.scratch[self.scratch_start..self.scratch_end];
            match Pin::new(&mut self.write).poll_write(cx, pending) {
                Poll::Ready(Ok(0)) => {
                    return Poll::Ready(Err(io::ErrorKind::WriteZero.into()));
                }
                Poll::Ready(Ok(written)) => self.scratch_start += written,
                Poll::Ready(Err(err)) => return Poll::Ready(Err(err)),
                Poll::Pending => return Poll::Pending,
            }
        }
        self.scratch_start = 0;
        self.scratch_end = 0;
        Poll::Ready(Ok(()))
    }
}

impl<W: AsyncWrite + Unpin> AsyncWrite for StreamEncryptor<W> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let ref_self = self.get_mut();
        if buf.is_empty() {
            return Poll::Ready(Ok(0));
        }
        let mut consumed = 0;

        loop {
            if let Poll::Ready(result) = ref_self.poll_write_pending(cx) {
                result?;
            } else {
                return if consumed > 0 {
                    Poll::Ready(Ok(consumed))
                } else {
                    Poll::Pending
                };
            }

            let remaining = &buf[consumed..];
            if remaining.is_empty() {
                return Poll::Ready(Ok(consumed));
            }

            let take = remaining.len().min(ref_self.scratch.len());
            let encrypt_result = ref_self
                .cipher
                .encrypt_b2b(&remaining[..take], &mut ref_self.scratch[..take]);
            if encrypt_result.is_err() {
                return Poll::Ready(Err(io::Error::other("CFB8 buffer length mismatch")));
            }
            ref_self.scratch_start = 0;
            ref_self.scratch_end = take;
            consumed += take;
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let ref_self = self.get_mut();
        match ref_self.poll_write_pending(cx) {
            Poll::Ready(Ok(())) => Pin::new(&mut ref_self.write).poll_flush(cx),
            other => other,
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let ref_self = self.get_mut();
        match ref_self.poll_write_pending(cx) {
            Poll::Ready(Ok(())) => Pin::new(&mut ref_self.write).poll_shutdown(cx),
            other => other,
        }
    }
}

/// A stream that decrypts data.
pub struct StreamDecryptor<R: AsyncRead + Unpin> {
    cipher: Aes128Cfb8Dec,
    read: R,
}

impl<R: AsyncRead + Unpin> StreamDecryptor<R> {
    /// Creates a new `StreamDecryptor`.
    pub const fn new(cipher: Aes128Cfb8Dec, stream: R) -> Self {
        Self {
            cipher,
            read: stream,
        }
    }
}

impl<R: AsyncRead + Unpin> AsyncRead for StreamDecryptor<R> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let ref_self = self.get_mut();
        let read = Pin::new(&mut ref_self.read);
        let cipher = &mut ref_self.cipher;

        // Get the starting position
        let original_fill = buf.filled().len();
        // Read the raw data
        let internal_poll = read.poll_read(cx, buf);

        if matches!(internal_poll, Poll::Ready(Ok(()))) {
            cipher.decrypt(&mut buf.filled_mut()[original_fill..]);
        }

        internal_poll
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use aes::cipher::KeyIvInit;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use steel_utils::locks::SyncMutex;

    use super::*;

    const CFB8_KEY: [u8; 16] = [
        0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e,
        0x0f,
    ];
    const CFB8_PLAINTEXT: &[u8] = b"SteelMC network layer known-answer vector 0123456789abcdef";
    const CFB8_CIPHERTEXT: [u8; 58] = [
        0x59, 0xb1, 0xde, 0x22, 0x54, 0xba, 0xdc, 0x54, 0x2e, 0x8b, 0x88, 0xc1, 0x9f, 0x90, 0x88,
        0x76, 0x9a, 0x6f, 0xd2, 0x84, 0x6f, 0x4b, 0xfc, 0x8f, 0xee, 0x26, 0xc7, 0xc6, 0x5a, 0x08,
        0x94, 0x82, 0x4f, 0xd5, 0xa9, 0x8a, 0xf5, 0xa6, 0xd1, 0x17, 0x6a, 0x35, 0xd8, 0x58, 0x97,
        0xaf, 0xfe, 0xbb, 0xe4, 0x7f, 0x5d, 0x87, 0x07, 0x63, 0x65, 0xb0, 0x79, 0xbd,
    ];

    const PLAINTEXT_STRIDE: usize = 31;
    const PLAINTEXT_MODULUS: usize = 251;
    const CHOPPY_MAX_WRITE_BYTES: usize = 4 * 1024;
    const CHOPPY_PLAINTEXT_BYTES: usize = ENCRYPTION_SCRATCH_LEN * 2 + CHOPPY_MAX_WRITE_BYTES;

    struct ChoppyWriter {
        written: Arc<SyncMutex<Vec<u8>>>,
        max_per_write: usize,
        yield_next: bool,
    }

    impl AsyncWrite for ChoppyWriter {
        fn poll_write(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            let this = self.get_mut();
            if this.yield_next {
                this.yield_next = false;
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
            let take = buf.len().min(this.max_per_write);
            this.written.lock().extend_from_slice(&buf[..take]);
            this.yield_next = true;
            Poll::Ready(Ok(take))
        }

        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    fn test_plaintext(len: usize) -> Vec<u8> {
        (0..len)
            .map(|index| (index * PLAINTEXT_STRIDE % PLAINTEXT_MODULUS) as u8)
            .collect()
    }

    async fn encrypt_to_vec(plaintext: &[u8]) -> Vec<u8> {
        let cipher = Aes128Cfb8Enc::new_from_slices(&CFB8_KEY, &CFB8_KEY)
            .expect("fixed test key should be valid");
        let mut wire = Vec::new();
        {
            let mut encryptor = StreamEncryptor::new(cipher, &mut wire);
            encryptor
                .write_all(plaintext)
                .await
                .expect("test encryption should succeed");
            encryptor.flush().await.expect("test flush should succeed");
        }
        wire
    }

    #[tokio::test]
    async fn encryptor_matches_known_cfb8_vector() {
        let wire = encrypt_to_vec(CFB8_PLAINTEXT).await;

        assert_eq!(wire, CFB8_CIPHERTEXT);
    }

    #[tokio::test]
    async fn decryptor_matches_known_cfb8_vector() {
        let cipher = Aes128Cfb8Dec::new_from_slices(&CFB8_KEY, &CFB8_KEY)
            .expect("fixed test key should be valid");
        let mut decryptor = StreamDecryptor::new(cipher, CFB8_CIPHERTEXT.as_slice());
        let mut plaintext = Vec::new();

        decryptor
            .read_to_end(&mut plaintext)
            .await
            .expect("test decryption should succeed");

        assert_eq!(plaintext, CFB8_PLAINTEXT);
    }

    #[tokio::test]
    async fn encryptor_handles_partial_and_pending_writes() {
        let plaintext = test_plaintext(CHOPPY_PLAINTEXT_BYTES);
        let expected = encrypt_to_vec(&plaintext).await;

        let written = Arc::new(SyncMutex::new(Vec::new()));
        let writer = ChoppyWriter {
            written: Arc::clone(&written),
            max_per_write: CHOPPY_MAX_WRITE_BYTES,
            yield_next: false,
        };
        let cipher = Aes128Cfb8Enc::new_from_slices(&CFB8_KEY, &CFB8_KEY)
            .expect("fixed test key should be valid");
        let mut encryptor = StreamEncryptor::new(cipher, writer);
        encryptor
            .write_all(&plaintext)
            .await
            .expect("test encryption should succeed");
        encryptor.flush().await.expect("test flush should succeed");

        {
            let written = written.lock();
            assert_eq!(*written, expected);
        }

        let cipher = Aes128Cfb8Dec::new_from_slices(&CFB8_KEY, &CFB8_KEY)
            .expect("fixed test key should be valid");
        let mut decryptor = StreamDecryptor::new(cipher, expected.as_slice());
        let mut roundtrip = Vec::new();
        decryptor
            .read_to_end(&mut roundtrip)
            .await
            .expect("test decryption should succeed");
        assert_eq!(roundtrip, plaintext);
    }
}
