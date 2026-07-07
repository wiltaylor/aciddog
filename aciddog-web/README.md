# web-herdr

A browser UI for [herdr](https://herdr.dev) — the terminal-native agent
multiplexer. View and control workspaces, tabs, panes, and agents from a web
page instead of (or alongside) the TUI.

## Status

Scaffold. The SolidJS front-end and the Forge design system are wired up; it
does not yet talk to herdr. See `CLAUDE.md` for the plan.

## Stack

- [SolidJS](https://www.solidjs.com/) + [Vite](https://vite.dev/) + TypeScript
- [Forge design system](../meta/.claude/skills/forge-design) (dark-default,
  dense, technical) — assets in `src/forge/`
- `lucide-solid` icons

## Develop

```sh
npm install
npm run dev      # http://localhost:5175
```

Or with `just`:

```sh
just dev
```

## Layout

```
src/
  index.tsx          app entry — imports Forge CSS, mounts App
  App.tsx            app shell (topbar / sidebar / main)
  components/        app-specific components
  forge/             Forge design system assets (do not edit; re-synced)
```
