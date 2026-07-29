//! Image-reference validation against a repository allowlist.
//!
//! This is the security crux of the sidecar, not the unix socket. A component
//! that will `docker compose up` an arbitrary image as root on the host **is**
//! root on the host — the image's entrypoint runs with whatever the compose
//! file grants (here: `privileged: true` and the host's `/dev/kvm`). Confining
//! the *repository* is what stops "update me to `evil/pwn:latest`" from being
//! a one-line remote root; the socket boundary and the admin token only decide
//! who may ask.
//!
//! Accepted shape, and nothing else:
//!
//! ```text
//! <allowlisted-repo>[:<tag>][@sha256:<64 hex>]
//! ```
//!
//! No `docker://` prefixes, no paths, no flags, no whitespace — everything the
//! updater ever passes to `docker` is built from the parsed parts, never from
//! the caller's string.

/// A reference that has been checked against the allowlist and split up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageRef {
    pub repository: String,
    pub tag: String,
    pub digest: Option<String>,
}

impl ImageRef {
    /// The reference to hand `docker pull`, rebuilt from the parsed parts.
    pub fn canonical(&self) -> String {
        match &self.digest {
            Some(digest) => format!("{}:{}@{digest}", self.repository, self.tag),
            None => format!("{}:{}", self.repository, self.tag),
        }
    }

    /// The value written to `ACIDDOG_IMAGE_TAG` in the deploy `.env`.
    ///
    /// `repo:tag@sha256:…` is a legal docker reference, and the deploy compose
    /// composes its image as `${ACIDDOG_IMAGE}:${ACIDDOG_IMAGE_TAG}` — so
    /// carrying the digest in the tag half pins by digest *without* changing
    /// the compose template, and a host reboot still comes up on exactly the
    /// image that was verified.
    pub fn pin(&self) -> String {
        match &self.digest {
            Some(digest) => format!("{}@{digest}", self.tag),
            None => self.tag.clone(),
        }
    }
}

/// Parse and authorise `reference`. `allowlist` is the set of repositories the
/// updater will ever run, matched exactly — no prefix or wildcard matching, so
/// `ghcr.io/wiltaylor/aciddog-web-evil` cannot ride in on
/// `ghcr.io/wiltaylor/aciddog-web`.
pub fn parse(reference: &str, allowlist: &[String]) -> Result<ImageRef, String> {
    let reference = reference.trim();
    if reference.is_empty() {
        return Err("image reference is empty".into());
    }
    if reference.len() > 512 {
        return Err("image reference is implausibly long".into());
    }
    if reference
        .chars()
        .any(|c| c.is_whitespace() || c.is_control())
    {
        return Err("image reference contains whitespace or control characters".into());
    }
    // A leading `-` would be read by docker as a flag however it is quoted.
    if reference.starts_with('-') {
        return Err("image reference must not start with '-'".into());
    }
    if reference.contains("://") {
        return Err("image reference must not carry a scheme".into());
    }

    let (head, digest) = match reference.split_once('@') {
        Some((head, digest)) => {
            if !is_sha256_digest(digest) {
                return Err(format!("{digest:?} is not a sha256:<64 hex> digest"));
            }
            (head, Some(digest.to_string()))
        }
        None => (reference, None),
    };

    // The tag separator is the last `:` *after* the last `/`, so a registry
    // port (`registry:5000/repo`) is not mistaken for a tag.
    let last_slash = head.rfind('/').map(|i| i + 1).unwrap_or(0);
    let (repository, tag) = match head[last_slash..].rfind(':') {
        Some(offset) => {
            let at = last_slash + offset;
            (&head[..at], head[at + 1..].to_string())
        }
        None => (head, "latest".to_string()),
    };

    if !valid_tag(&tag) {
        return Err(format!("{tag:?} is not a valid image tag"));
    }
    if !allowlist.iter().any(|allowed| allowed == repository) {
        return Err(format!(
            "repository {repository:?} is not in the updater's allowlist ({}) — \
             the updater only ever runs images it has been configured to trust",
            allowlist.join(", ")
        ));
    }

    Ok(ImageRef {
        repository: repository.to_string(),
        tag,
        digest,
    })
}

fn is_sha256_digest(digest: &str) -> bool {
    match digest.strip_prefix("sha256:") {
        Some(hex) => hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()),
        None => false,
    }
}

/// Docker's own tag grammar: `[A-Za-z0-9_][A-Za-z0-9._-]{0,127}`.
fn valid_tag(tag: &str) -> bool {
    let mut chars = tag.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphanumeric() || first == '_') {
        return false;
    }
    tag.len() <= 128 && chars.all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-')
}

