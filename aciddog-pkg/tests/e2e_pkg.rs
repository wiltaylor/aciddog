//! End-to-end package-manager tests: a local git repo fixture (file:// URL),
//! a fake $HOME with pre-seeded harness trees, and the real `aciddog-pkg` binary
//! driven through repo add -> install -> deploy -> update -> remove.

use std::path::{Path, PathBuf};
use std::process::Command;

use assert_cmd::prelude::*;

struct World {
    _tmp: tempfile::TempDir,
    home: PathBuf,
    fixture: PathBuf,
    cwd: PathBuf,
}

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.email=test@example.com",
            "-c",
            "user.name=Test",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "tag.gpgsign=false",
        ])
        .args(args)
        .status()
        .expect("git runs");
    assert!(status.success(), "git {args:?} failed");
}

fn copy_tree(src: &Path, dst: &Path) {
    for entry in walkdir(src) {
        let rel = entry.strip_prefix(src).unwrap();
        let to = dst.join(rel);
        std::fs::create_dir_all(to.parent().unwrap()).unwrap();
        std::fs::copy(&entry, &to).unwrap();
    }
}

fn walkdir(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                out.push(p);
            }
        }
    }
    out
}

impl World {
    fn new() -> World {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path();
        let home = base.join("home");
        let fixture = base.join("fixture-repo");
        let cwd = base.join("project");
        std::fs::create_dir_all(&cwd).unwrap();

        // Fake harness trees so detection and merges have targets.
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        std::fs::create_dir_all(home.join(".codex")).unwrap();
        std::fs::write(
            home.join(".codex/config.toml"),
            "# precious comment\nmodel = \"gpt-5\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(home.join(".pi/agent")).unwrap();

        // Git repo fixture: repo.wcl + the sample package under packages/.
        std::fs::create_dir_all(&fixture).unwrap();
        std::fs::write(
            fixture.join("repo.wcl"),
            r#"repo "testrepo" {
  description = "e2e fixture"
  package "rust-dev" { path = "./packages/rust-dev" }
  package "base-skills" { path = "./packages/base-skills" }
}
"#,
        )
        .unwrap();
        let sample = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/sample-pkg");
        copy_tree(&sample, &fixture.join("packages/rust-dev"));
        // Minimal dependency package (rust-dev depends on it).
        let base_pkg = fixture.join("packages/base-skills");
        std::fs::create_dir_all(base_pkg.join("skills/basics")).unwrap();
        std::fs::write(
            base_pkg.join("skills/basics/SKILL.md"),
            "---\nname: basics\ndescription: base skill\n---\nBasics.\n",
        )
        .unwrap();
        std::fs::write(
            base_pkg.join("package.wcl"),
            r#"package "base-skills" {
  version     = "1.0.0"
  description = "Base skills"
  skill "basics" { path = "./skills/basics" }
}
"#,
        )
        .unwrap();
        git(&fixture, &["init", "--quiet", "--initial-branch=main"]);
        git(&fixture, &["add", "."]);
        git(&fixture, &["commit", "--quiet", "-m", "v1.2.0"]);
        git(&fixture, &["tag", "v1.2.0"]);

        World {
            _tmp: tmp,
            home,
            fixture,
            cwd,
        }
    }

    fn pkg(&self) -> Command {
        let mut cmd = Command::cargo_bin("aciddog-pkg").unwrap();
        let base = self.home.parent().unwrap();
        cmd.current_dir(&self.cwd)
            .env("ACIDDOG_PKG_HOME_OVERRIDE", &self.home)
            .env("ACIDDOG_PKG_CONFIG_DIR", base.join("xdg/config"))
            .env("ACIDDOG_PKG_CACHE_DIR", base.join("xdg/cache"))
            .env("ACIDDOG_PKG_DATA_DIR", base.join("xdg/data"))
            // Keep detection off the real machine's PATH binaries.
            .env("PATH", "/usr/bin:/bin");
        cmd
    }

    fn url(&self) -> String {
        format!("file://{}", self.fixture.display())
    }
}

