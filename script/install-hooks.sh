#!/bin/sh
# Enables the versioned git hooks of this repository (.githooks/pre-commit).
set -e
cd "$(git rev-parse --show-toplevel)"
git config core.hooksPath .githooks
chmod +x .githooks/pre-commit 2>/dev/null || true
echo "git hooks enabled (core.hooksPath = .githooks). Skip once: SKIP_HOOKS=1 or --no-verify."
