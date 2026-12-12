//! Sign-in state (plan 03 §5): sessions and stored GitHub user tokens. Both are private kinds,
//! so their events never carry a payload (plan 01 §3.1).

use core::fmt;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::{SessionId, UserId, UserTokenId};
use crate::object::spec;

/// A sign-in session. Its biscuit names it; the session is live while this object exists and
/// `expires_at` is ahead (D77).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Session {
    pub user: UserId,
    /// The login at sign-in, for display in the sessions list.
    pub login: String,
    pub client: ClientKind,
    pub signed_in_at: DateTime<Utc>,
    /// Written at most hourly, so it lags real use by up to an hour.
    pub last_seen_at: DateTime<Utc>,
    /// `last_seen_at` plus the configured lifetime: each use slides it.
    pub expires_at: DateTime<Utc>,
}
spec!(Session, Session, SessionId, unscoped);

/// What kind of client a session signed in from, judged by where sign-in returned to.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ClientKind {
    /// The web GUI: sign-in returned to a path on the server.
    Web,
    /// The native app or the CLI: sign-in returned to a loopback address (D42).
    Native,
}

/// A user's GitHub user-to-server token, sealed with the server's data key (D41). One per user.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct UserToken {
    pub user: UserId,
    pub access: Sealed,
    /// `None` for an App that issues tokens that never expire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_expires_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh: Option<Sealed>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_expires_at: Option<DateTime<Utc>>,
}
spec!(UserToken, UserToken, UserTokenId, unscoped);

/// A ciphertext from `circular-auth`'s data key: `k1:` and URL-safe base64. Opaque here, so the
/// wasm build never needs the cipher. `Debug` redacts it.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(transparent)]
pub struct Sealed(String);

impl Sealed {
    /// Wraps a sealed string as `circular-auth` produced it.
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Sealed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Sealed(***)")
    }
}
