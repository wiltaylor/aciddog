#!/usr/bin/env bash
# Install the AI coding harnesses selected via HARNESS_* env vars. Runs as the
# overseer user on container start; installs into $HOME/.local so the tools live
# in the persistent home volume (i.e. installed once when the home is new, then
# skipped on later starts). Per-tool failures are logged, never fatal.
set -u

export NPM_CONFIG_PREFIX="$HOME/.local"
export GOBIN="$HOME/.local/bin"
export PATH="$HOME/.local/bin:$PATH"
mkdir -p "$HOME/.local/bin"

enabled() {
    v="$(eval printf '%s' "\${$1:-}")"
    case "$(printf '%s' "$v" | tr '[:upper:]' '[:lower:]')" in
        1 | true | yes | on) return 0 ;;
        *) return 1 ;;
    esac
}
have() { command -v "$1" >/dev/null 2>&1; }

# install <ENV_VAR> <command-name> <npm|uv|sh> <spec...>
install() {
    var="$1"; cmd="$2"; type="$3"; shift 3
    enabled "$var" || return 0
    if have "$cmd"; then
        echo "harness: $cmd already present — skipping"
        return 0
    fi
    echo "harness: installing $cmd ($var) …"
    case "$type" in
        npm) npm install -g "$@" ;;
        uv) uv tool install "$@" ;;
        sh) eval "$1" ;;
    esac && echo "harness: $cmd installed" || echo "harness: FAILED to install $cmd"
}

# --- npm-based ---
install HARNESS_CLAUDE_CODE claude       npm @anthropic-ai/claude-code
install HARNESS_CODEX       codex        npm @openai/codex
install HARNESS_COPILOT     copilot      npm @github/copilot
install HARNESS_PI          pi           npm --ignore-scripts @earendil-works/pi-coding-agent

# --- upstream install script --- (installs the prebuilt binary to ~/.local/bin)
install HARNESS_OMP         omp          sh 'curl -fsSL https://omp.sh/install | sh -s -- --binary'

# --- escape hatch: arbitrary extra npm globals (space-separated) ---
if [ -n "${HARNESS_EXTRA_NPM:-}" ]; then
    for pkg in $HARNESS_EXTRA_NPM; do
        echo "harness: npm extra $pkg …"
        npm install -g "$pkg" || echo "harness: FAILED $pkg"
    done
fi

echo "harness: done"
