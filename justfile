# Workspace root justfile. Each subproject is loaded as a module, so its
# recipes are reachable as `just <project> <recipe>`
# (e.g. `just aciddog-run test`, `just aciddog-pkg check`, `just aciddog-web check`).

# Agent harness runner (PTY + JSON-RPC socket API)
mod aciddog-run
# Core-package and harness manager
mod aciddog-pkg
# AI subscription account manager
mod aciddog-subman
# Kanban task daemon
mod aciddog-task
# Graph-memory daemon
mod aciddog-memory
# Shared settings-merge library
mod aciddog-merge
# Shared dirs/WCL helper library
mod aciddog-common
# Encrypted remote endpoint/SSH session broker
mod aciddog-remote-control
# Host-side self-update sidecar (swaps the aciddog container)
mod aciddog-updater
# Browser workspace (SolidJS frontend + Rust bridge)
mod aciddog-web
# Umbrella agent-control CLI (HTTP client of the web bridge)
mod aciddog-cli

[default, private]
main:
	@just --list

# --- forge revision pin ---------------------------------------------------
# The forge framework is a SIBLING checkout reached by relative path (pnpm
# `link:`, Cargo `path`), so nothing in the dependency graph carries a
# revision. `.forge-rev` is the single source of truth for which forge commit
# this tree builds against; CI checks forge out at exactly that SHA.
#
# `forge-pin-audit` is what keeps that true as jobs are added: it fails if any
# workflow checks forge out without taking its ref from the pin. Git cannot see
# that class of mistake — a new job with an unpinned checkout rebases cleanly
# past a branch that pinned everything else.
#
# `forge-guard-install` covers the other end: ONE forge checkout is shared by
# every worktree on the machine, so a single commit made in it strands the whole
# pool off the pin. The guard is a `reference-transaction` hook that refuses to
# point that checkout at an unpublished commit; `forge-sync` installs it and
# `forge-check` verifies it.

forge_rev_sh := justfile_directory() / "scripts/forge-rev.sh"
forge_rev_test_sh := justfile_directory() / "scripts/forge-rev.test.sh"

# Print the pinned forge revision (.forge-rev)
[group('forge')]
forge-rev:
	@{{ forge_rev_sh }} read

# Fail if the sibling forge checkout is not at the pinned revision
[group('forge')]
forge-check:
	@{{ forge_rev_sh }} check

# Move the sibling forge checkout onto the pinned revision (shared by all worktrees)
[group('forge')]
forge-sync:
	@{{ forge_rev_sh }} sync

# Repoint .forge-rev at a published forge commit, then commit the change
[group('forge')]
forge-bump rev='main':
	@{{ forge_rev_sh }} bump {{ rev }}

# Install (or repair) the guard that keeps commits out of the shared forge checkout
[group('forge')]
forge-guard-install:
	@{{ forge_rev_sh }} guard install

# Fail if the shared forge checkout's commit guard is missing or modified
[group('forge')]
forge-guard-check:
	@{{ forge_rev_sh }} guard check

# Fail if any workflow checks forge out without the .forge-rev pin
[group('forge')]
forge-pin-audit:
	@{{ forge_rev_sh }} audit-workflows

# Test the forge-rev tooling (throwaway local repo, no network)
[group('forge')]
forge-rev-test:
	@{{ forge_rev_test_sh }}

# --- Rust toolchain pin ---------------------------------------------------
# The agent image installs Fedora's rust/cargo/rustfmt/clippy, so agents lint
# at whatever fedora:42 ships. CI used to install `@stable`, which floats on
# the newest release, and clippy gains lints every version — so code an agent
# had proved clean could still redden CI. `.rust-rev` names the one version
# both sides use.
#
# `rust-check` is what keeps the two in step from this end: it fails the gate
# the moment the local toolchain leaves the pin. The Dockerfile runs the same
# comparison at build time, but that workflow only runs on push to main, so it
# fires after the merge.

rust_rev_sh := justfile_directory() / "scripts/rust-rev.sh"
rust_rev_test_sh := justfile_directory() / "scripts/rust-rev.test.sh"

# Print the pinned Rust toolchain version (.rust-rev)
[group('rust')]
rust-rev:
	@{{ rust_rev_sh }} read

# Fail if the local toolchain is not the version CI installs
[group('rust')]
rust-check:
	@{{ rust_rev_sh }} check

# Repoint .rust-rev at a toolchain version (default: the local rustc)
[group('rust')]
rust-bump version='':
	@{{ rust_rev_sh }} bump {{ version }}

# Fail if any workflow installs a toolchain without the .rust-rev pin
[group('rust')]
rust-pin-audit:
	@{{ rust_rev_sh }} check-workflows

# Test the rust-rev tooling (throwaway fixtures, no network)
[group('rust')]
rust-rev-test:
	@{{ rust_rev_test_sh }}

# --- container publish gate -----------------------------------------------
# The image build used to be its own workflow, triggered by the same push as CI
# and depending on nothing in it, so a red commit still published `latest` — the
# tag the deploy path takes by default. Both publish jobs now live in ci.yml
# behind `needs:` on every gate job there, which makes the gate exactly as
# complete as that list. `publish-gate-audit` is what keeps the list honest: a
# job added later and not added to `needs:` sits outside the gate, and git sees
# no conflict in that.

publish_gate_sh := justfile_directory() / "scripts/publish-gate.sh"
publish_gate_test_sh := justfile_directory() / "scripts/publish-gate.test.sh"

# Fail if any job that pushes an image is not gated on every job in ci.yml
[group('ci')]
publish-gate-audit:
	@{{ publish_gate_sh }} check-workflows

# Test the publish-gate tooling (synthetic workflows, no network)
[group('ci')]
publish-gate-test:
	@{{ publish_gate_test_sh }}

# --- workspace-wide aggregates -------------------------------------------

# `rust-check` sits at the front of the gate deliberately: every project's
# check opens with `cargo fmt --check` / `cargo clippy`, and a toolchain off
# the pin makes each of those results stop predicting CI. Better to say so
# once, here, than to let a clean run mean less than it looks like it means.

# Run every project's full check gate
[group('quality')]
check: forge-rev-test forge-pin-audit rust-rev-test rust-pin-audit publish-gate-test publish-gate-audit rust-check aciddog-run::check aciddog-pkg::check aciddog-subman::check aciddog-task::check aciddog-memory::check aciddog-merge::check aciddog-common::check aciddog-remote-control::check aciddog-updater::check aciddog-web::check aciddog-cli::check

# Run every project's tests
[group('test')]
test: forge-rev-test forge-pin-audit rust-rev-test rust-pin-audit publish-gate-test publish-gate-audit aciddog-run::test aciddog-pkg::test aciddog-subman::test aciddog-task::test aciddog-memory::test aciddog-merge::test aciddog-common::test aciddog-remote-control::test aciddog-updater::test aciddog-web::test aciddog-cli::test
