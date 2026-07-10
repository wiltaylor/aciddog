---
name: verify
description: Runtime-verify aciddog-web changes by launching the bridge + vite dev server and driving the UI with playwright-cli. Use when confirming a change works in the running app (panes, tabs, terminals, layout).
---

# Verifying aciddog-web in the running app

## Launch

The bridge loads `.env` itself (forge-server uses dotenvy and searches parent
dirs), so `env -u FORGE_JWT_SECRET cargo run` from inside the repo does NOT
give you open mode — the login screen still appears and you won't know the
password. Run the built binary from a directory outside the repo instead:

```bash
cd aciddog-web/bridge && cargo build              # builds ../target/debug/aciddog-bridge
cd /tmp/some-dir && env -u FORGE_JWT_SECRET -u FORGE_AUTH_USERS -u FORGE_PORT \
  /path/to/aciddog/target/debug/aciddog-bridge    # open mode on 127.0.0.1:8787
cd aciddog-web && pnpm dev                        # vite on http://localhost:5175 (proxies /api)
```

Confirm open mode before driving: `curl -s :8787/api/health` → `auth_enabled: false`.
`GET /api/state` is the ground truth for tabs/panes/layouts — assert against it
after UI actions instead of screenshot-diffing.

## Drive

`playwright-cli open http://localhost:5175/`. Useful handles:

- Pane boxes carry `data-pane=<id>`; headers are `.pane-frame-head`, dividers
  `.grid-divider`; tabs carry `data-drop-tab=<id>`, the + button
  `data-drop-new-tab`.
- Get coordinates with `playwright-cli eval "() => ...getBoundingClientRect()"`,
  then drive drags as `mousemove → mousedown → mousemove (several steps, >5px
  to cross drag thresholds) → mouseup`. Screenshot mid-drag to capture
  previews/ghosts.
- Multiple PaneGrids stay mounted (one per tab, hidden) — scope queries to
  `[data-pane=…]` or the visible grid, or `.pane-frame-head` may match a
  hidden tab's pane at rect [0,0].
- Terminals are live PTYs: click the terminal, `playwright-cli type "echo
  marker-A"` + `press Enter` to plant scrollback markers that prove replay
  after a pane remount.

## Gotchas

- Divider ratio-drag commits (`POST /api/layout/ratio`) do not fire under
  synthetic drags (pre-existing: the divider DOM node is recreated by the
  first `previewRatio` tick, dropping pointer capture) — don't count a missing
  ratio POST as a regression of your change without checking against a clean
  tree (`git stash push -- aciddog-web/src/`).
