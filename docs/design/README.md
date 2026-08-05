# Design docs

One doc per tool. **Reaching the end of [the map](https://github.com/wiltaylor/aciddog/issues/42)
means all eight are complete** — someone can pick up any one of them and start
implementing without further design conversation. Nothing is built until then.

Every doc fills exactly the six sections in [`TEMPLATE.md`](TEMPLATE.md).

| Doc | Tool | State |
|---|---|---|
| [`handler.md`](handler.md) | `ai-handler` — agent runner | three facet tickets open |
| [`muzzle.md`](muzzle.md) | `ai-muzzle` — toolbox | two facet tickets open |
| [`fetch.md`](fetch.md) | `ai-fetch` — package manager | one facet ticket open, rest is fog |
| [`kennel.md`](kennel.md) | `ai-kennel` — orchestrator | fog; graduates after the runner's lifecycle facet |
| [`track.md`](track.md) | `ai-track` — task manager | fog |
| [`leash.md`](leash.md) | `ai-leash` — remote control | fog; graduates after the toolbox provider protocol |
| [`recall.md`](recall.md) | `ai-recall` — memory | fog; graduates alongside the toolbox provider protocol |
| [`core.md`](core.md) | `aciddog-core` — shared harness library | one ticket open |

## How the docs get written

Each is filled by design sessions working tickets on the map, not in one sitting.
Where a tool needs several sessions the tickets cut it **by facet**, and the doc
is not done until every facet ticket closes.

**No v1/v2 slicing.** Each tool is designed *completely* in its doc. v2 comes
from real use revealing a new feature, never from deliberately deferring design
now. A doc's **Open questions** section is for things that genuinely cannot be
answered until the tool has been used — not a parking lot.

The harness facts these designs rest on are in [`../research/`](../research/),
indexed by which tools each finding binds. Cite them rather than re-deriving
them; all six were probed live.
