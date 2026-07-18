//! Pure-Rust OCI distribution client: reference parsing, the
//! WWW-Authenticate Bearer token dance, manifest resolution (image manifest,
//! docker v2, and index/manifest-list selection) and ranged blob streaming.
//! Model weights are plain OCI artifacts (ORAS- or ollama-style): each layer
//! is one file, named by its `org.opencontainers.image.title` annotation.

use anyhow::{Context, Result, bail};
use reqwest::StatusCode;
use serde_json::Value;

use crate::creds::RegistryAuth;
use crate::model::{ModelFile, ResolvedModel};

const MANIFEST_ACCEPT: &str = "application/vnd.oci.image.manifest.v1+json, \
     application/vnd.oci.image.index.v1+json, \
     application/vnd.docker.distribution.manifest.v2+json, \
     application/vnd.docker.distribution.manifest.list.v2+json, \
     application/vnd.oci.artifact.manifest.v1+json";
const MAX_MANIFEST_BYTES: usize = 4 * 1024 * 1024;
const MAX_LAYERS: usize = 64;
const TITLE_ANNOTATION: &str = "org.opencontainers.image.title";
/// Image-config label carrying a runner's self-describing manifest (JSON).
const RUNNER_LABEL: &str = "dev.aciddog.runner";
const MAX_CONFIG_BLOB_BYTES: usize = 1024 * 1024;

/// A parsed OCI reference: `host[/...]/repo[:tag|@sha256:...]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reference {
    pub host: String,
    pub repository: String,
    /// Tag or digest ("latest" when omitted).
    pub selector: String,
    pub is_digest: bool,
    /// Plain-HTTP registry. `parse` sets it for loopback hosts; callers
    /// override it from the registered-registries store.
    pub insecure: bool,
}

impl Reference {
    pub fn parse(reference: &str) -> Result<Reference> {
        let reference = reference.trim();
        if reference.is_empty() {
            bail!("empty OCI reference")
        }
        // Split off a digest first (an @ always introduces one).
        let (name, selector, is_digest) = if let Some((name, digest)) = reference.split_once('@') {
            if !digest.starts_with("sha256:") {
                bail!("unsupported digest algorithm in {reference:?}")
            }
            (name, digest.to_string(), true)
        } else {
            // A ':' after the last '/' is a tag; earlier ones are ports.
            let slash = reference.rfind('/').map(|i| i + 1).unwrap_or(0);
            match reference[slash..].split_once(':') {
                Some((repo_tail, tag)) => (
                    &reference[..slash + repo_tail.len()],
                    tag.to_string(),
                    false,
                ),
                None => (reference, "latest".to_string(), false),
            }
        };
        // First path component is a registry host iff it looks like one.
        let (host, repository) = match name.split_once('/') {
            Some((first, rest))
                if first.contains('.') || first.contains(':') || first == "localhost" =>
            {
                (first.to_string(), rest.to_string())
            }
            _ => ("registry-1.docker.io".to_string(), {
                // Docker Hub bare names live under library/.
                if name.contains('/') {
                    name.to_string()
                } else {
                    format!("library/{name}")
                }
            }),
        };
        if repository.is_empty() {
            bail!("OCI reference {reference:?} has no repository")
        }
        // Loopback registries commonly run without TLS.
        let insecure = host.starts_with("localhost")
            || host.starts_with("127.0.0.1")
            || host.starts_with("[::1]");
        Ok(Reference {
            host,
            repository,
            selector,
            is_digest,
            insecure,
        })
    }

    pub fn base(&self) -> String {
        let scheme = if self.insecure { "http" } else { "https" };
        format!("{scheme}://{}", self.host)
    }

    pub fn manifest_url(&self) -> String {
        format!(
            "{}/v2/{}/manifests/{}",
            self.base(),
            self.repository,
            self.selector
        )
    }

    pub fn manifest_url_for(&self, digest: &str) -> String {
        format!("{}/v2/{}/manifests/{digest}", self.base(), self.repository)
    }

    pub fn blob_url(&self, digest: &str) -> String {
        format!("{}/v2/{}/blobs/{digest}", self.base(), self.repository)
    }

