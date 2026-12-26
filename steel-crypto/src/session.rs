//! Key agreement for encrypted connections.
//!
//! Both sides derive their stream keys from an X25519 exchange and prove agreement on the
//! handshake parameters with an HMAC over them.

use std::fmt::{self, Debug, Formatter};
use std::sync::Arc;
use std::time::{Duration, Instant};

use data_encoding::BASE32HEX;
use hkdf::Hkdf;
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use thiserror::Error;
use x25519_dalek::{PublicKey, SharedSecret, StaticSecret};

use steel_utils::locks::SyncMutex;
use steel_utils::random::{Random, legacy_random::LegacyRandom};

type HmacSha256 = Hmac<Sha256>;

/// Size of the stream cipher keys and initialization vectors in bytes.
pub const STREAM_KEY_BYTES: usize = 16;
/// Size of the client's integrity digest in bytes.
pub const INTEGRITY_DIGEST_BYTES: usize = 32;

const X25519_KEY_BYTES: usize = 32;
/// The X.509 `SubjectPublicKeyInfo` header in front of every raw X25519 key.
const X25519_DER_HEADER: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x6e, 0x03, 0x21, 0x00,
];
/// Size of a DER-encoded X25519 public key in bytes.
pub const PUBLIC_KEY_DER_BYTES: usize = X25519_DER_HEADER.len() + X25519_KEY_BYTES;

/// Fixed part of the key derivation salt, following the per-connection salt.
const KEY_DERIVATION_SALT: [i64; 3] = [
    3_195_254_534_265_565_831,
    8_302_438_179_253_405_948,
    6_794_457_759_077_931_664,
];
/// Authentication setting as it is encoded in the integrity digest.
const AUTHENTICATION_REQUESTED: u8 = 1;
const AUTHENTICATION_NOT_REQUESTED: u8 = 2;
const DIGEST_SEPARATOR: &[u8] = b"+";
/// Leading bytes of the authentication HMAC that make up the session server id.
const AUTHENTICATION_DIGEST_BYTES: usize = 25;

/// Vanilla's default `key-rotation-period-seconds`.
const KEY_ROTATION_PERIOD: Duration = Duration::from_mins(1);

/// Why a client's half of the key exchange was rejected.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum KeyExchangeError {
    #[error("malformed client public key")]
    MalformedPublicKey,
    #[error("client public key has a small order")]
    SmallOrderPublicKey,
    #[error("integrity digest mismatch")]
    IntegrityMismatch,
}

/// The server's X25519 key pair, replaced periodically.
pub struct SessionKeyStore {
    current: SyncMutex<RotatingKeyPair>,
}

struct RotatingKeyPair {
    key_pair: Arc<SessionKeyPair>,
    created_at: Instant,
}

impl RotatingKeyPair {
    fn generate() -> Self {
        Self {
            key_pair: Arc::new(SessionKeyPair::new(rand::random())),
            created_at: Instant::now(),
        }
    }
}

struct SessionKeyPair {
    secret: StaticSecret,
    public_key_der: [u8; PUBLIC_KEY_DER_BYTES],
}

impl SessionKeyPair {
    fn new(secret: [u8; X25519_KEY_BYTES]) -> Self {
        let secret = StaticSecret::from(secret);
        let mut public_key_der = [0; PUBLIC_KEY_DER_BYTES];
        let (header, key) = public_key_der.split_at_mut(X25519_DER_HEADER.len());
        header.copy_from_slice(&X25519_DER_HEADER);
        key.copy_from_slice(PublicKey::from(&secret).as_bytes());
        Self {
            secret,
            public_key_der,
        }
    }
}

impl SessionKeyStore {
    /// Creates a store with a fresh key pair.
    #[must_use]
    pub fn create() -> Self {
        Self {
            current: SyncMutex::new(RotatingKeyPair::generate()),
        }
    }

    /// Starts a key exchange for one connection.
    #[must_use]
    pub fn begin_exchange(&self, parameters: SessionParameters) -> SessionKeyExchange {
        let mut current = self.current.lock();
        if current.created_at.elapsed() > KEY_ROTATION_PERIOD {
            *current = RotatingKeyPair::generate();
        }
        SessionKeyExchange {
            parameters,
            salt: rand::random(),
            key_pair: Arc::clone(&current.key_pair),
        }
    }
}

/// Handshake values both sides must agree on.
#[derive(Debug, Clone)]
pub struct SessionParameters {
    pub server_name: &'static str,
    pub protocol_version: i32,
    pub authentication_requested: bool,
}

/// The server's half of a key exchange that waits for the client's key.
pub struct SessionKeyExchange {
    parameters: SessionParameters,
    salt: i64,
    key_pair: Arc<SessionKeyPair>,
}

impl Debug for SessionKeyExchange {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SessionKeyExchange")
            .field("parameters", &self.parameters)
            .finish_non_exhaustive()
    }
}

