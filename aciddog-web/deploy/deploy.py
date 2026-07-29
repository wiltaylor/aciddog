#!/usr/bin/env -S uv run --no-project
# /// script
# requires-python = ">=3.11"
# ///
"""Install/upgrade/run helper for the aciddog-web production deploy dir.

Driven by the `deploy-*` recipes in aciddog-web/justfile (repo checkout) and
by the standalone justfile this script copies into the install dir (no-source
machines, incl. Windows). All state lives in the install dir: the production
docker-compose.yml, a .env with every secret (0600), this script and its
justfile. Stdlib only — the target machine needs docker, just and uv.
"""

from __future__ import annotations

import argparse
import os
import platform
import re
import shutil
import socket
import stat
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

ASSET_DIR = Path(__file__).resolve().parent
# Files refreshed into the install dir on install/upgrade. `.env` is NOT in
# this list — it is scaffolded from env.template once and never overwritten.
ASSETS = ["docker-compose.yml", "justfile", "deploy.py", "env.template"]
PLACEHOLDER = re.compile(r"CHANGE_ME")
TRUTHY = {"1", "true", "yes", "on"}
# The compose file interpolates from the install dir's .env, but the OS
# environment takes precedence — and the repo justfile dotenv-loads the DEV
# .env into our environment. Strip every app-shaped var so only the deploy
# .env drives interpolation.
STRIP_PREFIXES = (
    "FORGE_",
    "TUNNEL_",
    "AUTH_",
    "HARNESS_",
    "HERDR_",
    "ACIDDOG_",
    "DOCKER_MODE",
    "GHCR_",
    "PLAYWRIGHT_",
    "VMLAB_",
)
ENDPOINT_TASK = "aciddog-remote-endpoint"


def fail(*messages: str):
    for message in messages:
        print(f"error: {message}", file=sys.stderr)
    sys.exit(1)


def load_env(path: Path) -> dict[str, str]:
    values: dict[str, str] = {}
    for raw in path.read_text().splitlines():
        line = raw.strip()
        if not line or line.startswith("#") or "=" not in line:
            continue
        key, _, value = line.partition("=")
        value = value.strip()
        if len(value) >= 2 and value[0] == value[-1] and value[0] in "'\"":
            value = value[1:-1]
        values[key.strip()] = value
    return values


def set_env_var(path: Path, key: str, value: str) -> None:
    """Rewrite one assignment in a .env, preserving everything else.

    The file holds every secret this deploy has, so it is edited in place
    rather than regenerated. Duplicates collapse to the new value: compose
    takes the last assignment, so a survivor would silently win.
    """
    lines = path.read_text().splitlines()
    out: list[str] = []
    written = False
    for line in lines:
        stripped = line.lstrip()
        name = stripped.partition("=")[0].strip() if "=" in stripped else ""
        if not stripped.startswith("#") and name == key:
            if not written:
                out.append(f"{key}={value}")
                written = True
            continue
        out.append(line)
    if not written:
        out.append(f"{key}={value}")
    path.write_text("\n".join(out) + "\n")
    secure_env_perms(path)


def ensure_deploy_dir_var(dirp: Path) -> None:
    """Keep ACIDDOG_DEPLOY_DIR naming this install dir.

    The aciddog-updater sidecar bind-mounts the install dir so it can repin
    the .env and recreate the main service. That mount must be an ABSOLUTE
    host path: compose running inside the sidecar resolves a relative bind
    against its own /deploy, which does not exist on the host. Derived, not a
    secret — so it is rewritten on every command rather than asked for.
    """
    env_file = dirp / ".env"
    if not env_file.exists():
        return
    current = load_env(env_file).get("ACIDDOG_DEPLOY_DIR", "")
    if current != str(dirp):
        set_env_var(env_file, "ACIDDOG_DEPLOY_DIR", str(dirp))


def compose_env() -> dict[str, str]:
    return {
        key: value
        for key, value in os.environ.items()
        if not key.startswith(STRIP_PREFIXES)
    }


