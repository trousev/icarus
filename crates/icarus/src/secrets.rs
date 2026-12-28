//! The installation master key: `data/.secrets`, generated on the first run.
//!
//! Every stored key is sealed with it before it reaches the database. The file is never
//! regenerated over an existing installation: a new master key would silently make all stored
//! keys unreadable, so a missing or broken file stops the service instead of guessing.
//!
//! Losing the file means losing the keys. Back it up together with the database.

use std::{io::Write, os::unix::fs::OpenOptionsExt, path::Path};

use anyhow::{Context, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use chacha20poly1305::{
    Key, KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, Payload},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Ciphertext layout: this byte, a 24-byte nonce, the sealed key.
const VERSION: u8 = 1;
const NONCE: usize = 24;
const KEY: usize = 32;
const FILE: &str = ".secrets";

/// The file on disk. A new field or a new cipher bumps `version`.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct File {
    version: u32,
    master_key: String,
    created_at: DateTime<Utc>,
}

/// The master key. It never leaves the process and has no `Debug`, so it cannot be logged.
pub struct Secrets {
    key: [u8; KEY],
}

impl Secrets {
    /// The file in `dir`, generated when it is missing.
    pub fn load_or_create(dir: &Path) -> anyhow::Result<Self> {
        let path = dir.join(FILE);
        if path.exists() {
            return Self::load(&path);
        }
        Self::create(dir, &path)
    }

    fn load(path: &Path) -> anyhow::Result<Self> {
        let raw =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let file: File =
            serde_json::from_str(&raw).with_context(|| format!("parsing {}", path.display()))?;
        if file.version != u32::from(VERSION) {
            bail!(
                "{}: unsupported version {}, this service reads {}",
                path.display(),
                file.version,
                VERSION
            );
        }
        let key = STANDARD
            .decode(&file.master_key)
            .with_context(|| format!("{}: master key is not base64", path.display()))?;
        let key = key
            .try_into()
            .map_err(|_| anyhow::anyhow!("{}: master key must be {KEY} bytes", path.display()))?;
        Ok(Self { key })
    }

    fn create(dir: &Path, path: &Path) -> anyhow::Result<Self> {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let mut key = [0u8; KEY];
        getrandom::fill(&mut key).map_err(|error| anyhow::anyhow!("randomness: {error}"))?;
        let file = File {
            version: u32::from(VERSION),
            master_key: STANDARD.encode(key),
            created_at: Utc::now(),
        };
        let json = serde_json::to_vec_pretty(&file)?;
        // `create_new`: two processes starting at once must not overwrite each other's key.
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true).mode(0o600);
        match options.open(path) {
            Ok(mut file) => {
                file.write_all(&json)?;
                file.sync_all()?;
                tracing::info!(
                    path = %path.display(),
                    "generated the installation master key: back it up with the database"
                );
                Ok(Self { key })
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Self::load(path),
            Err(error) => Err(error).with_context(|| format!("creating {}", path.display())),
        }
    }

    /// Seal a key for one door. The door is authenticated: a ciphertext moved to another
    /// feature or object does not open.
    pub fn seal(&self, door: &str, plaintext: &str) -> Vec<u8> {
        let cipher = XChaCha20Poly1305::new(Key::from_slice(&self.key));
        let mut nonce = [0u8; NONCE];
        getrandom::fill(&mut nonce).expect("OS randomness");
        let sealed = cipher
            .encrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: plaintext.as_bytes(),
                    aad: door.as_bytes(),
                },
            )
            .expect("a key is far below the AEAD size limit");
        let mut blob = Vec::with_capacity(1 + NONCE + sealed.len());
        blob.push(VERSION);
        blob.extend_from_slice(&nonce);
        blob.extend_from_slice(&sealed);
        blob
    }

    /// The plaintext, or `None` when the blob is not ours: another version, another door,
    /// a tampered ciphertext or a master key from another installation.
    pub fn open(&self, door: &str, blob: &[u8]) -> Option<String> {
        if blob.len() < 1 + NONCE || blob[0] != VERSION {
            return None;
        }
        let cipher = XChaCha20Poly1305::new(Key::from_slice(&self.key));
        let plain = cipher
            .decrypt(
                XNonce::from_slice(&blob[1..1 + NONCE]),
                Payload {
                    msg: &blob[1 + NONCE..],
                    aad: door.as_bytes(),
                },
            )
            .ok()?;
        String::from_utf8(plain).ok()
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::*;

    /// A directory of its own, removed with the test.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("icarus-secrets-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_master_key_survives_a_reload() {
        let dir = TempDir::new();
        let first = Secrets::load_or_create(dir.path()).unwrap();
        let blob = first.seal("ai_provider:openai", "sk-live-1234");

        let second = Secrets::load_or_create(dir.path()).unwrap();
        assert_eq!(
            second.open("ai_provider:openai", &blob).as_deref(),
            Some("sk-live-1234")
        );
    }

    #[test]
    fn the_file_is_not_readable_by_others() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new();
        Secrets::load_or_create(dir.path()).unwrap();
        let mode = std::fs::metadata(dir.path().join(FILE))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn another_door_does_not_open() {
        let secrets = Secrets::load_or_create(TempDir::new().path()).unwrap();
        let blob = secrets.seal("ai_provider:openai", "sk-live-1234");
        assert_eq!(secrets.open("ai_provider:anthropic", &blob), None);
        assert_eq!(secrets.open("search:openai", &blob), None);
    }

    #[test]
    fn a_tampered_blob_does_not_open() {
        let secrets = Secrets::load_or_create(TempDir::new().path()).unwrap();
        let mut blob = secrets.seal("ai_provider:openai", "sk-live-1234");
        let last = blob.len() - 1;
        blob[last] ^= 0xff;
        assert_eq!(secrets.open("ai_provider:openai", &blob), None);
    }

    #[test]
    fn a_broken_file_stops_the_service() {
        let dir = TempDir::new();
        std::fs::write(
            dir.path().join(FILE),
            "{\"version\": 1, \"masterKey\": \"not-base64!\"}",
        )
        .unwrap();
        assert!(Secrets::load_or_create(dir.path()).is_err());
    }
}
