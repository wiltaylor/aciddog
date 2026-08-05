# Workspace root justfile.
#
# Flat, not modular. The old tree loaded each crate as a `mod` with its own
# justfile, which was worth it when the crates diverged — a frontend build here,
# a container there. These eight are all plain Rust and there is nothing yet to
# diverge about, so one file says it once. Give a crate its own justfile when it
# genuinely needs one, not on principle.

[default, private]
main:
	@just --list

# Format every crate
[group('quality')]
fmt:
	cargo fmt --all

# Run the full gate: formatting, lints, tests
[group('quality')]
check: && test
	cargo fmt --all --check
	cargo clippy --workspace --all-targets -- -D warnings

# Run every crate's tests
[group('test')]
test:
	cargo test --workspace
