//! The deploy directory: reading and repinning the `.env`, and driving
//! `docker` / `docker compose` on the host.
//!
//! Two rules the rest of the sidecar depends on:
//!
//! * **The pin lives in the `.env`, not in a local tag.** Retagging an image
//!   `:previous` is not enough on its own — the `.env` is what survives a host
//!   reboot, and a reboot that comes back on the *old* image would silently
//!   undo a confirmed update (or silently redo a rolled-back one).
//! * **The recreate is scoped to one service.** The updater lives in the same
//!   compose project, so an unscoped `up -d` would recreate the updater itself
//!   mid-swap and take the auto-rollback timer with it.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Everything the updater is allowed to touch on the host.
#[derive(Debug, Clone)]
pub struct Deploy {
    /// Install dir holding `docker-compose.yml` and `.env`.
    pub dir: PathBuf,
    /// The one compose service the updater ever recreates.
    pub service: String,
}

impl Deploy {
    pub fn env_file(&self) -> PathBuf {
        self.dir.join(".env")
    }

    pub fn compose_file(&self) -> PathBuf {
        self.dir.join("docker-compose.yml")
    }

    pub fn read_env(&self) -> Result<Vec<String>, String> {
        std::fs::read_to_string(self.env_file())
            .map(|text| text.lines().map(str::to_owned).collect())
            .map_err(|e| format!("read {}: {e}", self.env_file().display()))
    }

    /// The current image repository and pin, as the compose file resolves them.
    pub fn current_pin(&self) -> Result<(String, String), String> {
        let lines = self.read_env()?;
        Ok((
            env_value(&lines, "ACIDDOG_IMAGE")
                .unwrap_or_else(|| "ghcr.io/wiltaylor/aciddog-web".to_string()),
            env_value(&lines, "ACIDDOG_IMAGE_TAG").unwrap_or_else(|| "latest".to_string()),
        ))
    }

