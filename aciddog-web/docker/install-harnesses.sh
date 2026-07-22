#!/usr/bin/env bash
# Install the AI coding harnesses selected via HARNESS_* env vars, using
# aciddog-pkg (the same tool the Settings → Packages UI drives, so one tool
# owns install + update). Runs as the overseer user on container start;
# harnesses land in $HOME/.local (persistent home volume) — installed once
# when the home is new, then skipped on later starts. Per-tool failures are
# logged, never fatal.
set -u

export NPM_CONFIG_PREFIX="$HOME/.local"
export PATH="$HOME/.local/bin:$PATH"
mkdir -p "$HOME/.local/bin"

# Persist the npm prefix so UI-triggered `aciddog-pkg harness install` (spawned
# by the bridge, which doesn't source this script's env) also lands npm
# globals in the home volume instead of the read-only system prefix.
if [ ! -f "$HOME/.npmrc" ] || ! grep -q '^prefix=' "$HOME/.npmrc"; then
    echo "prefix=$HOME/.local" >> "$HOME/.npmrc"
fi

enabled() {
    v="$(eval printf '%s' "\${$1:-}")"
    case "$(printf '%s' "$v" | tr '[:upper:]' '[:lower:]')" in
        1 | true | yes | on) return 0 ;;
        *) return 1 ;;
    esac
}
have() { command -v "$1" >/dev/null 2>&1; }

# harness <ENV_VAR> <name>
harness() {
    var="$1"; name="$2"
    enabled "$var" || return 0
    if have "$name"; then
        echo "harness: $name already present — skipping"
        return 0
    fi
    echo "harness: installing $name ($var) …"
    aciddog-pkg harness install "$name" \
        && echo "harness: $name installed" \
        || echo "harness: FAILED to install $name"
}

harness HARNESS_CLAUDE_CODE claude
harness HARNESS_CODEX       codex
harness HARNESS_COPILOT     copilot
harness HARNESS_PI          pi
harness HARNESS_OMP         omp

# --- playwright-cli (browser automation for agents; PLAYWRIGHT_CLI=0 skips) ---
# Updates are owned by Settings → Playwright; this only installs when absent.
if enabled PLAYWRIGHT_CLI; then
    if have playwright-cli; then
        echo "harness: playwright-cli already present — skipping"
    else
        echo "harness: installing @playwright/cli …"
        npm install -g @playwright/cli \
            && echo "harness: playwright-cli installed" \
            || echo "harness: FAILED to install playwright-cli"
    fi
fi

# Keep already-installed harnesses current at boot (opt-in).
if enabled HARNESS_AUTO_UPDATE; then
    echo "harness: updating detected harnesses …"
    aciddog-pkg harness update || echo "harness: update FAILED (continuing)"
fi

# --- escape hatch: arbitrary extra npm globals (space-separated) ---
if [ -n "${HARNESS_EXTRA_NPM:-}" ]; then
    for pkg in $HARNESS_EXTRA_NPM; do
        echo "harness: npm extra $pkg …"
        npm install -g "$pkg" || echo "harness: FAILED $pkg"
    done
fi

echo "harness: done"
