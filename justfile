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
# Ephemeral environment daemon (docker + vmlab)
mod aciddog-env
# Local AI model management daemon (targets, OCI pulls, compose runners)
mod aciddog-model
# Browser workspace (SolidJS frontend + Rust bridge)
mod aciddog-web
# Umbrella agent-control CLI (HTTP client of the web bridge)
mod aciddog-cli

[default, private]
main:
	@just --list

# --- workspace-wide aggregates -------------------------------------------

# Run every project's full check gate
[group('quality')]
check: aciddog-run::check aciddog-pkg::check aciddog-subman::check aciddog-task::check aciddog-memory::check aciddog-merge::check aciddog-common::check aciddog-remote-control::check aciddog-env::check aciddog-model::check aciddog-web::check aciddog-cli::check

# Run every project's tests
[group('test')]
test: aciddog-run::test aciddog-pkg::test aciddog-subman::test aciddog-task::test aciddog-memory::test aciddog-merge::test aciddog-common::test aciddog-remote-control::test aciddog-env::test aciddog-model::test aciddog-web::test aciddog-cli::test