def compose(dirp: Path, *args: str, **kwargs) -> subprocess.CompletedProcess:
    # The updater service's bind mount interpolates ACIDDOG_DEPLOY_DIR and the
    # compose file refuses to parse without it, so make sure it is right
    # before *any* compose command, not only the ones that start things.
    ensure_deploy_dir_var(dirp)
    command = ["docker", "compose", "-f", str(dirp / "docker-compose.yml"), *args]
    return subprocess.run(command, cwd=dirp, env=compose_env(), **kwargs)


def compose_or_die(dirp: Path, *args: str) -> None:
    if compose(dirp, *args).returncode != 0:
        fail(f"docker compose {' '.join(args)} failed")


def secure_env_perms(path: Path) -> None:
    if os.name == "posix":
        path.chmod(0o600)


def bind_of(env: dict[str, str]) -> tuple[str, int]:
    bind = env.get("ACIDDOG_BIND") or "127.0.0.1:8080"
    host, _, port = bind.rpartition(":")
    host = host or "127.0.0.1"
    if host in ("0.0.0.0", "::", "[::]"):
        host = "127.0.0.1"
    return host, int(port or "8080")


def local_url(env: dict[str, str]) -> str:
    host, port = bind_of(env)
    return f"http://{host}:{port}"


def auth_users_secrets(users: str) -> list[str]:
    """Secrets from a FORGE_AUTH_USERS value, forge's parsing rules: entries
    split on `,`, the FIRST `:` splits user from secret, and a colon-less
    fragment continues the previous secret (argon2 PHC hashes contain commas,
    e.g. `$argon2id$v=19$m=19456,t=2,p=1$…`)."""
    secrets: list[str] = []
    for fragment in users.split(","):
        fragment = fragment.strip()
        if not fragment:
            continue
        if ":" in fragment:
            secrets.append(fragment.partition(":")[2])
        elif secrets:
            secrets[-1] += "," + fragment
        else:
            secrets.append("")  # malformed (no user:) — flagged by the caller
    return secrets


# ---- subcommands -----------------------------------------------------------


def cmd_install(dirp: Path) -> None:
    dirp.mkdir(parents=True, exist_ok=True)
    if os.name == "posix":
        dirp.chmod(0o700)
    installed_mode = ASSET_DIR == dirp.resolve()
    if not installed_mode:
        for name in ASSETS:
            shutil.copyfile(ASSET_DIR / name, dirp / name)
    env_file = dirp / ".env"
    if env_file.exists():
        print(f"kept existing {env_file}")
    else:
        shutil.copyfile(dirp / "env.template", env_file)
        secure_env_perms(env_file)
        print(f"scaffolded {env_file}")
    ensure_deploy_dir_var(dirp)
    print(f"install dir ready: {dirp}")
    print("next: edit .env (mode + secrets), then run `just deploy-up`")
    print("      (or `just up` inside the install dir)")


def cmd_check(dirp: Path) -> dict[str, str]:
    env_file = dirp / ".env"
    if not env_file.exists():
        fail(f"{env_file} not found — run deploy-install first")
    if os.name == "posix":
        mode = stat.S_IMODE(env_file.stat().st_mode)
        if mode & 0o077:
            secure_env_perms(env_file)
            print(f"warning: tightened {env_file} permissions to 0600")
    env = load_env(env_file)
    errors: list[str] = []

    def required(key: str, why: str) -> None:
        value = env.get(key, "")
        if not value or PLACEHOLDER.search(value):
            errors.append(f"{key} is not set ({why})")

    ghcr = env.get("GHCR_TOKEN", "")
    if PLACEHOLDER.search(ghcr):
        errors.append(
            "GHCR_TOKEN still has its placeholder — set a GitHub token with "
            "read:packages, or leave it empty to skip the ghcr.io login"
        )

    tunnel_mode = env.get("TUNNEL_MODE", "")
    if tunnel_mode not in ("token", "off"):
        errors.append(
            "TUNNEL_MODE must be `token` (public: Cloudflare tunnel + login) "
            "or `off` (local)"
        )
    elif tunnel_mode == "token":
        required("TUNNEL_TOKEN", "Cloudflare connector token, public mode")
        required("TUNNEL_HOSTNAME", "the tunnel's public hostname, public mode")
        required("FORGE_AUTH_USERS", "login users, public mode")
        users = env.get("FORGE_AUTH_USERS", "")
        if users and not PLACEHOLDER.search(users):
            for secret in auth_users_secrets(users):
                if not secret.startswith("$argon2"):
                    errors.append(
                        "FORGE_AUTH_USERS has a plaintext secret — a public "
                        "URL requires an argon2id hash "
                        "(dev box: just aciddog-web hash 'your password')"
                    )
                    break
        required("FORGE_JWT_SECRET", "persistent session secret, public mode")
        jwt = env.get("FORGE_JWT_SECRET", "")
        if jwt and not PLACEHOLDER.search(jwt) and len(jwt) < 32:
            errors.append("FORGE_JWT_SECRET must be at least 32 characters")
        if env.get("AUTH_DISABLE", "").lower() in TRUTHY:
            errors.append("AUTH_DISABLE must stay empty in public (token) mode")

    if errors:
        fail(*errors)
    label = "public (Cloudflare tunnel + login)" if tunnel_mode == "token" else (
        "local, auth disabled"
        if env.get("AUTH_DISABLE", "").lower() in TRUTHY
        else "local, password login"
    )
    print(f"deploy config OK — mode: {label}")
    return env