impl SessionKeyExchange {
    /// The per-connection salt sent to the client.
    #[must_use]
    pub const fn salt(&self) -> i64 {
        self.salt
    }

    /// The server's public key in DER-encoded X.509 format.
    #[must_use]
    pub fn public_key_der(&self) -> &[u8; PUBLIC_KEY_DER_BYTES] {
        &self.key_pair.public_key_der
    }

    /// Derives the session keys, verifying that the client derived the same ones.
    pub fn finish(
        &self,
        client_name: &str,
        client_key_der: &[u8],
        client_digest: &[u8; INTEGRITY_DIGEST_BYTES],
    ) -> Result<SessionKeys, KeyExchangeError> {
        let shared_secret = self.shared_secret(client_key_der)?;
        let mut salt = self.salt.to_be_bytes().to_vec();
        salt.extend(
            KEY_DERIVATION_SALT
                .iter()
                .flat_map(|part| part.to_be_bytes()),
        );
        let kdf = Hkdf::<Sha256>::new(Some(&salt), shared_secret.as_bytes());

        let peers = format!("a={};b={client_name}", self.parameters.server_name);
        let connection = format!("{peers};protocol={}", self.parameters.protocol_version);

        self.integrity_mac(&kdf, &peers, client_name, client_key_der)
            .verify_slice(client_digest)
            .map_err(|_| KeyExchangeError::IntegrityMismatch)?;

        // The verified digest also seeds both initialization vectors.
        let mut iv_random =
            LegacyRandom::from_seed(i64::from(java_hash_code(client_digest)) as u64);
        let outbound_iv = next_iv(&mut iv_random);
        let inbound_iv = next_iv(&mut iv_random);

        Ok(SessionKeys {
            inbound: StreamKey {
                key: derive_key(&kdf, "b_to_a", &connection),
                iv: inbound_iv,
            },
            outbound: StreamKey {
                key: derive_key(&kdf, "a_to_b", &connection),
                iv: outbound_iv,
            },
            authentication_digest: self.authentication_digest(&kdf, &peers, client_key_der),
        })
    }

    fn shared_secret(&self, client_key_der: &[u8]) -> Result<SharedSecret, KeyExchangeError> {
        let client_key: [u8; X25519_KEY_BYTES] = client_key_der
            .strip_prefix(&X25519_DER_HEADER)
            .and_then(|key| key.try_into().ok())
            .ok_or(KeyExchangeError::MalformedPublicKey)?;
        let shared_secret = self
            .key_pair
            .secret
            .diffie_hellman(&PublicKey::from(client_key));
        if !shared_secret.was_contributory() {
            return Err(KeyExchangeError::SmallOrderPublicKey);
        }
        Ok(shared_secret)
    }

    fn integrity_mac(
        &self,
        kdf: &Hkdf<Sha256>,
        peers: &str,
        client_name: &str,
        client_key_der: &[u8],
    ) -> HmacSha256 {
        let authentication = if self.parameters.authentication_requested {
            AUTHENTICATION_REQUESTED
        } else {
            AUTHENTICATION_NOT_REQUESTED
        };
        let key = derive_key::<INTEGRITY_DIGEST_BYTES>(kdf, "verify", peers);
        mac_over_fields(
            &key,
            &[
                &self.parameters.protocol_version.to_be_bytes(),
                &self.salt.to_be_bytes(),
                &[authentication],
                self.parameters.server_name.as_bytes(),
                self.public_key_der(),
                client_name.as_bytes(),
                client_key_der,
            ],
        )
    }

    fn authentication_digest(
        &self,
        kdf: &Hkdf<Sha256>,
        peers: &str,
        client_key_der: &[u8],
    ) -> String {
        let key = derive_key::<INTEGRITY_DIGEST_BYTES>(kdf, "authenticate", peers);
        let digest = mac_over_fields(&key, &[self.public_key_der(), client_key_der])
            .finalize()
            .into_bytes();
        BASE32HEX.encode(&digest[..AUTHENTICATION_DIGEST_BYTES])
    }
}

/// Keys of an encrypted connection, seen from the server.
#[derive(Clone, Debug)]
pub struct SessionKeys {
    /// Decrypts data from the client.
    pub inbound: StreamKey,
    /// Encrypts data to the client.
    pub outbound: StreamKey,
    /// The server id the client registered with the session server.
    pub authentication_digest: String,
}

/// Key and initialization vector for one direction of a connection.
#[derive(Clone, Copy)]
pub struct StreamKey {
    pub key: [u8; STREAM_KEY_BYTES],
    pub iv: [u8; STREAM_KEY_BYTES],
}

impl Debug for StreamKey {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("StreamKey").finish_non_exhaustive()
    }
}

fn derive_key<const LENGTH: usize>(kdf: &Hkdf<Sha256>, purpose: &str, info: &str) -> [u8; LENGTH] {
    let mut key = [0; LENGTH];
    kdf.expand(format!("{purpose};{info}").as_bytes(), &mut key)
        .expect("session keys are shorter than the HKDF output limit");
    key
}