/// Split a `.env` pin (`<tag>` or `<tag>@sha256:…`) back into an [`ImageRef`]
/// for a repository already known to be allowlisted. Used to describe the
/// currently running pin without re-authorising it.
pub fn from_pin(repository: &str, pin: &str) -> ImageRef {
    match pin.split_once('@') {
        Some((tag, digest)) if is_sha256_digest(digest) => ImageRef {
            repository: repository.to_string(),
            tag: tag.to_string(),
            digest: Some(digest.to_string()),
        },
        _ => ImageRef {
            repository: repository.to_string(),
            tag: pin.to_string(),
            digest: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allow() -> Vec<String> {
        vec!["ghcr.io/wiltaylor/aciddog-web".to_string()]
    }

    #[test]
    fn a_plain_tag_parses_and_defaults_to_latest() {
        let parsed = parse("ghcr.io/wiltaylor/aciddog-web:abc1234", &allow()).unwrap();
        assert_eq!(parsed.tag, "abc1234");
        assert_eq!(parsed.digest, None);
        assert_eq!(parsed.pin(), "abc1234");

        let bare = parse("ghcr.io/wiltaylor/aciddog-web", &allow()).unwrap();
        assert_eq!(bare.tag, "latest");
        assert_eq!(bare.canonical(), "ghcr.io/wiltaylor/aciddog-web:latest");
    }

    #[test]
    fn a_digest_rides_in_the_tag_half_of_the_pin() {
        let digest = format!("sha256:{}", "a".repeat(64));
        let parsed = parse(
            &format!("ghcr.io/wiltaylor/aciddog-web:v1.2.3@{digest}"),
            &allow(),
        )
        .unwrap();
        assert_eq!(parsed.tag, "v1.2.3");
        assert_eq!(parsed.digest.as_deref(), Some(digest.as_str()));
        // `${ACIDDOG_IMAGE}:${ACIDDOG_IMAGE_TAG}` must still compose into a
        // legal reference.
        assert_eq!(parsed.pin(), format!("v1.2.3@{digest}"));
        assert_eq!(
            format!("{}:{}", parsed.repository, parsed.pin()),
            parsed.canonical()
        );
    }

    #[test]
    fn a_reference_outside_the_allowlist_is_refused() {
        let error = parse("docker.io/evil/pwn:latest", &allow()).unwrap_err();
        assert!(error.contains("allowlist"), "{error}");
    }

    /// Prefix matching would let a lookalike repository through, so the
    /// allowlist compares whole repository names.
    #[test]
    fn a_lookalike_repository_does_not_match_by_prefix() {
        for lookalike in [
            "ghcr.io/wiltaylor/aciddog-web-evil:latest",
            "ghcr.io/wiltaylor/aciddog-web/evil:latest",
            "evil.io/ghcr.io/wiltaylor/aciddog-web:latest",
        ] {
            assert!(parse(lookalike, &allow()).is_err(), "{lookalike}");
        }
    }

    #[test]
    fn argv_smuggling_shapes_are_refused() {
        for bad in [
            "-v/:/host ghcr.io/wiltaylor/aciddog-web:latest",
            "ghcr.io/wiltaylor/aciddog-web:latest --privileged",
            "ghcr.io/wiltaylor/aciddog-web:la test",
            "docker://ghcr.io/wiltaylor/aciddog-web:latest",
            "ghcr.io/wiltaylor/aciddog-web:latest\n-f/other/compose.yml",
            "",
            "   ",
        ] {
            assert!(parse(bad, &allow()).is_err(), "{bad:?} was accepted");
        }
    }

    #[test]
    fn a_malformed_digest_is_refused_rather_than_passed_through() {
        for bad in [
            "ghcr.io/wiltaylor/aciddog-web:latest@sha256:short",
            "ghcr.io/wiltaylor/aciddog-web:latest@md5:00000000000000000000000000000000",
            "ghcr.io/wiltaylor/aciddog-web:latest@sha256:zz",
        ] {
            assert!(parse(bad, &allow()).is_err(), "{bad}");
        }
    }

    /// A registry port is not a tag: `registry:5000/repo` splits at the last
    /// `/`, not the first `:`.
    #[test]
    fn a_registry_port_is_not_mistaken_for_a_tag() {
        let allow = vec!["registry.internal:5000/aciddog/web".to_string()];
        let parsed = parse("registry.internal:5000/aciddog/web:dev", &allow).unwrap();
        assert_eq!(parsed.repository, "registry.internal:5000/aciddog/web");
        assert_eq!(parsed.tag, "dev");

        let bare = parse("registry.internal:5000/aciddog/web", &allow).unwrap();
        assert_eq!(bare.repository, "registry.internal:5000/aciddog/web");
        assert_eq!(bare.tag, "latest");
    }

    #[test]
    fn pins_round_trip_back_into_references() {
        let digest = format!("sha256:{}", "b".repeat(64));
        let parsed = parse(
            &format!("ghcr.io/wiltaylor/aciddog-web:main@{digest}"),
            &allow(),
        )
        .unwrap();
        assert_eq!(from_pin(&parsed.repository, &parsed.pin()), parsed);

        let plain = parse("ghcr.io/wiltaylor/aciddog-web:main", &allow()).unwrap();
        assert_eq!(from_pin(&plain.repository, &plain.pin()), plain);
    }
}
