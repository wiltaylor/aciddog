# aciddog-subman

AI subscription manager: multiple accounts per provider (**Claude, GitHub
Copilot, OpenAI/Codex, z.ai**), credential switching, isolated per-account
sessions, and usage reporting. All configuration is
[WCL](https://github.com/wiltaylor/wcl).

> Harness install/update and package deployment live in the sibling
> [`aciddog-pkg`](../aciddog-pkg) tool; running harness sessions is
> [`aciddog-run`](../aciddog-run)'s job (`--subscription` uses this tool
> under the hood).

## Usage

```sh
aciddog-subman login claude --name work     # provider's own login flow
aciddog-subman login zai --api-key -        # keyless provider: key from stdin
aciddog-subman import claude personal       # adopt the current live login
aciddog-subman list                         # accounts (all providers)
aciddog-subman switch claude personal       # swap credential files in place
aciddog-subman active                       # active account per provider
aciddog-subman usage                        # remaining quota, active accounts
aciddog-subman usage claude --name work     # a parked account (snapshot tokens)
aciddog-subman models claude work --discover  # scrape the harness's /model picker
aciddog-subman rename claude old new
aciddog-subman remove claude old
```

Read commands (`list`, `active`, `usage`, `models`) accept `--json`.

## How it works

Accounts are **snapshots of the harness's own credential files**. `switch`
copies them in and out of the live home locations, syncing the live files
back into the outgoing account's snapshot first, so tokens the harness
refreshed while an account was active are never lost. A live harness session
could race the swap; `switch --strict` fails instead of warning.

**Concurrent sessions** don't need the global switch at all:

```sh
aciddog-subman materialize claude work --dir /tmp/claude-work
aciddog-subman collect claude work --dir /tmp/claude-work   # after the session
```

`materialize` (claude/openai) builds a private config workspace — a symlink
farm over the real config dir plus real 0600 copies of the account's
credential files — and prints the env var that points the harness at it. The
global active pointer is untouched, so any number of sessions can run any mix
of accounts at once. `collect` copies refreshed credentials back into the
snapshot (and into the live home copy when the account is the active one).
When aciddog-pkg has deployed a per-subscription package overlay for the
(harness, account) pair, the farm is the union of both trees.

## Store layout & security

- `~/.local/share/aciddog-subman/` (0700):
  - `state.json` — active-account pointer per provider;
  - `store/<provider>/<name>/` — `meta.json` (name, label, plan, models —
    no secrets) + `files/` (the credential snapshot, 0600, mirroring the
    home-relative layout);
  - `.lock` — every mutation takes an exclusive flock; subman is invoked
    concurrently (the aciddog-web bridge, `aciddog-run --subscription`, the
    user's shell).
- Secrets never appear in argv, URLs, or logs; account names are validated
  kebab-case (no leading `-`, no path separators).
- Every path honours an `ACIDDOG_SUBMAN_*` env override so tests can point
  the whole tool at a temp tree. The two sibling binaries subman shells out to
  are overridable the same way: `ACIDDOG_SUBMAN_RUN_BIN` (aciddog-run, model
  discovery) and `ACIDDOG_SUBMAN_PKG_BIN` (aciddog-pkg, per-subscription
  package purge on `remove`).

## Configuration

`~/.config/aciddog-subman/config.wcl` (entirely optional). Overrides exist
because both the login commands and the usage endpoints are provider-owned
surfaces that can change out from under us:

```wcl
provider "claude" {
  login_cmd = "claude /login"
  usage_url = "https://api.anthropic.com/api/oauth/usage"
}
```

## Development

```sh
cargo test    # unit + e2e (fake-home fixtures; no network)
```