#[test]
fn full_package_lifecycle() {
    let w = World::new();

    // repo add + search + info
    w.pkg().args(["repo", "add", &w.url()]).assert().success();
    let out = w.pkg().args(["search", "rust"]).output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).contains("testrepo/rust-dev"));
    let out = w.pkg().args(["info", "rust-dev"]).output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("rust-dev 1.2.0"), "{stdout}");

    // install (deploys to claude+codex+pi)
    w.pkg()
        .args([
            "install",
            "rust-dev",
            "--harness",
            "claude",
            "--harness",
            "codex",
            "--harness",
            "pi",
        ])
        .assert()
        .success();

    // Files landed in the fake home.
    assert!(w.home.join(".claude/skills/cargo-expert/SKILL.md").exists());
    assert!(w.home.join(".claude/agents/code-reviewer.md").exists());
    assert!(w.home.join(".agents/skills/cargo-expert/SKILL.md").exists());
    assert!(
        w.home
            .join(".pi/agent/extensions/pi-subagents/index.ts")
            .exists()
    );
    assert!(w.home.join(".pi/agent/agents/code-reviewer.md").exists());
    let toml = std::fs::read_to_string(w.home.join(".codex/config.toml")).unwrap();
    assert!(toml.contains("# precious comment"), "{toml}");
    assert!(toml.contains("rust-analyzer"), "{toml}");

    // Lockfile is WCL and committed-readable.
    let base = w.home.parent().unwrap();
    let lock = std::fs::read_to_string(base.join("xdg/config/user.lock.wcl")).unwrap();
    assert!(lock.contains("package \"rust-dev\""), "{lock}");
    assert!(lock.contains("version = \"1.2.0\""), "{lock}");

    // list shows the deployment.
    let out = w.pkg().args(["list"]).output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("rust-dev") && stdout.contains("claude"),
        "{stdout}"
    );

    // Redeploy is clean (idempotent, no conflict warnings).
    let out = w
        .pkg()
        .args(["deploy", "rust-dev", "--harness", "claude"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stderr.contains("kept user-modified"), "{stderr}");

    // Upstream releases 1.3.0.
    let pkg_wcl = w.fixture.join("packages/rust-dev/package.wcl");
    let src = std::fs::read_to_string(&pkg_wcl)
        .unwrap()
        .replace("1.2.0", "1.3.0");
    std::fs::write(&pkg_wcl, src).unwrap();
    git(&w.fixture, &["commit", "--quiet", "-am", "v1.3.0"]);
    git(&w.fixture, &["tag", "v1.3.0"]);

    // update --dry-run reports, changes nothing.
    let out = w.pkg().args(["update", "--dry-run"]).output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("1.3.0"), "{stdout}");
    let lock = std::fs::read_to_string(base.join("xdg/config/user.lock.wcl")).unwrap();
    assert!(lock.contains("1.2.0"), "dry run must not touch the lock");

    // Real update: lock moves, redeploy happens to recorded targets.
    w.pkg().args(["update"]).assert().success();
    let lock = std::fs::read_to_string(base.join("xdg/config/user.lock.wcl")).unwrap();
    assert!(lock.contains("version = \"1.3.0\""), "{lock}");

    // doctor runs clean.
    let out = w.pkg().args(["doctor"]).output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("git: ok"), "{stdout}");
    assert!(!stdout.contains("drift:"), "{stdout}");

    // remove: undeploys and drops from the lock.
    w.pkg().args(["remove", "rust-dev"]).assert().success();
    assert!(!w.home.join(".claude/skills/cargo-expert").exists());
    assert!(!w.home.join(".agents/skills/cargo-expert").exists());
    let toml = std::fs::read_to_string(w.home.join(".codex/config.toml")).unwrap();
    assert!(toml.contains("# precious comment"));
    assert!(!toml.contains("rust-analyzer"), "{toml}");
    let lock = std::fs::read_to_string(base.join("xdg/config/user.lock.wcl")).unwrap();
    assert!(!lock.contains("rust-dev"), "{lock}");
}