def ghcr_login(dirp: Path, env: dict[str, str]) -> bool:
    token = env.get("GHCR_TOKEN", "")
    if not token:
        print("GHCR_TOKEN empty — skipping ghcr.io login")
        return False
    result = subprocess.run(
        ["docker", "login", "ghcr.io", "-u", env.get("GHCR_USER", "wiltaylor"),
         "--password-stdin"],
        input=token.encode(),
        cwd=dirp,
    )
    if result.returncode != 0:
        fail("docker login ghcr.io failed — check GHCR_USER/GHCR_TOKEN")
    return True


def wait_health(env: dict[str, str]) -> None:
    url = f"{local_url(env)}/api/health"
    print("waiting for the bridge", end="", flush=True)
    for _ in range(60):
        try:
            with urllib.request.urlopen(url, timeout=2):
                print()
                return
        except (urllib.error.URLError, OSError):
            print(".", end="", flush=True)
            time.sleep(1)
    print()
    fail("bridge did not come up within 60s — check `just logs`")


def print_urls(env: dict[str, str]) -> None:
    print(f"aciddog-web: {local_url(env)}")
    hostname = env.get("TUNNEL_HOSTNAME", "")
    if env.get("TUNNEL_MODE") == "token" and hostname:
        print(f"public:      https://{hostname}")


def cmd_up(dirp: Path, pull: bool) -> None:
    env = cmd_check(dirp)
    logged_in = ghcr_login(dirp, env)
    if pull or logged_in:
        compose_or_die(dirp, "pull")
    compose_or_die(dirp, "up", "-d")
    wait_health(env)
    print_urls(env)


def cmd_upgrade(dirp: Path) -> None:
    if ASSET_DIR != dirp.resolve():
        for name in ASSETS:
            shutil.copyfile(ASSET_DIR / name, dirp / name)
        print("refreshed compose/justfile/deploy.py from the repo")
    cmd_up(dirp, pull=True)


def cmd_down(dirp: Path) -> None:
    compose_or_die(dirp, "down")
    print("stack stopped (home + docker volumes kept)")


def cmd_status(dirp: Path) -> None:
    env = load_env(dirp / ".env") if (dirp / ".env").exists() else {}
    image = env.get("ACIDDOG_IMAGE", "ghcr.io/wiltaylor/aciddog-web")
    tag = env.get("ACIDDOG_IMAGE_TAG", "latest")
    updater = env.get("ACIDDOG_UPDATER_IMAGE", "ghcr.io/wiltaylor/aciddog-updater")
    updater_tag = env.get("ACIDDOG_UPDATER_IMAGE_TAG", "latest")
    print(f"install dir: {dirp}")
    print(f"image:       {image}:{tag}")
    print(f"updater:     {updater}:{updater_tag}")
    compose(dirp, "ps")


def cmd_logs(dirp: Path) -> None:
    compose(dirp, "logs", "-f", "--tail", "200")


