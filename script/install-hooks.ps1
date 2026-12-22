# Enables the versioned git hooks of this repository (.githooks/pre-commit).
# Git for Windows runs the hook with its bundled sh.
$ErrorActionPreference = 'Stop'
Set-Location (git rev-parse --show-toplevel)
git config core.hooksPath .githooks
Write-Host 'git hooks enabled (core.hooksPath = .githooks). Skip once: $env:SKIP_HOOKS=1 or --no-verify.'
