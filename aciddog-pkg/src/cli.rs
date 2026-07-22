use std::path::PathBuf;

use clap::{Parser, Subcommand};

#[derive(Parser, Debug)]
#[command(
    name = "aciddog-pkg",
    version,
    about = "Core-package and harness manager for the aciddog agent tooling"
)]
pub struct Cli {
    /// Path to config file (default: ~/.config/aciddog-pkg/config.wcl)
    #[arg(long, global = true)]
    pub config: Option<PathBuf>,

    /// Emit machine-readable JSON (harness list, repo list/inspect, search,
    /// info, list, status, sub list, package publish)
    #[arg(long, global = true)]
    pub json: bool,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Install, update or list the harness CLIs themselves
    #[command(subcommand)]
    Harness(HarnessCmd),

    /// Manage package repositories
    #[command(subcommand)]
    Repo(RepoCmd),
    /// Search packages across repositories
    Search { term: String },
    /// Show package details and per-harness deploy summary
    Info { package: String },
    /// List installed packages (or available with --available)
    List {
        #[arg(long)]
        available: bool,
        #[arg(long, value_parser = ["user", "project", "sub"])]
        scope: Option<String>,
        /// With --scope sub: the pair's harness
        #[arg(long = "harness")]
        harnesses: Vec<String>,
        /// With --scope sub: the pair's subscription account
        #[arg(long)]
        account: Option<String>,
    },
    /// Install a package (and deploy it unless --no-deploy)
    Install {
        /// Package name, optionally repo-qualified and versioned: [repo/]name[@tag]
        package: String,
        #[arg(long, value_parser = ["user", "project", "sub"], default_value = "user")]
        scope: String,
        /// Restrict to specific harnesses (with --scope sub: exactly one,
        /// the pair's harness)
        #[arg(long = "harness")]
        harnesses: Vec<String>,
        /// With --scope sub: the pair's subscription account
        #[arg(long)]
        account: Option<String>,
        #[arg(long)]
        no_deploy: bool,
        /// Project scope: skip adding deployed paths to the repo's git
        /// info/exclude
        #[arg(long)]
        no_git_exclude: bool,
    },
    /// Remove a package (undeploy + drop from store and lockfile)
    Remove {
        package: String,
        /// Leave deployed files in place
        #[arg(long)]
        keep_files: bool,
        #[arg(long, value_parser = ["user", "project", "sub"])]
        scope: Option<String>,
        /// With --scope sub: the pair's harness
        #[arg(long = "harness")]
        harnesses: Vec<String>,
        /// With --scope sub: the pair's subscription account
        #[arg(long)]
        account: Option<String>,
    },
    /// Update installed packages to the newest matching versions
    Update {
        packages: Vec<String>,
        #[arg(long)]
        dry_run: bool,
        /// Project scope: skip adding deployed paths to the repo's git
        /// info/exclude
        #[arg(long)]
        no_git_exclude: bool,
        /// Default: project when the cwd has .aciddog-pkg/, else user
        #[arg(long, value_parser = ["user", "project", "sub"])]
        scope: Option<String>,
        /// With --scope sub: the pair's harness
        #[arg(long = "harness")]
        harnesses: Vec<String>,
        /// With --scope sub: the pair's subscription account
        #[arg(long)]
        account: Option<String>,
    },
    /// Deploy installed packages into harnesses
    Deploy {
        packages: Vec<String>,
        #[arg(long = "harness")]
        harnesses: Vec<String>,
        #[arg(long, value_parser = ["user", "project", "sub"], default_value = "user")]
        scope: String,
        /// With --scope sub: the pair's subscription account
        #[arg(long)]
        account: Option<String>,
        #[arg(long)]
        dry_run: bool,
        /// Treat skipped (unsupported) components as errors
        #[arg(long)]
        strict: bool,
        /// Overwrite files/settings the user has edited since deploy
        #[arg(long)]
        force: bool,
        /// Project scope: skip adding deployed paths to the repo's git
        /// info/exclude
        #[arg(long)]
        no_git_exclude: bool,
    },
    /// Undeploy packages from harnesses
    Undeploy {
        packages: Vec<String>,
        #[arg(long = "harness")]
        harnesses: Vec<String>,
        #[arg(long)]
        force: bool,
        /// Default: project when the cwd has .aciddog-pkg/, else user
        #[arg(long, value_parser = ["user", "project", "sub"])]
        scope: Option<String>,
        /// With --scope sub: the pair's subscription account
        #[arg(long)]
        account: Option<String>,
    },
    /// Report local modifications to deployed packages (drift vs the
    /// recorded deploy hashes)
    Status {
        packages: Vec<String>,
        /// Default: project when the cwd has .aciddog-pkg/, else user
        #[arg(long, value_parser = ["user", "project", "sub"])]
        scope: Option<String>,
        /// With --scope sub: the pair's harness
        #[arg(long = "harness")]
        harnesses: Vec<String>,
        /// With --scope sub: the pair's subscription account
        #[arg(long)]
        account: Option<String>,
    },
    /// Push a deployed package's local modifications back to its source repo
    /// (copy files upstream, bump the version, commit, tag, push, re-lock)
    Promote {
        package: String,
        #[arg(long, value_parser = ["patch", "minor", "major", "none"], default_value = "patch")]
        bump: String,
        /// Commit message (default: a generated summary)
        #[arg(long, short = 'm', allow_hyphen_values = true)]
        message: Option<String>,
        /// Show what would be pushed without committing anything
        #[arg(long)]
        dry_run: bool,
        /// Promote even when upstream gained a newer resolvable revision
        #[arg(long)]
        stale_ok: bool,
        /// Default: project when the cwd has .aciddog-pkg/, else user
        #[arg(long, value_parser = ["user", "project", "sub"])]
        scope: Option<String>,
        /// With --scope sub: the pair's harness
        #[arg(long = "harness")]
        harnesses: Vec<String>,
        /// With --scope sub: the pair's subscription account
        #[arg(long)]
        account: Option<String>,
    },
    /// Make the scope's installed+deployed packages exactly match SPECS
    /// (installs missing, updates out-of-date, removes extras)
    Sync {
        /// Desired packages: [repo/]name[@tag]
        specs: Vec<String>,
        /// Default: project when the cwd has .aciddog-pkg/, else user
        #[arg(long, value_parser = ["user", "project", "sub"])]
        scope: Option<String>,
        #[arg(long = "harness")]
        harnesses: Vec<String>,
        /// With --scope sub: the pair's subscription account
        #[arg(long)]
        account: Option<String>,
        #[arg(long)]
        dry_run: bool,
        /// Allow an empty SPECS list (removes every package at the scope)
        #[arg(long)]
        empty_ok: bool,
        /// Project scope: skip adding deployed paths to the repo's git
        /// info/exclude
        #[arg(long)]
        no_git_exclude: bool,
    },
    /// Per-subscription package targets (harness + account overlays)
    #[command(subcommand)]
    Sub(SubCmd),
    /// Manage profiles (named sets of packages)
    #[command(subcommand)]
    Profile(ProfileCmd),
    /// Check environment health: harnesses, git, deploy drift
    Doctor {
        /// Print the capability matrix
        #[arg(long)]
        matrix: bool,
    },
    /// Package authoring helpers
    #[command(subcommand)]
    Package(PackageCmd),
}