    /// Rewrite the image pin, keeping a timestamped backup of the previous
    /// `.env`. Everything else in the file — every secret — is preserved
    /// byte-for-byte, and the result is written 0600 like the original.
    pub fn write_pin(&self, repository: &str, pin: &str) -> Result<(), String> {
        let path = self.env_file();
        let lines = self.read_env()?;
        let backup = self.dir.join(".env.aciddog-updater.bak");
        std::fs::copy(&path, &backup).map_err(|e| format!("back up {}: {e}", path.display()))?;
        let _ = std::fs::set_permissions(&backup, std::fs::Permissions::from_mode(0o600));

        let rewritten = set_env_values(
            &lines,
            &[("ACIDDOG_IMAGE", repository), ("ACIDDOG_IMAGE_TAG", pin)],
        );
        let tmp = self.dir.join(".env.aciddog-updater.tmp");
        std::fs::write(&tmp, format!("{}\n", rewritten.join("\n")))
            .map_err(|e| format!("write {}: {e}", tmp.display()))?;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("chmod {}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &path).map_err(|e| format!("rename onto {}: {e}", path.display()))
    }

    /// `docker compose up -d --no-deps <service>` — scoped on purpose (see the
    /// module docs).
    pub async fn recreate(&self) -> Result<String, String> {
        let compose = self.compose_file();
        let compose = compose.to_string_lossy().to_string();
        let (ok, output) = run(
            "docker",
            &[
                "compose",
                "-f",
                &compose,
                "up",
                "-d",
                "--no-deps",
                &self.service,
            ],
            Some(&self.dir),
            600,
        )
        .await;
        if ok {
            Ok(output)
        } else {
            Err(format!("compose recreate failed: {output}"))
        }
    }

    pub async fn pull(&self, reference: &str) -> Result<String, String> {
        let (ok, output) = run("docker", &["pull", reference], Some(&self.dir), 900).await;
        if ok {
            Ok(output)
        } else {
            Err(format!("docker pull {reference} failed: {output}"))
        }
    }

    /// The repository digest docker recorded for a pulled image, so the audit
    /// trail names the exact bytes even when the caller staged a mutable tag.
    pub async fn digest_of(&self, reference: &str) -> Option<String> {
        let (ok, output) = run(
            "docker",
            &[
                "image",
                "inspect",
                "--format",
                "{{index .RepoDigests 0}}",
                reference,
            ],
            Some(&self.dir),
            60,
        )
        .await;
        ok.then(|| output.rsplit_once('@').map(|(_, d)| d.to_string()))
            .flatten()
    }

    /// Log in to the registry with the credentials already in the deploy
    /// `.env`, so a private image can be pulled. Absent credentials are not an
    /// error — the daemon may already be authenticated.
    pub async fn registry_login(&self) -> Option<String> {
        let lines = self.read_env().ok()?;
        let token = env_value(&lines, "GHCR_TOKEN").filter(|t| !t.is_empty())?;
        let user = env_value(&lines, "GHCR_USER").unwrap_or_else(|| "wiltaylor".to_string());
        let (ok, output) = run_with_stdin(
            "docker",
            &["login", "ghcr.io", "-u", &user, "--password-stdin"],
            &token,
            &self.dir,
            60,
        )
        .await;
        (!ok).then_some(output)
    }
}

/// The value of `key` in a `.env`'s lines, unquoted. Comments and blank lines
/// are ignored; the last assignment wins, matching how the file is read by
/// compose.
pub fn env_value(lines: &[String], key: &str) -> Option<String> {
    let mut found = None;
    for line in lines {
        let trimmed = line.trim_start();
        if trimmed.starts_with('#') {
            continue;
        }
        let Some((name, value)) = trimmed.split_once('=') else {
            continue;
        };
        if name.trim() != key {
            continue;
        }
        let value = value.trim();
        let value = if value.len() >= 2
            && value.starts_with(['\'', '"'])
            && value.ends_with(value.chars().next().unwrap())
        {
            &value[1..value.len() - 1]
        } else {
            value
        };
        found = Some(value.to_string());
    }
    found
}

/// Replace each `key=…` assignment in place, appending any key the file does
/// not already carry. Comments, ordering and every other line are preserved:
/// this file is the operator's, and it holds every secret the deploy has.
pub fn set_env_values(lines: &[String], pairs: &[(&str, &str)]) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(lines.len() + pairs.len());
    let mut written: Vec<&str> = Vec::new();
    for line in lines {
        let trimmed = line.trim_start();
        let replacement = (!trimmed.starts_with('#'))
            .then(|| trimmed.split_once('='))
            .flatten()
            .and_then(|(name, _)| pairs.iter().find(|(key, _)| *key == name.trim()));
        match replacement {
            Some((key, value)) => {
                // Only the first assignment is rewritten; later duplicates are
                // dropped so the file cannot end up contradicting itself.
                if !written.contains(key) {
                    out.push(format!("{key}={value}"));
                    written.push(key);
                }
            }
            None => out.push(line.clone()),
        }
    }
    for (key, value) in pairs {
        if !written.contains(key) {
            out.push(format!("{key}={value}"));
        }
    }
    out
}

async fn run(
    program: &str,
    args: &[&str],
    cwd: Option<&Path>,
    timeout_secs: u64,
) -> (bool, String) {
    let mut command = tokio::process::Command::new(program);
    command.args(args).stdin(std::process::Stdio::null());
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    match tokio::time::timeout(Duration::from_secs(timeout_secs), command.output()).await {
        Ok(Ok(output)) => (output.status.success(), combined(&output)),
        Ok(Err(e)) => (false, format!("could not run {program}: {e}")),
        Err(_) => (false, format!("{program} timed out after {timeout_secs}s")),
    }
}

async fn run_with_stdin(
    program: &str,
    args: &[&str],
    stdin: &str,
    cwd: &Path,
    timeout_secs: u64,
) -> (bool, String) {
    use tokio::io::AsyncWriteExt;
    let child = tokio::process::Command::new(program)
        .args(args)
        .current_dir(cwd)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(e) => return (false, format!("could not run {program}: {e}")),
    };
    if let Some(mut pipe) = child.stdin.take() {
        let _ = pipe.write_all(stdin.as_bytes()).await;
    }
    match tokio::time::timeout(Duration::from_secs(timeout_secs), child.wait_with_output()).await {
        Ok(Ok(output)) => (output.status.success(), combined(&output)),
        Ok(Err(e)) => (false, format!("{program} failed: {e}")),
        Err(_) => (false, format!("{program} timed out after {timeout_secs}s")),
    }
}