    /// Blob URL prefix for target-side fetches: `<base>/v2/<repo>/blobs`.
    pub fn blob_url_base(&self) -> String {
        format!("{}/v2/{}/blobs", self.base(), self.repository)
    }
}

pub struct RegistryClient {
    http: reqwest::Client,
}

impl RegistryClient {
    pub fn new() -> Result<Self> {
        Ok(Self {
            http: reqwest::Client::builder()
                .user_agent(concat!("aciddog-model/", env!("CARGO_PKG_VERSION")))
                .build()?,
        })
    }

    /// GET with the registry auth dance: on 401, parse WWW-Authenticate,
    /// fetch a Bearer token from the realm (with Basic credentials when
    /// configured) and retry once.
    pub(crate) async fn get(
        &self,
        url: &str,
        accept: Option<&str>,
        range_offset: u64,
        auth: Option<&RegistryAuth>,
    ) -> Result<reqwest::Response> {
        let build = |token: Option<&str>| {
            let mut req = self.http.get(url);
            if let Some(accept) = accept {
                req = req.header("Accept", accept);
            }
            if range_offset > 0 {
                req = req.header("Range", format!("bytes={range_offset}-"));
            }
            if let Some(token) = token {
                req = req.bearer_auth(token);
            } else if let Some(auth) = auth {
                // Registries without a token service take Basic directly.
                req = req.basic_auth(&auth.username, Some(&auth.password));
            }
            req
        };
        let response = build(None).send().await?;
        if response.status() != StatusCode::UNAUTHORIZED {
            return Ok(response);
        }
        let challenge = response
            .headers()
            .get("www-authenticate")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
            .context("registry returned 401 without a WWW-Authenticate challenge")?;
        // Basic-only registries (htpasswd registry:2) have no token service:
        // the first request already carried Basic when a credential is
        // assigned, so a Basic challenge here means missing or bad creds.
        if is_basic_challenge(&challenge) {
            if auth.is_some() {
                bail!("registry rejected the assigned credentials (Basic auth)")
            }
            bail!(
                "registry requires credentials (Basic auth): save a registry credential and assign it to this host"
            )
        }
        let token = self.fetch_token(&challenge, auth, None).await?;
        Ok(build(Some(&token)).send().await?)
    }

    /// An `Authorization` header value a target can use to fetch this
    /// reference's blobs directly from the registry. Anonymous registries
    /// need none; token-service registries get a short-lived pull-scoped
    /// Bearer token (the stored credential never leaves the daemon); plain
    /// Basic registries (no token service, e.g. htpasswd `registry:2`) fall
    /// back to Basic — the only case where the credential itself is sent.
    pub async fn blob_auth_header(
        &self,
        reference: &Reference,
        auth: Option<&RegistryAuth>,
    ) -> Result<Option<String>> {
        let scope = format!("repository:{}:pull", reference.repository);
        self.auth_header_for(reference, auth, &scope).await
    }

    /// An `Authorization` header value scoped to `scope` (e.g.
    /// `repository:<repo>:pull,push` for artifact pushes). Same dance as
    /// `blob_auth_header`, which is the pull-scoped thin wrapper.
    pub async fn auth_header_for(
        &self,
        reference: &Reference,
        auth: Option<&RegistryAuth>,
        scope: &str,
    ) -> Result<Option<String>> {
        let ping = format!("{}/v2/", reference.base());
        let response = self
            .http
            .get(&ping)
            .send()
            .await
            .with_context(|| format!("registry ping failed for {}", reference.host))?;
        if response.status() != StatusCode::UNAUTHORIZED {
            return Ok(None);
        }
        let Some(challenge) = response
            .headers()
            .get("www-authenticate")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
        else {
            return Ok(None);
        };
        if is_basic_challenge(&challenge) {
            let auth = auth.with_context(|| {
                format!(
                    "registry {} requires Basic credentials; assign one with regcred",
                    reference.host
                )
            })?;
            return Ok(Some(format!("Basic {}", basic_credentials(auth))));
        }
        let token = self.fetch_token(&challenge, auth, Some(scope)).await?;
        Ok(Some(format!("Bearer {token}")))
    }