#[test]
fn user_edit_guard_on_update() {
    let w = World::new();
    w.pkg().args(["repo", "add", &w.url()]).assert().success();
    w.pkg()
        .args(["install", "rust-dev", "--harness", "claude"])
        .assert()
        .success();

    // User customizes a deployed file.
    let skill = w.home.join(".claude/skills/cargo-expert/SKILL.md");
    std::fs::write(&skill, "my local tweaks").unwrap();

    // Upstream bumps; update must keep the user's edit and warn.
    let pkg_wcl = w.fixture.join("packages/rust-dev/package.wcl");
    let src = std::fs::read_to_string(&pkg_wcl)
        .unwrap()
        .replace("1.2.0", "1.2.1");
    std::fs::write(&pkg_wcl, src).unwrap();
    git(&w.fixture, &["commit", "--quiet", "-am", "bump"]);
    git(&w.fixture, &["tag", "v1.2.1"]);

    let out = w.pkg().args(["update"]).output().unwrap();
    assert!(out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("kept user-modified"), "{stderr}");
    assert_eq!(std::fs::read_to_string(&skill).unwrap(), "my local tweaks");
}

#[test]
fn profile_apply_and_remove() {
    let w = World::new();
    w.pkg().args(["repo", "add", &w.url()]).assert().success();

    let base = w.home.parent().unwrap();
    let profiles = base.join("xdg/config/profiles");
    std::fs::create_dir_all(&profiles).unwrap();
    std::fs::write(
        profiles.join("rust.wcl"),
        r#"profile "rust" {
  description = "rust work"
  harnesses = ["claude"]
  use "rust-dev" { }
}
"#,
    )
    .unwrap();

    let out = w.pkg().args(["profile", "list"]).output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).contains("rust"));

    w.pkg()
        .args(["profile", "apply", "rust"])
        .assert()
        .success();
    assert!(w.home.join(".claude/skills/cargo-expert/SKILL.md").exists());

    // Removing the profile undeploys (nothing else requires the package).
    w.pkg()
        .args(["profile", "remove", "rust"])
        .assert()
        .success();
    assert!(!w.home.join(".claude/skills/cargo-expert").exists());
}

#[test]
fn project_scope_deploys_into_project() {
    let w = World::new();
    w.pkg().args(["repo", "add", &w.url()]).assert().success();
    w.pkg()
        .args([
            "install",
            "rust-dev",
            "--scope",
            "project",
            "--harness",
            "claude",
        ])
        .assert()
        .success();

    assert!(w.cwd.join(".claude/skills/cargo-expert/SKILL.md").exists());
    assert!(w.cwd.join(".mcp.json").exists());
    assert!(w.cwd.join(".aciddog-pkg/project.lock.wcl").exists());
    assert!(w.cwd.join(".aciddog-pkg/state.json").exists());
}

