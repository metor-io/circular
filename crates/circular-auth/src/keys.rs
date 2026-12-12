//! Key files: `session.key` (an Ed25519 private key, PKCS#8 PEM) and `data.key` (32 random
//! bytes for AES-256-GCM), both mode 0600. Written by [`init`], which `circular auth init` calls.
//! The file handling is metor-ci's `keys.rs`.

use std::fmt::Display;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use biscuit_auth::{Algorithm, KeyPair, PrivateKey, PublicKey};

use crate::AuthError;

/// The key that signs and verifies session biscuits (D73).
pub struct SessionKey(pub(crate) KeyPair);

impl std::fmt::Debug for SessionKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("SessionKey").field(&self.0.public()).finish()
    }
}

impl SessionKey {
    /// A fresh random key.
    pub fn generate() -> Self {
        Self(KeyPair::new())
    }

    /// Loads a private key file: PEM, biscuit's `ed25519-private/<hex>`, or bare hex.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, AuthError> {
        let path = path.as_ref();
        let s = read(path)?;
        let key = if s.starts_with("-----BEGIN") {
            PrivateKey::from_pem(&s)
        } else if s.contains('/') {
            s.parse()
        } else {
            PrivateKey::from_bytes_hex(&s, Algorithm::Ed25519)
        }
        .map_err(|e| key_err(path, e))?;
        Ok(Self(KeyPair::from(&key)))
    }

    pub fn public(&self) -> PublicKey {
        self.0.public()
    }

    fn to_pem(&self, path: &Path) -> Result<String, AuthError> {
        Ok(self
            .0
            .to_private_key_pem()
            .map_err(|e| key_err(path, e))?
            .to_string())
    }
}

/// The AES-256-GCM key that seals stored GitHub tokens (D41).
#[derive(Clone)]
pub struct DataKey(pub(crate) [u8; 32]);

impl std::fmt::Debug for DataKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DataKey(***)")
    }
}

impl DataKey {
    /// A fresh random key.
    pub fn generate() -> Self {
        Self(rand::random())
    }

    /// Loads a key file holding 32 bytes as base64 (what [`init`] writes) or raw.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, AuthError> {
        let path = path.as_ref();
        let raw = fs::read(path).map_err(|e| key_err(path, e))?;
        let bytes = match raw.len() {
            32 => raw,
            _ => STANDARD
                .decode(String::from_utf8_lossy(&raw).trim())
                .map_err(|e| key_err(path, e))?,
        };
        let key: [u8; 32] = bytes
            .try_into()
            .map_err(|_| key_err(path, "a data key is 32 bytes"))?;
        Ok(Self(key))
    }
}

/// Writes `dir/session.key` and `dir/data.key` (mode 0600), creating `dir` if needed, and
/// returns their paths. Fails with `key_exists` if either exists, unless `force`: replacing the
/// session key ends every session, and replacing the data key makes stored tokens unreadable.
pub fn init(dir: impl AsRef<Path>, force: bool) -> Result<(PathBuf, PathBuf), AuthError> {
    let dir = dir.as_ref();
    let session = dir.join("session.key");
    let data = dir.join("data.key");
    if !force && let Some(p) = [&session, &data].into_iter().find(|p| p.exists()) {
        return Err(AuthError::KeyExists(p.clone()));
    }
    fs::create_dir_all(dir).map_err(|e| key_err(dir, e))?;
    let pem = SessionKey::generate().to_pem(&session)?;
    write_secret(&session, pem.as_bytes(), force)?;
    let key = STANDARD.encode(DataKey::generate().0);
    if let Err(e) = write_secret(&data, format!("{key}\n").as_bytes(), force) {
        if !force {
            let _ = fs::remove_file(&session);
        }
        return Err(e);
    }
    Ok((session, data))
}

fn write_secret(path: &Path, data: &[u8], force: bool) -> Result<(), AuthError> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true);
    if force {
        opts.create(true).truncate(true);
    } else {
        opts.create_new(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(path).map_err(|e| {
        if !force && e.kind() == std::io::ErrorKind::AlreadyExists {
            AuthError::KeyExists(path.to_path_buf())
        } else {
            key_err(path, e)
        }
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|e| key_err(path, e))?;
    }
    file.write_all(data).map_err(|e| key_err(path, e))
}

fn key_err(path: &Path, e: impl Display) -> AuthError {
    AuthError::KeyFileInvalid {
        path: path.to_path_buf(),
        reason: e.to_string(),
    }
}

fn read(path: &Path) -> Result<String, AuthError> {
    fs::read_to_string(path)
        .map(|s| s.trim().to_owned())
        .map_err(|e| key_err(path, e))
}