fn mac_over_fields(key: &[u8], fields: &[&[u8]]) -> HmacSha256 {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts keys of any length");
    for (index, field) in fields.iter().enumerate() {
        if index > 0 {
            mac.update(DIGEST_SEPARATOR);
        }
        mac.update(field);
    }
    mac
}

/// Java's `Arrays.hashCode(byte[])`.
fn java_hash_code(bytes: &[u8]) -> i32 {
    bytes.iter().fold(1_i32, |hash, &byte| {
        hash.wrapping_mul(31)
            .wrapping_add(i32::from(byte.cast_signed()))
    })
}

/// Java's `Random.nextBytes` for one initialization vector.
fn next_iv(random: &mut LegacyRandom) -> [u8; STREAM_KEY_BYTES] {
    let mut iv = [0; STREAM_KEY_BYTES];
    for chunk in iv.as_chunks_mut().0 {
        *chunk = random.next_i32().to_le_bytes();
    }
    iv
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    use super::*;

    #[derive(Deserialize)]
    struct Fixture {
        exchanges: Vec<ExchangeFixture>,
    }

    #[derive(Deserialize)]
    struct ExchangeFixture {
        protocol_version: i32,
        salt: i64,
        authenticate: bool,
        client_name: String,
        server_private_key: String,
        server_public_key: String,
        client_public_key: String,
        integrity_digest: String,
        authentication_digest: String,
        inbound: StreamFixture,
        outbound: StreamFixture,
    }

    #[derive(Deserialize)]
    struct StreamFixture {
        key: String,
        iv: String,
    }

    impl ExchangeFixture {
        fn load_all() -> Vec<Self> {
            let fixture: Fixture =
                serde_json::from_str(include_str!("../test_assets/session_key_exchanges.json"))
                    .unwrap();
            assert!(!fixture.exchanges.is_empty());
            fixture.exchanges
        }

        fn exchange(&self) -> SessionKeyExchange {
            let secret: [u8; X25519_KEY_BYTES] = bytes(&self.server_private_key);
            SessionKeyExchange {
                parameters: SessionParameters {
                    server_name: "server",
                    protocol_version: self.protocol_version,
                    authentication_requested: self.authenticate,
                },
                salt: self.salt,
                key_pair: Arc::new(SessionKeyPair::new(secret)),
            }
        }
    }

    fn bytes<const LENGTH: usize>(hex: &str) -> [u8; LENGTH] {
        hex::decode(hex).unwrap().try_into().unwrap()
    }

    #[test]
    fn derived_keys_match_vanilla() {
        for fixture in ExchangeFixture::load_all() {
            let exchange = fixture.exchange();
            assert_eq!(
                hex::encode(exchange.public_key_der()),
                fixture.server_public_key
            );

            let keys = exchange
                .finish(
                    &fixture.client_name,
                    &hex::decode(&fixture.client_public_key).unwrap(),
                    &bytes(&fixture.integrity_digest),
                )
                .unwrap_or_else(|error| panic!("{}: {error}", fixture.client_name));

            assert_eq!(keys.authentication_digest, fixture.authentication_digest);
            for (actual, expected) in [
                (keys.inbound, &fixture.inbound),
                (keys.outbound, &fixture.outbound),
            ] {
                assert_eq!(hex::encode(actual.key), expected.key);
                assert_eq!(hex::encode(actual.iv), expected.iv);
            }
        }
    }

    #[test]
    fn tampered_exchanges_are_rejected() {
        for fixture in ExchangeFixture::load_all() {
            let exchange = fixture.exchange();
            let client_key = hex::decode(&fixture.client_public_key).unwrap();
            let digest: [u8; INTEGRITY_DIGEST_BYTES] = bytes(&fixture.integrity_digest);
            let finish = |name: &str, key: &[u8], digest: &[u8; INTEGRITY_DIGEST_BYTES]| {
                exchange.finish(name, key, digest).err()
            };

            let mut wrong_digest = digest;
            wrong_digest[0] ^= 1;
            assert_eq!(
                finish(&fixture.client_name, &client_key, &wrong_digest),
                Some(KeyExchangeError::IntegrityMismatch)
            );
            assert_eq!(
                finish("Herobrine", &client_key, &digest),
                Some(KeyExchangeError::IntegrityMismatch)
            );
            assert_eq!(
                finish(&fixture.client_name, &client_key[1..], &digest),
                Some(KeyExchangeError::MalformedPublicKey)
            );

            // The all-zero point forces an all-zero shared secret.
            let mut small_order_key = X25519_DER_HEADER.to_vec();
            small_order_key.extend([0; X25519_KEY_BYTES]);
            assert_eq!(
                finish(&fixture.client_name, &small_order_key, &digest),
                Some(KeyExchangeError::SmallOrderPublicKey)
            );
        }
    }
}