#[test]
fn package_new_and_lint() {
    let w = World::new();
    w.pkg()
        .args(["package", "new", "my-pkg"])
        .assert()
        .success();
    let out = w
        .pkg()
        .args(["package", "lint", "my-pkg"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("ok: my-pkg 0.1.0"));
}

#[test]
fn sub_scope_lifecycle() {
    let w = World::new();
    let base = w.home.parent().unwrap();
    w.pkg().args(["repo", "add", &w.url()]).assert().success();

    // Pairing rules: sub needs --account and exactly one sub-capable harness.
    w.pkg()
        .args([
            "install",
            "rust-dev",
            "--scope",
            "sub",
            "--harness",
            "claude",
        ])
        .assert()
        .failure();
    w.pkg()
        .args(["install", "rust-dev", "--scope", "sub", "--account", "work"])
        .assert()
        .failure();
    let out = w
        .pkg()
        .args([
            "install",
            "rust-dev",
            "--scope",
            "sub",
            "--harness",
            "copilot",
            "--account",
            "work",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("cannot host per-subscription"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // --account outside sub scope is rejected.
    w.pkg()
        .args(["install", "rust-dev", "--account", "work"])
        .assert()
        .failure();

    // Install into the claude/work overlay.
    w.pkg()
        .args([
            "install",
            "rust-dev",
            "--scope",
            "sub",
            "--harness",
            "claude",
            "--account",
            "work",
        ])
        .assert()
        .success();

    // Artifacts land in the overlay's fake home, not the real one.
    let overlay = base.join("xdg/data/subs/claude/work");
    assert!(
        overlay
            .join(".claude/skills/cargo-expert/SKILL.md")
            .exists()
    );
    assert!(overlay.join(".claude/agents/code-reviewer.md").exists());
    // Dependency followed into the same overlay.
    assert!(overlay.join(".claude/skills/basics/SKILL.md").exists());
    // MCP fragment at the overlay's fake-home root.
    let state_json = std::fs::read_to_string(overlay.join(".claude.json")).unwrap();
    assert!(state_json.contains("rust-analyzer"), "{state_json}");
    // "user"-scoped settings fragment applies to the overlay settings file.
    let settings = std::fs::read_to_string(overlay.join(".claude/settings.json")).unwrap();
    assert!(settings.contains("cargo build"), "{settings}");
    assert!(!w.home.join(".claude/skills/cargo-expert").exists());

    // Pair-scoped lockfile and deploy state exist.
    let lockfile = base.join("xdg/config/subs/claude/work.lock.wcl");
    let statefile = base.join("xdg/data/state/subs/claude/work.json");
    assert!(lockfile.exists());
    assert!(statefile.exists());

    // list --json carries the pair identity.
    let out = w
        .pkg()
        .args([
            "list",
            "--scope",
            "sub",
            "--harness",
            "claude",
            "--account",
            "work",
            "--json",
        ])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("\"account\": \"work\""), "{stdout}");
    assert!(stdout.contains("\"scope\": \"sub\""), "{stdout}");
    assert!(stdout.contains("rust-dev"), "{stdout}");
    // Rows carry their source repo (drives publish fan-out targeting).
    assert!(stdout.contains("\"repo\": \"testrepo\""), "{stdout}");

    // sub list enumerates the pair.
    let out = w.pkg().args(["sub", "list", "--json"]).output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("\"harness\": \"claude\"") && stdout.contains("\"account\": \"work\""),
        "{stdout}"
    );

    // Purge removes overlay, lockfile and state.
    w.pkg()
        .args(["sub", "purge", "claude", "work"])
        .assert()
        .success();
    assert!(!overlay.exists());
    assert!(!lockfile.exists());
    assert!(!statefile.exists());
}

#[test]
fn sync_converges_to_declared_set() {
    let w = World::new();
    w.pkg().args(["repo", "add", &w.url()]).assert().success();

    // Empty spec list without --empty-ok is refused.
    w.pkg().args(["sync"]).assert().failure();

    // Converge to {rust-dev}: installs it plus its base-skills dependency.
    w.pkg()
        .args(["sync", "rust-dev", "--harness", "claude"])
        .assert()
        .success();
    assert!(w.home.join(".claude/skills/cargo-expert/SKILL.md").exists());
    assert!(w.home.join(".claude/skills/basics/SKILL.md").exists());

    // Re-sync is a no-op: dependency closure keeps base-skills locked.
    let out = w
        .pkg()
        .args(["sync", "rust-dev", "--harness", "claude"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("0 added, 0 updated, 0 removed, 1 unchanged"),
        "{stdout}"
    );

    // Dry-run reports without touching anything.
    let out = w
        .pkg()
        .args(["sync", "base-skills", "--harness", "claude", "--dry-run"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("would remove rust-dev"), "{stdout}");
    assert!(w.home.join(".claude/skills/cargo-expert/SKILL.md").exists());

    // Converge to {base-skills}: rust-dev is removed, basics survives.
    w.pkg()
        .args(["sync", "base-skills", "--harness", "claude"])
        .assert()
        .success();
    assert!(!w.home.join(".claude/skills/cargo-expert").exists());
    assert!(w.home.join(".claude/skills/basics/SKILL.md").exists());

    // Empty set with --empty-ok removes everything.
    w.pkg().args(["sync", "--empty-ok"]).assert().success();
    assert!(!w.home.join(".claude/skills/basics").exists());
    let base = w.home.parent().unwrap();
    let lock = std::fs::read_to_string(base.join("xdg/config/user.lock.wcl")).unwrap_or_default();
    assert!(!lock.contains("package \""), "{lock}");
}

#[test]
fn project_deploy_into_git_checkout_is_excluded() {
    let w = World::new();
    w.pkg().args(["repo", "add", &w.url()]).assert().success();

    // Make the project cwd a git checkout with a worktree-style common dir.
    git(&w.cwd, &["init", "--quiet", "--initial-branch=main"]);
    std::fs::write(w.cwd.join("README.md"), "x").unwrap();
    git(&w.cwd, &["add", "."]);
    git(&w.cwd, &["commit", "--quiet", "-m", "init"]);

    w.pkg()
        .args([
            "install",
            "base-skills",
            "--scope",
            "project",
            "--harness",
            "claude",
        ])
        .assert()
        .success();

    let exclude = std::fs::read_to_string(w.cwd.join(".git/info/exclude")).unwrap();
    assert!(
        exclude.contains("# aciddog-pkg deployed packages"),
        "{exclude}"
    );
    assert!(exclude.contains("/.claude/"), "{exclude}");
    assert!(exclude.contains("/.aciddog-pkg/"), "{exclude}");

    // Deployed artifacts are invisible to git status.
    let out = Command::new("git")
        .args(["-C"])
        .arg(&w.cwd)
        .args(["status", "--porcelain"])
        .output()
        .unwrap();
    let status = String::from_utf8_lossy(&out.stdout);
    assert!(
        !status.contains(".claude") && !status.contains(".aciddog-pkg"),
        "{status}"
    );

    // Idempotent: redeploy adds no duplicate lines.
    w.pkg()
        .args([
            "deploy",
            "base-skills",
            "--scope",
            "project",
            "--harness",
            "claude",
        ])
        .assert()
        .success();
    let exclude2 = std::fs::read_to_string(w.cwd.join(".git/info/exclude")).unwrap();
    assert_eq!(exclude, exclude2);

    // Opt-out flag: a fresh repo stays untouched.
    let other = w.cwd.parent().unwrap().join("project2");
    std::fs::create_dir_all(&other).unwrap();
    git(&other, &["init", "--quiet", "--initial-branch=main"]);
    let mut cmd = w.pkg();
    cmd.current_dir(&other);
    cmd.args([
        "install",
        "base-skills",
        "--scope",
        "project",
        "--harness",
        "claude",
        "--no-git-exclude",
    ])
    .assert()
    .success();
    assert!(
        !std::fs::read_to_string(other.join(".git/info/exclude"))
            .unwrap_or_default()
            .contains("aciddog-pkg")
    );
}

#[test]
fn status_and_promote_round_trip() {
    let w = World::new();
    let base = w.home.parent().unwrap();

    // A bare origin so pushes work (the World fixture is a working tree).
    let origin = base.join("origin.git");
    git(
        &w.fixture,
        &["clone", "--quiet", "--bare", ".", origin.to_str().unwrap()],
    );
    let url = format!("file://{}", origin.display());
    w.pkg().args(["repo", "add", &url]).assert().success();

    w.pkg()
        .args([
            "install",
            "rust-dev",
            "--scope",
            "project",
            "--harness",
            "claude",
        ])
        .assert()
        .success();

    // Clean status.
    let out = w
        .pkg()
        .args(["status", "--scope", "project", "--json"])
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let pkg = v["packages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "rust-dev")
        .unwrap();
    assert_eq!(pkg["state"], "clean", "{v}");

    // Edit a deployed skill file, add a new one, delete another.
    let skill_dir = w.cwd.join(".claude/skills/cargo-expert");
    std::fs::write(skill_dir.join("SKILL.md"), "edited in the workspace\n").unwrap();
    std::fs::write(skill_dir.join("notes.md"), "brand new\n").unwrap();
    std::fs::remove_file(skill_dir.join("reference.md")).unwrap();

    // Status reports all three with source mappings.
    let out = w
        .pkg()
        .args(["status", "rust-dev", "--scope", "project", "--json"])
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let pkg = &v["packages"][0];
    assert_eq!(pkg["state"], "modified", "{v}");
    let changes = pkg["changes"].as_array().unwrap();
    let by_kind = |kind: &str| {
        changes
            .iter()
            .find(|c| c["kind"] == kind)
            .unwrap_or_else(|| panic!("no {kind} change in {changes:?}"))
    };
    assert_eq!(
        by_kind("modified")["src"],
        "skills/cargo-expert/SKILL.md",
        "{changes:?}"
    );
    assert_eq!(by_kind("added")["src"], "skills/cargo-expert/notes.md");
    assert_eq!(
        by_kind("deleted")["src"],
        "skills/cargo-expert/reference.md"
    );

    // Dry run pushes nothing.
    w.pkg()
        .args(["promote", "rust-dev", "--scope", "project", "--dry-run"])
        .assert()
        .success();
    let tags = Command::new("git")
        .arg("-C")
        .arg(&origin)
        .args(["tag", "--list"])
        .output()
        .unwrap();
    assert!(!String::from_utf8_lossy(&tags.stdout).contains("v1.2.1"));

    // Promote: patch bump, commit, tag, push, re-lock, redeploy.
    let out = w
        .pkg()
        .args([
            "promote",
            "rust-dev",
            "--scope",
            "project",
            "-m",
            "tweak from workspace",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // Upstream has the tag, the edit, the new file, no deleted file, and the bump.
    let show = |path: &str| {
        let out = Command::new("git")
            .arg("-C")
            .arg(&origin)
            .args(["show", &format!("v1.2.1:packages/rust-dev/{path}")])
            .output()
            .unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).to_string(),
        )
    };
    assert_eq!(
        show("skills/cargo-expert/SKILL.md").1,
        "edited in the workspace\n"
    );
    assert_eq!(show("skills/cargo-expert/notes.md").1, "brand new\n");
    assert!(!show("skills/cargo-expert/reference.md").0);
    assert!(show("package.wcl").1.contains("\"1.2.1\""));

    // Local lock moved to the new version and the tree is clean again.
    let lock = std::fs::read_to_string(w.cwd.join(".aciddog-pkg/project.lock.wcl")).unwrap();
    assert!(lock.contains("version = \"1.2.1\""), "{lock}");
    let out = w
        .pkg()
        .args(["status", "rust-dev", "--scope", "project", "--json"])
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["packages"][0]["state"], "clean", "{v}");
    assert_eq!(
        std::fs::read_to_string(skill_dir.join("SKILL.md")).unwrap(),
        "edited in the workspace\n",
        "promote must not clobber the promoted files"
    );

    // Upstream moves (someone else promotes): a new local edit is stale.
    let side = base.join("side-clone");
    git(
        origin.parent().unwrap(),
        &[
            "clone",
            "--quiet",
            origin.to_str().unwrap(),
            side.to_str().unwrap(),
        ],
    );
    std::fs::write(
        side.join("packages/rust-dev/skills/cargo-expert/SKILL.md"),
        "upstream v2\n",
    )
    .unwrap();
    let wcl = side.join("packages/rust-dev/package.wcl");
    let s = std::fs::read_to_string(&wcl)
        .unwrap()
        .replace("1.2.1", "1.3.0");
    std::fs::write(&wcl, s).unwrap();
    git(&side, &["commit", "--quiet", "-am", "upstream change"]);
    git(&side, &["tag", "v1.3.0"]);
    git(&side, &["push", "--quiet", "origin", "HEAD", "--tags"]);

    std::fs::write(skill_dir.join("SKILL.md"), "local edit two\n").unwrap();
    let out = w
        .pkg()
        .args(["promote", "rust-dev", "--scope", "project"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("update"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn upstream_manifest_changes_are_visible_after_refresh() {
    let w = World::new();
    w.pkg().args(["repo", "add", &w.url()]).assert().success();

    // Upstream publishes a new package (repo.wcl grows an entry) AFTER the
    // cache clone exists — a plain fetch never updates the worktree the
    // manifest is read from, so this is the staleness regression.
    let new_pkg = w.fixture.join("packages/late-arrival");
    std::fs::create_dir_all(new_pkg.join("skills/late")).unwrap();
    std::fs::write(new_pkg.join("skills/late/SKILL.md"), "late\n").unwrap();
    std::fs::write(
        new_pkg.join("package.wcl"),
        "package \"late-arrival\" {\n  version = \"0.1.0\"\n  description = \"late\"\n  skill \"late\" { path = \"./skills/late\" }\n}\n",
    )
    .unwrap();
    let repo_wcl = w.fixture.join("repo.wcl");
    let s = std::fs::read_to_string(&repo_wcl).unwrap().replace(
        "package \"base-skills\"",
        "package \"late-arrival\" { path = \"./packages/late-arrival\" }\n  package \"base-skills\"",
    );
    std::fs::write(&repo_wcl, s).unwrap();
    git(&w.fixture, &["add", "."]);
    git(&w.fixture, &["commit", "--quiet", "-m", "add late-arrival"]);
    // Resolution prefers the newest semver tag; publish one that has it.
    git(&w.fixture, &["tag", "v1.2.1"]);

    w.pkg().args(["repo", "refresh"]).assert().success();
    let out = w.pkg().args(["search", "late-arrival"]).output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("testrepo/late-arrival"), "{stdout}");
    // And it installs (resolves the new head).
    w.pkg()
        .args(["install", "late-arrival", "--harness", "claude"])
        .assert()
        .success();
    assert!(w.home.join(".claude/skills/late/SKILL.md").exists());
}

#[test]
fn adding_an_empty_repository_says_so() {
    let w = World::new();
    let empty = w.home.parent().unwrap().join("empty-repo");
    std::fs::create_dir_all(&empty).unwrap();
    git(&empty, &["init", "--quiet", "--initial-branch=main"]);
    let out = w
        .pkg()
        .args(["repo", "add", &format!("file://{}", empty.display())])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("empty repository"), "{stderr}");

    // Once upstream gains a commit with a repo.wcl, the same add succeeds
    // (the stale empty cache clone self-heals via fetch).
    std::fs::write(
        empty.join("repo.wcl"),
        "repo \"late\" {\n  description = \"now real\"\n}\n",
    )
    .unwrap();
    git(&empty, &["add", "."]);
    git(&empty, &["commit", "--quiet", "-m", "init"]);
    w.pkg()
        .args(["repo", "add", &format!("file://{}", empty.display())])
        .assert()
        .success();
}

#[test]
fn repo_inspect_and_authoring_scaffolds() {
    let w = World::new();

    // Inspect the fixture checkout directly (pure read, no repo add needed).
    let out = w
        .pkg()
        .args(["repo", "inspect", w.fixture.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["name"], "testrepo");
    let rust_dev = v["packages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "rust-dev")
        .unwrap();
    assert_eq!(rust_dev["version"], "1.2.0");
    assert_eq!(rust_dev["skills"][0]["name"], "cargo-expert");
    assert_eq!(
        rust_dev["skills"][0]["file"],
        "./skills/cargo-expert/SKILL.md"
    );
    assert_eq!(rust_dev["hooks"][0]["event"], "stop");
    assert_eq!(rust_dev["mcps"][0]["name"], "rust-analyzer");
    assert!(rust_dev["error"].is_null());

    // A broken package appears with an error, siblings intact.
    std::fs::write(
        w.fixture.join("packages/base-skills/package.wcl"),
        "package \"base-skills\" {\n  version = \"1.0.0\"\n  skill \"gone\" { path = \"./skills/missing\" }\n}\n",
    )
    .unwrap();
    let out = w
        .pkg()
        .args(["repo", "inspect", w.fixture.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let broken = v["packages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "base-skills")
        .unwrap();
    assert!(broken["error"].is_string(), "{broken}");
    assert!(
        v["packages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["name"] == "rust-dev" && p["error"].is_null())
    );

    // Scaffold a package + items through the CLI, inspect sees them.
    w.pkg()
        .args([
            "repo",
            "add-package",
            "fresh",
            "--dir",
            w.fixture.to_str().unwrap(),
        ])
        .assert()
        .success();
    let pkg_dir = w.fixture.join("packages/fresh");
    w.pkg()
        .args([
            "package",
            "add",
            "skill",
            "greeter",
            "--dir",
            pkg_dir.to_str().unwrap(),
        ])
        .assert()
        .success();
    w.pkg()
        .args([
            "package",
            "add",
            "hook",
            "tidy",
            "--event",
            "post_tool",
            "--dir",
            pkg_dir.to_str().unwrap(),
        ])
        .assert()
        .success();
    let out = w
        .pkg()
        .args(["repo", "inspect", w.fixture.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let fresh = v["packages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "fresh")
        .unwrap();
    assert_eq!(fresh["skills"][0]["name"], "greeter");
    assert_eq!(fresh["hooks"][0]["event"], "post_tool");
}

#[test]
fn publish_round_trip_from_a_checkout() {
    let w = World::new();
    let base = w.home.parent().unwrap();

    // Bare origin + a working clone (the "draft" checkout).
    let origin = base.join("pub-origin.git");
    git(
        &w.fixture,
        &["clone", "--quiet", "--bare", ".", origin.to_str().unwrap()],
    );
    let draft = base.join("draft");
    git(
        origin.parent().unwrap(),
        &[
            "clone",
            "--quiet",
            origin.to_str().unwrap(),
            draft.to_str().unwrap(),
        ],
    );

    // Clean checkout refuses.
    w.pkg()
        .args(["package", "publish", "--dir", draft.to_str().unwrap()])
        .assert()
        .failure();

    // Author a change + a brand-new package via the authoring commands.
    std::fs::write(
        draft.join("packages/base-skills/skills/basics/SKILL.md"),
        "---\nname: basics\ndescription: better\n---\nBetter basics.\n",
    )
    .unwrap();
    w.pkg()
        .args([
            "repo",
            "add-package",
            "brand-new",
            "--dir",
            draft.to_str().unwrap(),
        ])
        .assert()
        .success();

    // Tagged repo: --bump none is refused (push would be invisible).
    let out = w
        .pkg()
        .args([
            "package",
            "publish",
            "--dir",
            draft.to_str().unwrap(),
            "--bump",
            "none",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("invisible"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // Dry run mutates nothing.
    w.pkg()
        .args([
            "package",
            "publish",
            "--dir",
            draft.to_str().unwrap(),
            "--dry-run",
        ])
        .assert()
        .success();
    let tags = Command::new("git")
        .arg("-C")
        .arg(&origin)
        .args(["tag", "--list"])
        .output()
        .unwrap();
    assert!(!String::from_utf8_lossy(&tags.stdout).contains("v1.2.1"));

    // Publish for real: bumps touched packages, tags v1.2.1, pushes.
    let out = w
        .pkg()
        .args([
            "package",
            "publish",
            "--dir",
            draft.to_str().unwrap(),
            "-m",
            "authored",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["tag"], "v1.2.1", "{v}");
    let names: Vec<&str> = v["packages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"base-skills"), "{names:?}");
    assert!(names.contains(&"brand-new"), "{names:?}");
    // rust-dev was untouched: no bump for it.
    assert!(!names.contains(&"rust-dev"), "{names:?}");
    assert_eq!(v["repo_manifest_changed"], true); // repo.wcl gained brand-new

    // Origin has the tag, the edit, and the bumped manifests.
    let show = |path: &str| {
        let out = Command::new("git")
            .arg("-C")
            .arg(&origin)
            .args(["show", &format!("v1.2.1:{path}")])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).to_string()
    };
    assert!(show("packages/base-skills/skills/basics/SKILL.md").contains("Better basics"));
    assert!(show("packages/base-skills/package.wcl").contains("\"1.0.1\""));
    assert!(show("packages/brand-new/package.wcl").contains("\"0.1.1\""));
    assert!(show("repo.wcl").contains("brand-new"));

    // A fresh install of the new package from the pushed tag works.
    w.pkg()
        .args(["repo", "add", &format!("file://{}", origin.display())])
        .assert()
        .success();
    let out = w.pkg().args(["search", "brand-new"]).output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).contains("brand-new"));
}
