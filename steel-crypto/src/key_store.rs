//! This module contains the `KeyStore` struct, which is used to store the server's encryption keys.
use rsa::{Pkcs1v15Encrypt, PrivateKey, PublicKey};

/// Returned when decryption fails. Carries no reason so callers can't leak one to clients.
#[derive(Debug, thiserror::Error)]
#[error("decryption failed")]
pub struct DecryptError;

/// A struct that stores the server's encryption keys.
pub struct KeyStore {
    /// The server's private key.
    private_key: PrivateKey,
    /// The server's public key in DER format.
    pub public_key_der: Vec<u8>,
}

impl KeyStore {
    /// Creates a new `KeyStore`.
    #[must_use]
    pub fn create() -> Self {
        log::debug!("Creating encryption keys...");
        let private_key = Self::generate_private_key();

        let public_key = PublicKey::from(&private_key);
        let public_key_der =
            crate::public_key_to_bytes(&public_key).expect("Failed to encode public key");

        Self {
            private_key,
            public_key_der,
        }
    }

    /// Decrypts a PKCS#1 v1.5 ciphertext with implicit rejection.
    ///
    /// Invalid padding can produce synthetic plaintext. The calling protocol
    /// must authenticate the result. Errors carry no failure details.
    pub fn decrypt(&self, ciphertext: &[u8]) -> Result<Vec<u8>, DecryptError> {
        self.private_key
            .decrypt(Pkcs1v15Encrypt, ciphertext)
            .map_err(|_| DecryptError)
    }

    fn generate_private_key() -> PrivateKey {
        // Found out that OsRng is faster than rand::thread_rng here
        let mut rng = rand::rng();

        PrivateKey::new(&mut rng, 1024).expect("Failed to generate a key")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decrypt_reports_no_reason_for_failure() {
        let ks = KeyStore::create();
        let public_key = PublicKey::from(&ks.private_key);
        let secret = b"0123456789abcdef";

        let ciphertext = public_key
            .encrypt(&mut rand::rng(), Pkcs1v15Encrypt, secret)
            .unwrap();
        assert_eq!(ks.decrypt(&ciphertext).unwrap(), secret);

        assert!(ks.decrypt(&[]).is_err());
        // Implicit rejection provides deterministic synthetic plaintext for invalid padding.
        let synthetic = ks.decrypt(&[0; 128]).unwrap();
        assert_eq!(ks.decrypt(&[0; 128]).unwrap(), synthetic);
        assert_ne!(synthetic, secret);
    }

    #[test]
    fn public_key_der_round_trips() {
        let ks = KeyStore::create();
        let decoded = crate::public_key_from_bytes(&ks.public_key_der).unwrap();
        assert_eq!(decoded, PublicKey::from(&ks.private_key));
    }
}
