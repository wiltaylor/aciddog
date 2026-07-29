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

# Fail if any workflow checks forge out without the .forge-rev pin
[group('forge')]
forge-pin-audit:
	@{{ forge_rev_sh }} audit-workflows

# Test the forge-rev tooling (throwaway local repo, no network)
[group('forge')]
forge-rev-test:
	@{{ forge_rev_test_sh }}

# --- workspace-wide aggregates -------------------------------------------

# Run every project's full check gate
[group('quality')]
check: forge-rev-test forge-pin-audit aciddog-run::check aciddog-pkg::check aciddog-subman::check aciddog-task::check aciddog-memory::check aciddog-merge::check aciddog-common::check aciddog-remote-control::check aciddog-web::check aciddog-cli::check

# Run every project's tests
[group('test')]
test: forge-rev-test forge-pin-audit aciddog-run::test aciddog-pkg::test aciddog-subman::test aciddog-task::test aciddog-memory::test aciddog-merge::test aciddog-common::test aciddog-remote-control::test aciddog-web::test aciddog-cli::test
