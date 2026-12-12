//! PKCE (RFC 7636, S256), used toward GitHub and between the server and its own clients
//! (plan 03 gap-fill 1), and random tokens for sign-in state and one-time codes.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};

/// A PKCE verifier and its S256 challenge.
#[derive(Clone, PartialEq, Eq)]
pub struct Pkce {
    pub verifier: String,
}

impl std::fmt::Debug for Pkce {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Pkce(***)")
    }
}

impl Default for Pkce {
    /// A fresh random verifier: 32 bytes, 43 characters of base64url.
    fn default() -> Self {
        Self {
            verifier: random_token(),
        }
    }
}

impl Pkce {
    /// The S256 challenge: `base64url(sha256(verifier))`.
    pub fn challenge(&self) -> String {
        Self::challenge_of(&self.verifier)
    }

    /// The S256 challenge of `verifier`.
    pub fn challenge_of(verifier: &str) -> String {
        URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
    }

    /// Whether `verifier` produced `challenge`.
    pub fn verify(verifier: &str, challenge: &str) -> bool {
        // Both sides are public once the exchange happens; equality time doesn't leak anything
        // an attacker could use before then.
        Self::challenge_of(verifier) == challenge
    }
}

/// 32 random bytes as base64url, for sign-in state and one-time codes.
pub fn random_token() -> String {
    let bytes: [u8; 32] = rand::random();
    URL_SAFE_NO_PAD.encode(bytes)
}