fn combined(output: &std::process::Output) -> String {
    let mut text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if !stderr.is_empty() {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&stderr);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &str) -> Vec<String> {
        text.lines().map(str::to_owned).collect()
    }

    #[test]
    fn env_values_ignore_comments_and_strip_quotes() {
        let file = lines(
            "# ACIDDOG_IMAGE_TAG=commented-out\n\
             ACIDDOG_IMAGE=ghcr.io/wiltaylor/aciddog-web\n\
             FORGE_AUTH_USERS='overseer:$argon2id$v=19$m=1,t=2,p=1$x'\n\
             ACIDDOG_IMAGE_TAG=latest\n",
        );
        assert_eq!(
            env_value(&file, "ACIDDOG_IMAGE").as_deref(),
            Some("ghcr.io/wiltaylor/aciddog-web")
        );
        assert_eq!(
            env_value(&file, "ACIDDOG_IMAGE_TAG").as_deref(),
            Some("latest")
        );
        assert_eq!(
            env_value(&file, "FORGE_AUTH_USERS").as_deref(),
            Some("overseer:$argon2id$v=19$m=1,t=2,p=1$x")
        );
        assert_eq!(env_value(&file, "NOT_THERE"), None);
    }

    /// The `.env` holds every secret the deploy has, so a repin must be a
    /// surgical edit — not a regenerated file.
    #[test]
    fn repinning_preserves_comments_secrets_and_order() {
        let file = lines(
            "# image\n\
             ACIDDOG_IMAGE=ghcr.io/wiltaylor/aciddog-web\n\
             ACIDDOG_IMAGE_TAG=latest\n\
             \n\
             # secrets\n\
             GHCR_TOKEN=ghp_secret\n\
             FORGE_JWT_SECRET=verylongsecretvalue\n",
        );
        let out = set_env_values(
            &file,
            &[
                ("ACIDDOG_IMAGE", "ghcr.io/wiltaylor/aciddog-web"),
                ("ACIDDOG_IMAGE_TAG", "abc1234@sha256:00"),
            ],
        );
        assert_eq!(
            out,
            lines(
                "# image\n\
                 ACIDDOG_IMAGE=ghcr.io/wiltaylor/aciddog-web\n\
                 ACIDDOG_IMAGE_TAG=abc1234@sha256:00\n\
                 \n\
                 # secrets\n\
                 GHCR_TOKEN=ghp_secret\n\
                 FORGE_JWT_SECRET=verylongsecretvalue\n"
            )
        );
    }

    #[test]
    fn a_missing_key_is_appended_rather_than_dropped() {
        let out = set_env_values(&lines("TUNNEL_MODE=off\n"), &[("ACIDDOG_IMAGE_TAG", "v1")]);
        assert_eq!(out, vec!["TUNNEL_MODE=off", "ACIDDOG_IMAGE_TAG=v1"]);
    }

    /// A file that already contradicts itself must not come out still
    /// contradicting itself — compose takes the last assignment, so a
    /// surviving duplicate would silently win over the pin we just wrote.
    #[test]
    fn duplicate_assignments_collapse_to_the_new_value() {
        let out = set_env_values(
            &lines("ACIDDOG_IMAGE_TAG=old\nOTHER=1\nACIDDOG_IMAGE_TAG=older\n"),
            &[("ACIDDOG_IMAGE_TAG", "new")],
        );
        assert_eq!(out, vec!["ACIDDOG_IMAGE_TAG=new", "OTHER=1"]);
    }

    #[test]
    fn write_pin_keeps_a_backup_and_0600_permissions() {
        let temp = tempfile::tempdir().unwrap();
        let deploy = Deploy {
            dir: temp.path().to_path_buf(),
            service: "aciddog-web".into(),
        };
        std::fs::write(
            deploy.env_file(),
            "ACIDDOG_IMAGE=ghcr.io/wiltaylor/aciddog-web\nACIDDOG_IMAGE_TAG=latest\nGHCR_TOKEN=s\n",
        )
        .unwrap();
        std::fs::set_permissions(deploy.env_file(), std::fs::Permissions::from_mode(0o600))
            .unwrap();

        deploy
            .write_pin("ghcr.io/wiltaylor/aciddog-web", "abc1234")
            .unwrap();
        assert_eq!(
            deploy.current_pin().unwrap(),
            ("ghcr.io/wiltaylor/aciddog-web".into(), "abc1234".into())
        );
        let backup = std::fs::read_to_string(temp.path().join(".env.aciddog-updater.bak")).unwrap();
        assert!(backup.contains("ACIDDOG_IMAGE_TAG=latest"));
        assert!(
            std::fs::read_to_string(deploy.env_file())
                .unwrap()
                .contains("GHCR_TOKEN=s")
        );
        let mode = std::fs::metadata(deploy.env_file())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
