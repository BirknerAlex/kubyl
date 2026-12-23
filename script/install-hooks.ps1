# Enables the versioned git hooks of this repository (.githooks/pre-commit).
# Git for Windows runs the hook with its bundled sh.
$ErrorActionPreference = 'Stop'
$top = git rev-parse --show-toplevel
if ($LASTEXITCODE -ne 0) { throw 'not inside a git repository' }
Set-Location $top
git config core.hooksPath .githooks
if ($LASTEXITCODE -ne 0) { throw 'git config core.hooksPath failed' }
Write-Host 'git hooks enabled (core.hooksPath = .githooks). Skip once: $env:SKIP_HOOKS=1 or --no-verify.'
