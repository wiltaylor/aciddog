# aciddog-merge

Shared library (used by [`aciddog-pkg`](../aciddog-pkg) and
[`aciddog-subman`](../aciddog-subman)) for format-aware settings merging —
JSON, TOML, and YAML — with a **three-way guard**: each leaf write is
recorded so a later update/undeploy can distinguish "still what we wrote"
(safe to replace/remove) from "user edited it" (keep theirs, warn, require
`--force`).

Arrays whose object elements carry an `_aicore` marker key merge by
*appending* (replacing same-marker entries) — used for Claude's
`hooks.<Event>` arrays, where clobbering user hooks would be hostile.

See the module docs in [`src/lib.rs`](src/lib.rs) for the API
(`merge_settings`, `remove_settings`, `parse_to_value`, …); the unit tests
there double as usage examples. Not published — a workspace-internal crate.
