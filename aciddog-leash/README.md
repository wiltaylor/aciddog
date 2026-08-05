# `ai-leash` — remote control

Reach another machine: run commands, read and write files, drive its screen, and
elevate where a task needs it. A **capability tool** — it ships both an
agent-usable CLI and a toolbox provider adapter, and works fully through either.

**Design:** [`docs/design/leash.md`](../docs/design/leash.md) — not yet written.

## What it is not

- **Not a drop-in for the tool signatures models already expect.** It cannot be.
  Every signature a model is trained on — `bash_20250124`, the text editor
  tools, `computer_20251124` — assumes a local, single, always-there machine,
  and **none of them has a target parameter**. Matching them exactly would leave
  no way to say *which* machine. The design chooses its deviation deliberately.
- **Not an SSH wrapper with a nicer name.** Elevation, computer use and a
  file-edit protocol that survives a network in the middle are not things ssh
  gives you.
- **Not toolbox-only.** The adapter is one of two front doors, not the tool.