    /// List a registry's repositories via the paginated `/v2/_catalog`
    /// endpoint (pages of 1000, capped at 5000 total).
    pub async fn catalog(
        &self,
        host: &str,
        insecure: bool,
        auth: Option<&RegistryAuth>,
    ) -> Result<Vec<String>> {
        const PAGE: usize = 1000;
        const CAP: usize = 5000;
        let scheme = if insecure { "http" } else { "https" };
        let mut repos: Vec<String> = Vec::new();
        let mut last: Option<String> = None;
        loop {
            let mut url = format!("{scheme}://{host}/v2/_catalog?n={PAGE}");
            if let Some(last) = &last {
                url.push_str(&format!("&last={last}"));
            }
            let response = self.get(&url, None, 0, auth).await?;
            if !response.status().is_success() {
                bail!("catalog fetch failed ({}) for {host}", response.status())
            }
            let body: Value = response.json().await?;
            let page: Vec<String> = body["repositories"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            let full_page = page.len() >= PAGE;
            last = page.last().cloned();
            repos.extend(page);
            if !full_page || repos.len() >= CAP || last.is_none() {
                break;
            }
        }
        repos.truncate(CAP);
        Ok(repos)
    }

    /// List a repository's tags via `/v2/<repo>/tags/list`.
    pub async fn tags(
        &self,
        host: &str,
        insecure: bool,
        repository: &str,
        auth: Option<&RegistryAuth>,
    ) -> Result<Vec<String>> {
        let scheme = if insecure { "http" } else { "https" };
        let url = format!("{scheme}://{host}/v2/{repository}/tags/list?n=1000");
        let response = self.get(&url, None, 0, auth).await?;
        if !response.status().is_success() {
            bail!(
                "tags fetch failed ({}) for {host}/{repository}",
                response.status()
            )
        }
        let body: Value = response.json().await?;
        Ok(body["tags"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default())
    }

    async fn fetch_token(
        &self,
        challenge: &str,
        auth: Option<&RegistryAuth>,
        fallback_scope: Option<&str>,
    ) -> Result<String> {
        let params = parse_challenge(challenge);
        let realm = params
            .get("realm")
            .with_context(|| format!("unsupported auth challenge {challenge:?}"))?;
        let mut req = self.http.get(realm);
        let mut query: Vec<(&str, &str)> = Vec::new();
        if let Some(service) = params.get("service") {
            query.push(("service", service));
        }
        // Ping challenges (`GET /v2/`) carry no scope — use the caller's.
        if let Some(scope) = params.get("scope").map(String::as_str).or(fallback_scope) {
            query.push(("scope", scope));
        }
        req = req.query(&query);
        if let Some(auth) = auth {
            req = req.basic_auth(&auth.username, Some(&auth.password));
        }
        let response = req.send().await?;
        if !response.status().is_success() {
            bail!(
                "registry token endpoint refused ({}): check registry credentials",
                response.status()
            )
        }
        let body: Value = response.json().await?;
        body["token"]
            .as_str()
            .or_else(|| body["access_token"].as_str())
            .map(str::to_owned)
            .context("registry token endpoint returned no token")
    }

    /// Resolve a reference to its file layers, following one level of
    /// index/manifest-list indirection.
    pub async fn resolve(
        &self,
        reference: &Reference,
        auth: Option<&RegistryAuth>,
    ) -> Result<ResolvedModel> {
        let (mut manifest, mut digest) = self
            .fetch_manifest(&reference.manifest_url(), reference, auth)
            .await?;
        if let Some(entry) = index_entry(&manifest) {
            let child = entry.context("index manifest has no entries")?;
            let (m, d) = self
                .fetch_manifest(&reference.manifest_url_for(&child), reference, auth)
                .await?;
            manifest = m;
            digest = d;
        }
        let layers = manifest["layers"]
            .as_array()
            .or_else(|| manifest["blobs"].as_array())
            .context("manifest has no layers")?;
        if layers.len() > MAX_LAYERS {
            bail!("manifest has {} layers (limit {MAX_LAYERS})", layers.len())
        }
        let mut files = Vec::new();
        let mut total_bytes = 0u64;
        for layer in layers {
            let layer_digest = layer["digest"]
                .as_str()
                .context("layer without digest")?
                .to_string();
            if !layer_digest.starts_with("sha256:") {
                bail!("unsupported layer digest {layer_digest:?}")
            }
            let size = layer["size"].as_u64().context("layer without size")?;
            let media_type = layer["mediaType"].as_str().unwrap_or_default().to_string();
            let title = layer["annotations"][TITLE_ANNOTATION].as_str();
            let filename = layer_filename(title, &media_type, &layer_digest);
            total_bytes += size;
            files.push(ModelFile {
                digest: layer_digest,
                size,
                filename,
                media_type,
            });
        }
        if files.is_empty() {
            bail!("manifest {digest} has no file layers")
        }
        dedupe_filenames(&mut files);
        Ok(ResolvedModel {
            reference: format!(
                "{}/{}{}{}",
                reference.host,
                reference.repository,
                if reference.is_digest { "@" } else { ":" },
                reference.selector
            ),
            manifest_digest: digest,
            files,
            total_bytes,
        })
    }

    async fn fetch_manifest(
        &self,
        url: &str,
        _reference: &Reference,
        auth: Option<&RegistryAuth>,
    ) -> Result<(Value, String)> {
        let response = self.get(url, Some(MANIFEST_ACCEPT), 0, auth).await?;
        if !response.status().is_success() {
            bail!("manifest fetch failed ({}) for {url}", response.status())
        }
        let header_digest = response
            .headers()
            .get("docker-content-digest")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let body = response.bytes().await?;
        if body.len() > MAX_MANIFEST_BYTES {
            bail!("manifest exceeds {MAX_MANIFEST_BYTES} bytes")
        }
        let digest = header_digest.unwrap_or_else(|| {
            use sha2::Digest;
            format!(
                "sha256:{}",
                crate::token::hex_encode(&sha2::Sha256::digest(&body))
            )
        });
        Ok((serde_json::from_slice(&body)?, digest))
    }

    /// Read a runner image's `dev.aciddog.runner` label: resolve the manifest
    /// (following one level of index indirection like `resolve`), fetch the
    /// image config blob (size-capped) and pull the label out of its Labels.
    /// `Ok(None)` when the image carries no such label.
    pub async fn runner_manifest(
        &self,
        reference: &Reference,
        auth: Option<&RegistryAuth>,
    ) -> Result<Option<Value>> {
        let (mut manifest, _) = self
            .fetch_manifest(&reference.manifest_url(), reference, auth)
            .await?;
        if let Some(entry) = index_entry(&manifest) {
            let child = entry.context("index manifest has no entries")?;
            let (m, _) = self
                .fetch_manifest(&reference.manifest_url_for(&child), reference, auth)
                .await?;
            manifest = m;
        }
        let Some(config_digest) = manifest["config"]["digest"].as_str() else {
            // ORAS-style artifacts and bare manifests have no image config.
            return Ok(None);
        };
        if let Some(size) = manifest["config"]["size"].as_u64()
            && size > MAX_CONFIG_BLOB_BYTES as u64
        {
            bail!("image config blob exceeds {MAX_CONFIG_BLOB_BYTES} bytes")
        }
        let response = self.blob(reference, config_digest, 0, auth).await?;
        let body = response.bytes().await?;
        if body.len() > MAX_CONFIG_BLOB_BYTES {
            bail!("image config blob exceeds {MAX_CONFIG_BLOB_BYTES} bytes")
        }
        let config: Value = serde_json::from_slice(&body)
            .with_context(|| format!("image config {config_digest} is not JSON"))?;
        let Some(label) = labels_from_config(&config) else {
            return Ok(None);
        };
        let parsed: Value = serde_json::from_str(label)
            .with_context(|| format!("{RUNNER_LABEL} label is not valid JSON"))?;
        Ok(Some(parsed))
    }

    /// Stream a blob from `offset`. Returns the response; the caller consumes
    /// `bytes_stream()`.
    pub async fn blob(
        &self,
        reference: &Reference,
        digest: &str,
        offset: u64,
        auth: Option<&RegistryAuth>,
    ) -> Result<reqwest::Response> {
        let response = self
            .get(&reference.blob_url(digest), None, offset, auth)
            .await?;
        let status = response.status();
        if offset > 0 && status == StatusCode::OK {
            // Registry ignored the Range; caller must restart from zero.
            bail!("registry does not support ranged blob fetch")
        }
        if !status.is_success() {
            bail!("blob fetch failed ({status}) for {digest}")
        }
        Ok(response)
    }
}

/// The `dev.aciddog.runner` label value from an image config: docker-style
/// configs nest labels under `.config.Labels`, some tools emit top-level
/// `.Labels`.
fn labels_from_config(config: &Value) -> Option<&str> {
    config["config"]["Labels"][RUNNER_LABEL]
        .as_str()
        .or_else(|| config["Labels"][RUNNER_LABEL].as_str())
}

/// If `manifest` is an index/manifest-list, pick the child digest:
/// exact linux match is pointless for weights, so prefer `unknown/unknown`
/// (the ORAS artifact convention), then any linux entry, then the first.
fn index_entry(manifest: &Value) -> Option<Result<String>> {
    let media_type = manifest["mediaType"].as_str().unwrap_or_default();
    let is_index = media_type.contains("image.index") || media_type.contains("manifest.list")
        // Some registries omit mediaType; an entry list without layers is an index.
        || (manifest.get("manifests").is_some() && manifest.get("layers").is_none());
    if !is_index {
        return None;
    }
    let entries = manifest["manifests"].as_array()?;
    let digest_of = |v: &Value| v["digest"].as_str().map(str::to_owned);
    let by_platform = |os: &str| {
        entries
            .iter()
            .find(|e| e["platform"]["os"].as_str() == Some(os))
            .and_then(digest_of)
    };
    let chosen = by_platform("unknown")
        .or_else(|| by_platform("linux"))
        .or_else(|| entries.first().and_then(digest_of));
    Some(chosen.context("index manifest entries have no digests"))
}

/// Filename for a layer: sanitized title annotation → ollama media-type
/// mapping → digest-derived fallback.
fn layer_filename(title: Option<&str>, media_type: &str, digest: &str) -> String {
    if let Some(title) = title
        && let Some(safe) = sanitize_filename(title)
    {
        return safe;
    }
    if let Some(kind) = media_type.strip_prefix("application/vnd.ollama.image.") {
        return match kind {
            "model" => "model.gguf".into(),
            "params" => "params.json".into(),
            "template" => "template".into(),
            "system" => "system".into(),
            "license" => "license".into(),
            "adapter" => "adapter.gguf".into(),
            "projector" => "projector.gguf".into(),
            other => format!("{other}.blob"),
        };
    }
    format!("{}.blob", digest.trim_start_matches("sha256:"))
}

/// A hostile registry must not escape the model dir: relative paths only,
/// no `..` segments, no control characters, bounded length.
fn sanitize_filename(title: &str) -> Option<String> {
    if title.is_empty()
        || title.len() > 512
        || title.starts_with('/')
        || title.contains('\\')
        || title.contains('\0')
        || title.chars().any(|c| c.is_control())
    {
        return None;
    }
    let segments: Vec<&str> = title.split('/').collect();
    if segments
        .iter()
        .any(|s| s.is_empty() || *s == "." || *s == ".." || s.len() > 255)
    {
        return None;
    }
    Some(title.to_string())
}

fn dedupe_filenames(files: &mut [ModelFile]) {
    let mut seen = std::collections::HashSet::new();
    for file in files.iter_mut() {
        if !seen.insert(file.filename.clone()) {
            let suffix = file.digest.trim_start_matches("sha256:");
            file.filename = format!("{}-{}", &suffix[..12.min(suffix.len())], file.filename);
            seen.insert(file.filename.clone());
        }
    }
}

/// A WWW-Authenticate challenge advertising HTTP Basic (no token service).
fn is_basic_challenge(challenge: &str) -> bool {
    challenge
        .trim_start()
        .to_ascii_lowercase()
        .starts_with("basic")
}

/// `user:pass` base64 for a Basic Authorization header.
fn basic_credentials(auth: &RegistryAuth) -> String {
    use base64::prelude::*;
    BASE64_STANDARD.encode(format!("{}:{}", auth.username, auth.password))
}

/// Parse `Bearer realm="https://...",service="...",scope="..."`.
fn parse_challenge(header: &str) -> std::collections::HashMap<String, String> {
    let mut out = std::collections::HashMap::new();
    let rest = header
        .strip_prefix("Bearer ")
        .or_else(|| header.strip_prefix("bearer "))
        .unwrap_or(header);
    for part in split_challenge(rest) {
        if let Some((key, value)) = part.split_once('=') {
            out.insert(
                key.trim().to_lowercase(),
                value.trim().trim_matches('"').to_string(),
            );
        }
    }
    out
}

/// Split on commas outside quotes.
fn split_challenge(value: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for c in value.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                current.push(c);
            }
            ',' if !quoted => {
                parts.push(std::mem::take(&mut current));
            }
            _ => current.push(c),
        }
    }
    if !current.is_empty() {
        parts.push(current);
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn references_parse() {
        let r = Reference::parse("registry.example.com/aciddog/qwen3:32b-q4").unwrap();
        assert_eq!(r.host, "registry.example.com");
        assert_eq!(r.repository, "aciddog/qwen3");
        assert_eq!(r.selector, "32b-q4");
        assert!(!r.is_digest);

        let r = Reference::parse("localhost:5000/m@sha256:abcd").unwrap();
        assert_eq!(r.host, "localhost:5000");
        assert_eq!(r.repository, "m");
        assert!(r.is_digest);
        assert!(r.manifest_url().starts_with("http://localhost:5000/v2/m/"));

        let r = Reference::parse("ubuntu").unwrap();
        assert_eq!(r.host, "registry-1.docker.io");
        assert_eq!(r.repository, "library/ubuntu");
        assert_eq!(r.selector, "latest");

        let r = Reference::parse("wiltaylor/model:1").unwrap();
        assert_eq!(r.host, "registry-1.docker.io");
        assert_eq!(r.repository, "wiltaylor/model");

        assert!(Reference::parse("").is_err());
        assert!(Reference::parse("x@md5:abc").is_err());
    }

    #[test]
    fn insecure_flag_switches_scheme() {
        let mut r = Reference::parse("registry.example.com/m:1").unwrap();
        assert!(!r.insecure);
        assert!(r.manifest_url().starts_with("https://"));
        r.insecure = true;
        assert!(r.manifest_url().starts_with("http://registry.example.com/"));
        assert_eq!(r.blob_url_base(), "http://registry.example.com/v2/m/blobs");
    }

    #[test]
    fn basic_challenges_detected() {
        assert!(is_basic_challenge("Basic realm=\"Authorization Required\""));
        assert!(is_basic_challenge("  basic realm=\"x\""));
        assert!(!is_basic_challenge(
            "Bearer realm=\"https://ghcr.io/token\",service=\"ghcr.io\""
        ));
    }

    #[test]
    fn basic_credentials_encode() {
        let auth = RegistryAuth {
            username: "u".into(),
            password: "p".into(),
        };
        assert_eq!(basic_credentials(&auth), "dTpw");
    }

    #[test]
    fn challenge_parses_with_quoted_commas() {
        let params = parse_challenge(
            r#"Bearer realm="https://ghcr.io/token",service="ghcr.io",scope="repository:a/b:pull,push""#,
        );
        assert_eq!(params["realm"], "https://ghcr.io/token");
        assert_eq!(params["service"], "ghcr.io");
        assert_eq!(params["scope"], "repository:a/b:pull,push");
    }

    #[test]
    fn filenames_sanitize_and_map() {
        assert_eq!(
            layer_filename(Some("qwen3.gguf"), "application/octet-stream", "sha256:aa"),
            "qwen3.gguf"
        );
        assert_eq!(
            layer_filename(Some("sub/dir/file.bin"), "x", "sha256:aa"),
            "sub/dir/file.bin"
        );
        // Traversal and absolute titles fall back to the digest name.
        assert_eq!(
            layer_filename(Some("../evil"), "application/octet-stream", "sha256:aa"),
            "aa.blob"
        );
        assert_eq!(
            layer_filename(Some("/etc/passwd"), "x", "sha256:bb"),
            "bb.blob"
        );
        assert_eq!(layer_filename(Some("a//b"), "x", "sha256:cc"), "cc.blob");
        assert_eq!(
            layer_filename(None, "application/vnd.ollama.image.model", "sha256:dd"),
            "model.gguf"
        );
        assert_eq!(
            layer_filename(None, "application/vnd.ollama.image.params", "sha256:ee"),
            "params.json"
        );
        assert_eq!(
            layer_filename(None, "application/octet-stream", "sha256:ff00"),
            "ff00.blob"
        );
    }

    #[test]
    fn index_selection_prefers_unknown_then_linux() {
        let index = json!({
            "mediaType": "application/vnd.oci.image.index.v1+json",
            "manifests": [
                {"digest": "sha256:linux", "platform": {"os": "linux", "architecture": "amd64"}},
                {"digest": "sha256:artifact", "platform": {"os": "unknown", "architecture": "unknown"}},
            ]
        });
        assert_eq!(index_entry(&index).unwrap().unwrap(), "sha256:artifact");
        let linux_only = json!({
            "mediaType": "application/vnd.docker.distribution.manifest.list.v2+json",
            "manifests": [
                {"digest": "sha256:win", "platform": {"os": "windows"}},
                {"digest": "sha256:linux", "platform": {"os": "linux"}},
            ]
        });
        assert_eq!(index_entry(&linux_only).unwrap().unwrap(), "sha256:linux");
        let no_platform = json!({"manifests": [{"digest": "sha256:first"}]});
        assert_eq!(index_entry(&no_platform).unwrap().unwrap(), "sha256:first");
        let manifest = json!({
            "mediaType": "application/vnd.oci.image.manifest.v1+json",
            "layers": []
        });
        assert!(index_entry(&manifest).is_none());
    }

    #[test]
    fn runner_label_extracts_from_docker_and_flat_configs() {
        // Docker/OCI image config: labels under .config.Labels.
        let docker = json!({
            "architecture": "amd64",
            "config": {"Labels": {
                "dev.aciddog.runner": "{\"schema\":1,\"port\":8080}",
                "other": "x",
            }},
        });
        assert_eq!(
            labels_from_config(&docker),
            Some("{\"schema\":1,\"port\":8080}")
        );
        // Flat .Labels fallback.
        let flat = json!({"Labels": {"dev.aciddog.runner": "{}"}});
        assert_eq!(labels_from_config(&flat), Some("{}"));
        // Absent label / labels → None.
        assert_eq!(labels_from_config(&json!({"config": {"Labels": {}}})), None);
        assert_eq!(
            labels_from_config(&json!({"config": {"Labels": null}})),
            None
        );
        assert_eq!(labels_from_config(&json!({})), None);
        // Non-string label values are ignored.
        let non_string = json!({"config": {"Labels": {"dev.aciddog.runner": 1}}});
        assert_eq!(labels_from_config(&non_string), None);
    }

    #[test]
    fn duplicate_filenames_get_digest_prefixes() {
        let mut files = vec![
            ModelFile {
                digest: "sha256:aaaa000000000000".into(),
                size: 1,
                filename: "model.gguf".into(),
                media_type: String::new(),
            },
            ModelFile {
                digest: "sha256:bbbb000000000000".into(),
                size: 1,
                filename: "model.gguf".into(),
                media_type: String::new(),
            },
        ];
        dedupe_filenames(&mut files);
        assert_eq!(files[0].filename, "model.gguf");
        assert_eq!(files[1].filename, "bbbb00000000-model.gguf");
    }
}
