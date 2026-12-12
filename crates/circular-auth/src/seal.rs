//! Sealing stored GitHub tokens (D41, plan 03 §3.3): AES-256-GCM with a random nonce and the
//! owning object's id as associated data, so a ciphertext moved to another object won't open.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use circular_types::Sealed;

use crate::{AuthError, DataKey};

/// The id of the one data key v1 has; the prefix leaves room for rotation (gap-fill 4).
const KEY_ID: &str = "k1:";
const NONCE_LEN: usize = 12;

impl DataKey {
    /// Encrypts `plaintext` for the object `aad`.
    pub fn seal(&self, plaintext: &str, aad: &str) -> Result<Sealed, AuthError> {
        let cipher = Aes256Gcm::new((&self.0).into());
        let nonce_bytes: [u8; NONCE_LEN] = rand::random();
        let ct = cipher
            .encrypt(
                Nonce::from_slice(&nonce_bytes),
                Payload {
                    msg: plaintext.as_bytes(),
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|_| AuthError::Seal("encryption failed".into()))?;
        let mut out = nonce_bytes.to_vec();
        out.extend(ct);
        Ok(Sealed::new(format!(
            "{KEY_ID}{}",
            URL_SAFE_NO_PAD.encode(out)
        )))
    }

    /// Decrypts a value sealed for the object `aad`.
    pub fn open(&self, sealed: &Sealed, aad: &str) -> Result<String, AuthError> {
        let bad = |why: &str| AuthError::Seal(why.into());
        let body = sealed
            .as_str()
            .strip_prefix(KEY_ID)
            .ok_or_else(|| bad("unknown key id"))?;
        let raw = URL_SAFE_NO_PAD
            .decode(body)
            .map_err(|_| bad("not base64"))?;
        if raw.len() < NONCE_LEN {
            return Err(bad("too short"));
        }
        let (nonce, ct) = raw.split_at(NONCE_LEN);
        let cipher = Aes256Gcm::new((&self.0).into());
        let pt = cipher
            .decrypt(
                Nonce::from_slice(nonce),
                Payload {
                    msg: ct,
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|_| bad("tampered, or sealed with another key or for another object"))?;
        String::from_utf8(pt).map_err(|_| bad("not UTF-8"))
    }
}