#[derive(Subcommand, Debug)]
pub enum HarnessCmd {
    /// Install a harness CLI (claude, codex, copilot, pi, omp)
    Install {
        harness: String,
        /// Print the command without running it
        #[arg(long)]
        dry_run: bool,
        /// Skip the automatic post-install tool discovery
        #[arg(long)]
        no_discover: bool,
    },
    /// Update harness CLIs (default: every detected harness)
    Update {
        harnesses: Vec<String>,
        /// Print the commands without running them
        #[arg(long)]
        dry_run: bool,
        /// Skip the automatic post-update tool discovery
        #[arg(long)]
        no_discover: bool,
    },
    /// List harnesses with detection status and versions
    List,
    /// Print the per-harness toggleable-tool catalog (cached discovery when
    /// available, static fallback; no binary probing)
    Tools {
        /// Probe harnesses at runtime (spawns each CLI headless on a cheap
        /// model; needs the harness to be logged in) and cache the result
        #[arg(long)]
        discover: bool,
        /// With --discover: restrict to one harness (default: every
        /// detected harness)
        harness: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum SubCmd {
    /// List (harness, account) pairs with per-subscription packages
    List,
    /// Delete a pair's overlay dir, lockfile and deploy state
    Purge { harness: String, account: String },
}

#[derive(Subcommand, Debug)]
pub enum RepoCmd {
    /// Add a git-hosted package repository
    Add {
        url: String,
        #[arg(long)]
        name: Option<String>,
        /// Mark the repo read-only: it cannot be removed, repointed, or
        /// pushed to (used for the container's built-in repo)
        #[arg(long)]
        readonly: bool,
    },
    /// Remove a repository
    Remove { name: String },
    /// List configured repositories
    List,
    /// Fetch latest manifests for all repositories
    Refresh,
    /// Dump a repo checkout's full authoring tree (repo.wcl + every
    /// package manifest); broken packages carry an error instead of failing
    Inspect {
        #[arg(default_value = ".")]
        path: PathBuf,
    },
    /// Scaffold a new package inside a repo checkout and register it in
    /// repo.wcl (default location: ./packages/<name>)
    AddPackage {
        name: String,
        /// The repo checkout (must contain repo.wcl)
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        /// Package directory relative to the checkout root
        #[arg(long)]
        path: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum ProfileCmd {
    /// List profiles
    List,
    /// Show a profile's packages and targets
    Show { name: String },
    /// Install + deploy every package in the profile
    Apply {
        name: String,
        #[arg(long, value_parser = ["user", "project"])]
        scope: Option<String>,
        #[arg(long)]
        dry_run: bool,
    },
    /// Undeploy the profile's packages (unless still required elsewhere)
    Remove { name: String },
}

#[derive(Subcommand, Debug)]
pub enum PackageCmd {
    /// Scaffold a new package directory
    New { name: String },
    /// Validate a package manifest and referenced files
    Lint {
        #[arg(default_value = ".")]
        path: PathBuf,
    },
    /// Publish a repo checkout's local edits: lint, version-bump + tag when
    /// the repo uses semver tags, commit, push
    Publish {
        /// The repo checkout (must contain repo.wcl)
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        /// Commit message (default: a generated summary)
        #[arg(long, short = 'm', allow_hyphen_values = true)]
        message: Option<String>,
        #[arg(long, value_parser = ["patch", "minor", "major", "none"], default_value = "patch")]
        bump: String,
        /// Report what would be pushed without changing anything
        #[arg(long)]
        dry_run: bool,
    },
    /// Scaffold an item into a package and register it in package.wcl.
    /// `settings <harness>` adds a per-harness config fragment (merged into
    /// the harness's settings file on deploy); mcps stay manifest-only.
    Add {
        #[arg(value_parser = ["skill", "agent", "command", "hook", "settings"])]
        kind: String,
        /// Item name; for settings: the harness (claude, codex, ...)
        name: String,
        /// The package directory (must contain package.wcl)
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        /// Hook event (hooks only)
        #[arg(long, default_value = "stop")]
        event: String,
        /// Settings scope (settings only)
        #[arg(long, value_parser = ["any", "user", "project", "sub"], default_value = "any")]
        scope: String,
    },
}
