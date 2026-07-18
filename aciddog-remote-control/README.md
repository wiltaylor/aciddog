# aciddog-remote-control

Encrypted, capability-scoped remote PTY sessions for aciddog agents. The same
binary runs the container daemon, Linux/Windows native endpoints, and the
agent-facing CLI. Machines that cannot run an endpoint can be registered over
SSH; their credentials remain encrypted in the daemon.

## Daemon setup

The daemon requires a 32-byte master key before it will create its Noise
identity, pair endpoints, or store SSH credentials:

```sh
export ACIDDOG_REMOTE_MASTER_KEY_FILE=/run/secrets/aciddog-remote-key
aciddog-remote-control daemon
```

The key file may contain 32 raw bytes or their base64 encoding. Alternatively,
set `ACIDDOG_REMOTE_MASTER_KEY` to the base64 value. Without a key the daemon
intentionally remains available in a locked/readiness-only state.

The web UI's Settings → Remote control page creates ten-minute, single-use
pairing codes and approves the endpoint fingerprint. On the remote machine:

```sh
aciddog-remote-control endpoint pair '<code>' --name build-host
aciddog-remote-control endpoint connect
```

For networks where aciddog must initiate the connection, pair once, then run
`endpoint listen --addr 0.0.0.0:8791` remotely and use **Connect out** in the
machine row.

## Onboarding a new machine

The bridge serves per-arch **static musl endpoint binaries** (x86_64 and
aarch64 — e.g. a DGX Spark) at
`GET /api/remote-control/endpoint-binary/{arch}?code=<pairing-code>`. The
route is gated on a live pairing code (checked without consuming it), so the
one-liner the UI shows next to a fresh pairing code works on a machine with
nothing but `curl`:

```sh
sh -c 'curl -fsSL "https://<bridge>/api/remote-control/endpoint-binary/$(uname -m)?code=<CODE>" \
  -o aciddog-remote-control && chmod +x aciddog-remote-control \
  && ./aciddog-remote-control endpoint pair "<CODE>" --name "$(hostname)" \
  && sudo ./aciddog-remote-control endpoint install-service'
```

`endpoint install-service` copies the running binary to a stable path
(`/usr/local/bin` as root, else `~/.local/bin`), writes a systemd unit that
runs `endpoint connect` with `Restart=always`, and enables it immediately.
Run it under `sudo` for a system service (the unit still connects as the
invoking user, whose home holds the pairing config), or without for a user
service (then `loginctl enable-linger` keeps it running without a login
session). Without systemd it leaves the copied binary in place and tells you
to run `endpoint connect` under your own supervisor.

The web UI can also **push-install over SSH**: given a host, username and
password (plus a probed-and-confirmed host key), the daemon opens a one-shot
SSH session, runs the same download → pair → install-service flow remotely,
and auto-approves the endpoint. The password is passed via `SSH_ASKPASS`,
never argv, and is not stored.

The per-arch binaries are built with `cargo-zigbuild`
(`just aciddog-remote-control endpoint-cross-build` in dev; the aciddog-web
Docker build produces and ships them at
`/usr/local/share/aciddog/endpoint/{x86_64,aarch64}/`, override the directory
with `HERDR_WEB_ENDPOINT_BIN_DIR`).

## Agent CLI

The bridge injects an opaque `ACIDDOG_REMOTE_TOKEN` only into agent definitions
that have remote grants:

```sh
aciddog-remote-control machines --json
aciddog-remote-control exec build-host -- uname -a
aciddog-remote-control shell open build-host
aciddog-remote-control shell exec <shell-id> -- cd /srv/app
aciddog-remote-control shell attach <shell-id>
```

Structured commands are checked against the union of machine-wide and
per-grant Rust regex rules. Raw interactive input requires a separate grant.
Regex blocking is a safety guardrail rather than a sandbox: shell indirection,
encoded commands, interactive applications, and a malicious process running as
the same OS user are outside its guarantee.

All PTY input and output is recorded as JSONL under the daemon state directory.
Daemon-injected SSH/sudo/enable secrets are excluded. Completed transcripts are
kept for 30 days and pruned oldest-first above 1 GiB.

## SSH machines

Settings can probe an SSH server's host keys and requires explicit fingerprint
approval before saving. Authentication supports encrypted passwords or private
keys with passphrases. Elevated shells support built-in `sudo` and network
device `enable` profiles; stored privilege secrets are injected only after the
configured prompt is observed.

## Platform notes

- Linux native endpoints use a PTY and may use preconfigured passwordless sudo
  for elevated shells.
- Windows endpoints use ConPTY through `portable-pty`. Run the normal endpoint
  without elevation. For elevated shells, run a second `endpoint connect
  --elevation-helper` process under a UAC-approved service/account (or use
  `endpoint listen --elevation-helper`); only grants with `elevation = true`
  can route shells to that channel.
- The container daemon and agent socket are Unix-only; Windows is an endpoint
  target, not a supported web-daemon host.
