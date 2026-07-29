# aciddog-updater

The host-side sidecar that swaps the aciddog container onto a new image.

It exists for one reason: **the host docker socket must never be mounted into
the aciddog container.** Agents run in there with permissions skipped, and that
socket is root-equivalent on the host — handing it to them so that self-update
works would trade the whole machine for a convenience. So this process holds
the socket instead, runs in its own container next to the stack, and accepts
five narrow verbs over a shared unix socket:

| verb | what it does |
|---|---|
| `status` | what is pinned, staged and awaiting confirmation |
| `stage` | authorise a candidate reference, pull it, record the bridge's preflight verdict |
| `swap` | write the new pin into the deploy `.env` and recreate one service |
| `confirm` | the swapped-in bridge is healthy — keep it |
| `rollback` | restore the previous pin and recreate |

There is no shell verb, no path argument and no compose-file argument, and
every `docker` invocation is built from parsed parts rather than from
caller-supplied text. It is boring on purpose: the component that replaces
aciddog can never require a lockstep update of its own, so it is pinned
separately (`ACIDDOG_UPDATER_IMAGE_TAG`) and changes rarely.

## The three load-bearing properties

**The repository allowlist is the security boundary, not the socket.** A
component that will `docker compose up` an arbitrary image as root on the host
*is* root on the host — the image's entrypoint inherits `privileged: true` and
the host's `/dev/kvm` from the compose file. The socket and the admin token
decide *who may ask*; `ACIDDOG_UPDATER_ALLOW_REPOS` decides *what may run*.
Matching is on whole repository names, so `…/aciddog-web-evil` cannot ride in
on `…/aciddog-web` (`src/refs.rs`).

**The pin lives in the deploy `.env`.** Retagging an image locally is not
enough on its own: the `.env` is what survives a host reboot, and a reboot that
came back on the old image would silently undo a confirmed update. Repinning is
a surgical edit that preserves every comment and every secret in the file, with
a backup alongside (`src/deploy.rs`).

**The pending-swap deadline is persisted.** An updater restarted inside the
confirmation window must still revert an unconfirmed swap; an in-memory
countdown would let the auto-rollback guarantee evaporate silently, which is
the worst way for a safety net to fail (`src/state.rs`).

Two more details that are easy to get wrong: the recreate is scoped
(`up -d --no-deps <service>`), because an unscoped `up -d` would recreate the
updater itself mid-swap and take the rollback timer with it; and preflight is
the *bridge's* job, because it boots the candidate in the inner docker daemon,
which this process cannot see. `swap` refuses anything that was not staged with
a passing preflight.

## Running it

It is a compose service, not something you install on a dev box — see
`aciddog-web/deploy/docker-compose.yml`, added to the stack by
`just aciddog-web deploy-install && just aciddog-web deploy-up`. The image is
built from `aciddog-web/Dockerfile`'s `updater` target
(`just aciddog-web updater-image-build`).

Configuration is environment-only: `ACIDDOG_UPDATER_DEPLOY_DIR`, `_SERVICE`,
`_SOCKET`, `_ADMIN_TOKEN_FILE`, `_STATE_DIR`, `_ALLOW_REPOS`, `_CONFIRM_SECS`,
`_SOCKET_UID`/`_GID`. `aciddog-updater status --deploy-dir <dir>` prints the
current state as JSON for host-side debugging.

The user-facing surface is the aciddog bridge: Settings → Update, or
`aciddog update`. See `aciddog-web/CLAUDE.md` for the whole flow.
