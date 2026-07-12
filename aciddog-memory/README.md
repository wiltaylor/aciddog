# aciddog-memory

`aciddog-memory` is aciddog's local graph-memory daemon. Each vault is a separate
SQLite database with named nodes, typed directed links, FTS5 search, and locally
generated semantic vectors. Agent access is enforced by daemon-issued capability
tokens rather than agent-provided identity flags.

```sh
aciddog-memory service install
aciddog-memory vault create shared
aciddog-memory session issue helper my-workspace --grant global/shared=write

# Agent sessions receive ACIDDOG_MEMORY_TOKEN automatically:
aciddog-memory access
aciddog-memory memory add shared conventions --content 'Use cargo nextest.'
aciddog-memory memory add shared rationale --content 'Keeps test output concise.'
aciddog-memory link add shared conventions explained-by rationale
aciddog-memory traverse shared conventions --depth 2
aciddog-memory search 'how should tests run?'
```

The local `AllMiniLML6V2` model downloads once into the XDG data directory on
first daemon startup. `aciddog-memory model download` can prepare it explicitly.
