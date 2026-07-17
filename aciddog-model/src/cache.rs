//! Local content-addressed blob cache. Blobs land in
//! `<data>/blobs/sha256/<hex>` via a `.part` file with byte-offset resume,
//! are digest-verified before the atomic rename, and are single-flight per
//! digest so concurrent pulls of the same model never double-download.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use futures::StreamExt;
use sha2::Digest;
use tokio::io::AsyncWriteExt;

use crate::creds::RegistryAuth;
use crate::oci::{Reference, RegistryClient};

#[derive(Clone)]
pub struct BlobCache {
    dir: PathBuf,
    inflight: Arc<tokio::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
}

impl BlobCache {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            inflight: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
        }
    }

    /// Final path of a complete blob.
    pub fn path(&self, digest: &str) -> PathBuf {
        let hex = digest.trim_start_matches("sha256:");
        self.dir.join("sha256").join(hex)
    }

    fn part_path(&self, digest: &str) -> PathBuf {
        self.path(digest).with_extension("part")
    }

    /// Ensure a blob is complete in the cache, downloading (with resume)
    /// from the registry when needed. `progress` receives cumulative bytes
    /// present locally for this digest.
    pub async fn ensure(
        &self,
        client: &RegistryClient,
        reference: &Reference,
        digest: &str,
        size: u64,
        auth: Option<&RegistryAuth>,
        progress: &(dyn Fn(u64) + Send + Sync),
    ) -> Result<PathBuf> {
        let lock = {
            let mut map = self.inflight.lock().await;
            map.entry(digest.to_string())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                .clone()
        };
        let _guard = lock.lock().await;
        let final_path = self.path(digest);
        if final_path.exists() {
            progress(size);
            return Ok(final_path);
        }
        tokio::fs::create_dir_all(final_path.parent().unwrap()).await?;
        let part = self.part_path(digest);
        let mut offset = tokio::fs::metadata(&part)
            .await
            .map(|m| m.len())
            .unwrap_or(0);
        if offset > size {
            // Corrupt partial (larger than the manifest says) — start over.
            let _ = tokio::fs::remove_file(&part).await;
            offset = 0;
        }
        progress(offset);
        // Up to 3 attempts per blob; each resumes from the current offset
        // (a fresh 401 re-runs the token dance inside `client.blob`).
        let mut attempts = 0;
        while offset < size {
            attempts += 1;
            match self
                .download(client, reference, digest, &part, offset, auth, progress)
                .await
            {
                Ok(new_offset) => offset = new_offset,
                Err(error) if attempts < 3 => {
                    tracing::warn!(%digest, "blob download attempt {attempts} failed: {error:#}");
                    offset = tokio::fs::metadata(&part)
                        .await
                        .map(|m| m.len())
                        .unwrap_or(0);
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                }
                Err(error) => return Err(error),
            }
        }
        // Verify the digest before committing.
        let actual = file_sha256(&part).await?;
        let expected = digest.trim_start_matches("sha256:");
        if actual != expected {
            let _ = tokio::fs::remove_file(&part).await;
            bail!("blob {digest} failed verification (got sha256:{actual}); partial removed")
        }
        tokio::fs::rename(&part, &final_path).await?;
        progress(size);
        Ok(final_path)
    }

    #[allow(clippy::too_many_arguments)]
    async fn download(
        &self,
        client: &RegistryClient,
        reference: &Reference,
        digest: &str,
        part: &PathBuf,
        offset: u64,
        auth: Option<&RegistryAuth>,
        progress: &(dyn Fn(u64) + Send + Sync),
    ) -> Result<u64> {
        let response = match client.blob(reference, digest, offset, auth).await {
            Ok(r) => r,
            Err(error) if offset > 0 => {
                // No ranged support — restart the blob from scratch.
                tracing::info!(%digest, "restarting blob without range: {error:#}");
                let _ = tokio::fs::remove_file(part).await;
                client.blob(reference, digest, 0, auth).await?
            }
            Err(error) => return Err(error),
        };
        let resumed = response.status() == reqwest::StatusCode::PARTIAL_CONTENT;
        let mut file = tokio::fs::OpenOptions::new()
            .create(true)
            .append(resumed)
            .write(true)
            .truncate(!resumed)
            .open(part)
            .await?;
        let mut written = if resumed { offset } else { 0 };
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.context("blob stream interrupted")?;
            file.write_all(&chunk).await?;
            written += chunk.len() as u64;
            progress(written);
        }
        file.flush().await?;
        file.sync_all().await?;
        Ok(written)
    }

    /// Remove complete blobs not in `referenced`. Returns bytes freed.
    pub fn gc(&self, referenced: &std::collections::HashSet<String>) -> Result<u64> {
        let dir = self.dir.join("sha256");
        let mut freed = 0u64;
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return Ok(0);
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.ends_with(".part") {
                continue;
            }
            let digest = format!("sha256:{name}");
            if !referenced.contains(&digest) {
                if let Ok(meta) = entry.metadata() {
                    freed += meta.len();
                }
                let _ = std::fs::remove_file(entry.path());
            }
        }
        Ok(freed)
    }
}

pub async fn file_sha256(path: &PathBuf) -> Result<String> {
    use tokio::io::AsyncReadExt;
    let mut file = tokio::fs::File::open(path).await?;
    let mut hasher = sha2::Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(crate::token::hex_encode(&hasher.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_content_addressed() {
        let temp = tempfile::tempdir().unwrap();
        let cache = BlobCache::new(temp.path().to_path_buf());
        assert_eq!(
            cache.path("sha256:abc123"),
            temp.path().join("sha256/abc123")
        );
        assert_eq!(cache.path("abc123"), temp.path().join("sha256/abc123"));
    }

    #[tokio::test]
    async fn sha256_matches() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("blob");
        std::fs::write(&path, b"hello").unwrap();
        assert_eq!(
            file_sha256(&path).await.unwrap(),
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
    }

    #[test]
    fn gc_keeps_referenced() {
        let temp = tempfile::tempdir().unwrap();
        let cache = BlobCache::new(temp.path().to_path_buf());
        std::fs::create_dir_all(temp.path().join("sha256")).unwrap();
        std::fs::write(temp.path().join("sha256/aaa"), b"keep").unwrap();
        std::fs::write(temp.path().join("sha256/bbb"), b"drop!").unwrap();
        std::fs::write(temp.path().join("sha256/ccc.part"), b"partial").unwrap();
        let referenced: std::collections::HashSet<String> =
            ["sha256:aaa".to_string()].into_iter().collect();
        let freed = cache.gc(&referenced).unwrap();
        assert_eq!(freed, 5);
        assert!(temp.path().join("sha256/aaa").exists());
        assert!(!temp.path().join("sha256/bbb").exists());
        assert!(temp.path().join("sha256/ccc.part").exists());
    }
}
