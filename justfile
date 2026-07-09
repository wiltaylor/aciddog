# Workspace root justfile. The two subprojects are loaded as modules, so their
# recipes are reachable as `just aicore <recipe>` and `just aciddog-web <recipe>`
# (e.g. `just aicore test`, `just aciddog-web check`).

mod aicore
mod aciddog-web

[private]
default:
	@just --list

# --- workspace-wide aggregates -------------------------------------------

# Run every project's full check gate
check:
	just aicore check
	just aciddog-web check

# Run every project's tests
test:
	just aicore test
	just aciddog-web test
