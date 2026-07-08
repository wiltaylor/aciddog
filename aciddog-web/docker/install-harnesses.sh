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
install HARNESS_GEMINI      gemini       npm @google/gemini-cli
install HARNESS_JULES       jules        npm @google/jules
install HARNESS_QWEN        qwen         npm @qwen-code/qwen-code
install HARNESS_OPENCODE    opencode     npm opencode-ai
install HARNESS_AMP         amp          npm @sourcegraph/amp
install HARNESS_CRUSH       crush        npm @charmland/crush
install HARNESS_CONTINUE    cn           npm @continuedev/cli
install HARNESS_PI          pi           npm --ignore-scripts @earendil-works/pi-coding-agent

# --- uv (Python) based --- pin an older Python where the latest has no wheels
# (e.g. aider/interpreter pull numpy, which won't build without a C toolchain).
install HARNESS_AIDER       aider        uv --python 3.12 aider-chat
install HARNESS_OPENHANDS   openhands    uv --python 3.12 openhands-ai
install HARNESS_LLM         llm          uv llm
install HARNESS_SGPT        sgpt         uv shell-gpt
install HARNESS_INTERPRETER interpreter  uv --python 3.11 open-interpreter

# --- upstream install scripts ---
install HARNESS_ANTIGRAVITY agy       sh 'curl -fsSL https://antigravity.google/cli/install.sh | bash'
install HARNESS_HERMES   hermes       sh 'curl -fsSL https://hermes-agent.nousresearch.com/install.sh | bash'
install HARNESS_CURSOR   cursor-agent sh 'curl https://cursor.com/install -fsS | bash'
install HARNESS_DROID    droid        sh 'curl -fsSL https://app.factory.ai/cli | sh'
# goose / plandex are best-effort: their upstream installers can 404 or need a
# TTY/root, so they may not always land on PATH.
install HARNESS_GOOSE    goose        sh 'curl -fsSL https://github.com/block/goose/releases/download/stable/download_cli.sh | CONFIGURE=false GOOSE_BIN_DIR="$HOME/.local/bin" bash'
install HARNESS_PLANDEX  plandex      sh 'cd "$HOME/.local/bin" && curl -sL https://plandex.ai/install.sh | bash'

# --- escape hatch: arbitrary extra npm globals (space-separated) ---
if [ -n "${HARNESS_EXTRA_NPM:-}" ]; then
    for pkg in $HARNESS_EXTRA_NPM; do
        echo "harness: npm extra $pkg …"
        npm install -g "$pkg" || echo "harness: FAILED $pkg"
    done
fi

echo "harness: done"