def cmd_uninstall(dirp: Path, purge: bool) -> None:
    if purge:
        compose_or_die(dirp, "down", "-v")
        shutil.rmtree(dirp, ignore_errors=True)
        print(f"stack, volumes and {dirp} removed")
    else:
        compose_or_die(dirp, "down")
        print(f"stack removed; volumes and {dirp} (incl. .env) kept — "
              "purge=yes removes those too")


# ---- remote-control endpoint (for the host this deploy runs on) ------------


def cmd_remote_install(dirp: Path, code: str, url: str, name: str) -> None:
    windows = os.name == "nt"
    if windows:
        arch = "windows-x86_64"
        exe = dirp / "aciddog-remote-control.exe"
    else:
        arch = platform.machine().lower()
        exe = dirp / "aciddog-remote-control"
    base = url.rstrip("/")
    download = (
        f"{base}/api/remote-control/endpoint-binary/{arch}"
        f"?code={urllib.parse.quote(code)}"
    )
    print(f"downloading endpoint binary ({arch}) from {base} …")
    try:
        with urllib.request.urlopen(download, timeout=30) as response:
            exe.write_bytes(response.read())
    except (urllib.error.URLError, OSError) as error:
        fail(f"endpoint binary download failed: {error}",
             "is the container up (`just up`) and the pairing code fresh?")
    if not windows:
        exe.chmod(0o755)
    hostname = name or socket.gethostname()
    if subprocess.run(
        [str(exe), "endpoint", "pair", code, "--name", hostname]
    ).returncode != 0:
        fail("endpoint pair failed (codes are single-use and expire after "
             "10 minutes — mint a fresh one in Settings → Remote control)")
    if windows:
        # `endpoint install-service` is systemd-only; register a logon
        # scheduled task instead (current user, no admin needed).
        task_cmd = f'"{exe}" endpoint connect'
        if subprocess.run(
            ["schtasks", "/Create", "/F", "/SC", "ONLOGON",
             "/TN", ENDPOINT_TASK, "/TR", task_cmd]
        ).returncode != 0:
            fail("schtasks /Create failed")
        subprocess.run(["schtasks", "/Run", "/TN", ENDPOINT_TASK])
        print(f"scheduled task '{ENDPOINT_TASK}' registered (runs at logon) "
              "and started")
    else:
        command = [str(exe), "endpoint", "install-service"]
        if os.geteuid() != 0:
            command = ["sudo", *command]
        if subprocess.run(command).returncode != 0:
            fail("endpoint install-service failed")
    print(f"endpoint '{hostname}' paired — approve its fingerprint in "
          "Settings → Remote control, then it connects automatically")


# ---- entry -----------------------------------------------------------------


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dir", required=True, type=Path,
                        help="install directory")
    sub = parser.add_subparsers(dest="command", required=True)
    for name in ("install", "check", "up", "upgrade", "down", "status",
                 "logs"):
        sub.add_parser(name)
    uninstall = sub.add_parser("uninstall")
    uninstall.add_argument("--purge", default="no")
    remote = sub.add_parser("remote-install")
    remote.add_argument("code", help="pairing code from Settings → Remote control")
    remote.add_argument("--url", default="http://localhost:8080",
                        help="bridge origin to download/pair against")
    remote.add_argument("--name", default="",
                        help="endpoint name (default: this hostname)")
    args = parser.parse_args()
    dirp = args.dir.expanduser().resolve()

    match args.command:
        case "install":
            cmd_install(dirp)
        case "check":
            cmd_check(dirp)
        case "up":
            cmd_up(dirp, pull=False)
        case "upgrade":
            cmd_upgrade(dirp)
        case "down":
            cmd_down(dirp)
        case "status":
            cmd_status(dirp)
        case "logs":
            cmd_logs(dirp)
        case "uninstall":
            # `just uninstall purge=yes` passes the literal "purge=yes";
            # `just uninstall yes` passes "yes" — accept both.
            purge = args.purge.split("=")[-1].lower()
            if purge not in TRUTHY | {"no", "false", "0", "off", ""}:
                fail(f"purge must be yes or no, got {args.purge!r}")
            cmd_uninstall(dirp, purge=purge in TRUTHY)
        case "remote-install":
            cmd_remote_install(dirp, args.code, args.url, args.name)


if __name__ == "__main__":
    main()
