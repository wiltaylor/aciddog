use std::path::Path;

use anyhow::{Context, Result, bail};
use base64::Engine;
use chacha20poly1305::{
    XChaCha20Poly1305, XNonce,
    aead::{Aead, KeyInit},
};
use rand::RngCore;
use sha2::{Digest, Sha256};

#[derive(Clone)]
pub struct MasterKey([u8; 32]);

impl MasterKey {
    #[cfg(test)]
    pub(crate) fn test_key() -> Self {
        Self([7; 32])
    }
    pub fn from_env() -> Result<Option<Self>> {
        let raw = if let Some(path) = std::env::var_os("ACIDDOG_REMOTE_MASTER_KEY_FILE") {
            Some(
                std::fs::read(Path::new(&path))
                    .with_context(|| format!("read master key {}", Path::new(&path).display()))?,
            )
        } else if let Ok(value) = std::env::var("ACIDDOG_REMOTE_MASTER_KEY") {
            // Compose files pass `${VAR:-}` through as an empty string —
            // treat that the same as unset (keyless/locked mode), not as a
            // zero-byte key.
            if value.trim().is_empty() {
                None
            } else {
                Some(
                    base64::engine::general_purpose::STANDARD
                        .decode(value.trim())
                        .context("decode ACIDDOG_REMOTE_MASTER_KEY")?,
                )
            }
        } else {
            None
        };
        let Some(raw) = raw else { return Ok(None) };
        let raw = if raw.len() == 32 {
            raw
        } else {
            let text = String::from_utf8_lossy(&raw);
            base64::engine::general_purpose::STANDARD
                .decode(text.trim())
                .context("master key file must contain 32 raw bytes or base64")?
        };
        if raw.len() != 32 {
            bail!("remote-control master key must be exactly 32 bytes")
        }
        let mut key = [0; 32];
        key.copy_from_slice(&raw);
        Ok(Some(Self(key)))
    }
    pub fn encrypt(&self, plain: &[u8]) -> Result<Vec<u8>> {
        let cipher = XChaCha20Poly1305::new((&self.0).into());
        let mut nonce = [0u8; 24];
        rand::rng().fill_bytes(&mut nonce);
        let mut out = nonce.to_vec();
        out.extend(
            cipher
                .encrypt(XNonce::from_slice(&nonce), plain)
                .map_err(|_| anyhow::anyhow!("secret encryption failed"))?,
        );
        Ok(out)
    }
    pub fn decrypt(&self, encrypted: &[u8]) -> Result<Vec<u8>> {
        if encrypted.len() < 25 {
            bail!("invalid encrypted secret")
        }
        XChaCha20Poly1305::new((&self.0).into())
            .decrypt(XNonce::from_slice(&encrypted[..24]), &encrypted[24..])
            .map_err(|_| anyhow::anyhow!("secret decryption failed"))
    }
}

pub fn random_token() -> String {
    let mut b = [0u8; 32];
    rand::rng().fill_bytes(&mut b);
    hex::encode(b)
}
pub fn token_hash(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}
pub fn fingerprint(key: &[u8]) -> String {
    format!(
        "SHA256:{}",
        base64::engine::general_purpose::STANDARD_NO_PAD.encode(Sha256::digest(key))
    )
}

#[cfg(unix)]
pub fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)?;
    Ok(())
}

#[cfg(windows)]
pub fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    std::fs::write(path, bytes)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encrypted_secrets_are_randomized_and_authenticated() {
        let key = MasterKey::test_key();
        let first = key.encrypt(b"secret").unwrap();
        let second = key.encrypt(b"secret").unwrap();
        assert_ne!(first, second);
        assert_eq!(key.decrypt(&first).unwrap(), b"secret");
        let mut changed = first;
        *changed.last_mut().unwrap() ^= 1;
        assert!(key.decrypt(&changed).is_err());
    }
}
