use std::path::Path;
use std::sync::Mutex;

use anyhow::{Context, Result};
use fastembed::{EmbeddingModel, TextEmbedding, TextInitOptions};

#[cfg(test)]
pub const DIMENSIONS: usize = 384;

pub trait Embedder: Send + Sync {
    fn embed(&self, text: &str, query: bool) -> Result<Vec<f32>>;
}

pub struct LocalEmbedder(Mutex<TextEmbedding>);

impl LocalEmbedder {
    pub fn load(cache: &Path) -> Result<Self> {
        std::fs::create_dir_all(cache)?;
        let options = TextInitOptions::new(EmbeddingModel::AllMiniLML6V2)
            .with_cache_dir(cache.to_path_buf())
            .with_show_download_progress(false);
        Ok(Self(Mutex::new(
            TextEmbedding::try_new(options).context("load local embedding model")?,
        )))
    }
}

impl Embedder for LocalEmbedder {
    fn embed(&self, text: &str, query: bool) -> Result<Vec<f32>> {
        let prefix = if query { "query: " } else { "passage: " };
        let mut model = self.0.lock().unwrap();
        model
            .embed(vec![format!("{prefix}{text}")], None)?
            .pop()
            .context("embedding model returned no vector")
    }
}

#[cfg(test)]
pub struct TestEmbedder;
#[cfg(test)]
impl Embedder for TestEmbedder {
    fn embed(&self, text: &str, _query: bool) -> Result<Vec<f32>> {
        let mut out = vec![0.0; DIMENSIONS];
        for (i, byte) in text.bytes().enumerate() {
            out[i % DIMENSIONS] += byte as f32 / 255.0;
        }
        Ok(out)
    }
}
