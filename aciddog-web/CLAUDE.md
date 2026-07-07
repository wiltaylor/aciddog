# CLAUDE.md

Project context for Claude Code.

## What this is

**web-herdr** is a browser UI for **herdr** — the terminal-native agent
multiplexer (`herdr` binary; home `https://herdr.dev`). The goal is to view and
drive herdr's workspaces, tabs, panes, and agents from a web page.

This repo was scaffolded from the **meta** manager instance. The stack and the
Forge design system are already wired; the app is not yet connected to herdr.

## Stack

- SolidJS + Vite + TypeScript. Entry `src/index.tsx` → `src/App.tsx`.
- **Forge design system** in `src/forge/` (`colors_and_type.css`, `console.css`,
  `ui.jsx`). These mirror the meta repo's `forge-design` skill — treat them as
  read-only and re-sync from that skill rather than editing in place. New CSS
  goes in a project-owned `src/forge/custom.css` imported after `console.css`;
  new components go in `src/components/`.
- Icons: `lucide-solid` (16px, 1.5px stroke, `currentColor`).
- Solid rules: never destructure props; `class`/`classList`; `<Show>`/`<For>`;
  inputs fire `onInput`. Dark by default; honor `prefers-color-scheme`.

## The herdr interface (the work to be done)

herdr is controlled over a **local unix socket** via its CLI (`herdr workspace
list`, `herdr tab list`, `herdr pane list`, `herdr pane read`, `herdr wait …`)
and a documented **socket API**: https://herdr.dev/docs/socket-api/.

Browsers can't reach a unix socket directly, so the plan is:

1. A small **backend bridge** (own process) that speaks the herdr socket API and
   exposes it as HTTP/JSON (and likely WebSocket/SSE for live pane output).
2. Vite proxies `/api` → that bridge (`vite.config.ts`, proxy block is stubbed).
3. The Solid app replaces the placeholders in `App.tsx` with live workspace /
   tab / pane / agent state, and adds pane-output streaming.

Decide the bridge language with the user before building it. Read the socket API
docs first.

## Conventions

- **just** — command runner (`just dev`, `just build`). Add recipes to the
  `justfile`.
- Keep `README.md` user-facing and this file Claude-facing.
- Trunk-based: commit to `main`, no branches/PRs unless asked.
