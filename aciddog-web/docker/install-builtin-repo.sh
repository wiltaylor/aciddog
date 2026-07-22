#!/usr/bin/env bash
# Register the image's built-in package repository (the aciddog control
# skill, baked as a git repo at /usr/local/share/aciddog/pkg-repo) with
# aciddog-pkg, so Settings → Packages and workspace `package` blocks can
# install from it — e.g. deploy `builtin/aciddog` to a workspace and its
# agents can drive aciddog themselves. Runs as overseer on container start;
# `repo add` upserts by name, so re-running is idempotent. Never fatal.
set -u
export PATH="$HOME/.local/bin:$PATH"

aciddog-pkg repo add file:///usr/local/share/aciddog/pkg-repo --name builtin --readonly \
    && echo "builtin-repo: registered as 'builtin' (read-only)" \
    || echo "builtin-repo: FAILED to register (continuing)"
