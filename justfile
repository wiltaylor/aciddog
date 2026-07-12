# Workspace root justfile. Each subproject is loaded as a module, so its
# recipes are reachable as `just <project> <recipe>`
# (e.g. `just aciddog-run test`, `just aciddog-pkg check`, `just aciddog-web check`).

mod aciddog-run
mod aciddog-pkg
mod aciddog-subman
mod aciddog-task
mod aciddog-memory
mod aciddog-web

[private]
default:
	@just --list

# --- workspace-wide aggregates -------------------------------------------

# Run every project's full check gate
check:
	just aciddog-run check
	just aciddog-pkg check
	just aciddog-subman check
	just aciddog-task check
	just aciddog-memory check
	just aciddog-web check

# Run every project's tests
test:
	just aciddog-run test
	just aciddog-pkg test
	just aciddog-subman test
	just aciddog-task test
	just aciddog-memory test
	just aciddog-web test
