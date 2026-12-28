# Run from PowerShell 7 on Windows before pushing a release candidate.
$ErrorActionPreference = 'Stop'
Push-Location "$PSScriptRoot/.."
try {
    git status --short --untracked-files=no
    git diff --check HEAD &&
        node --check ui/app.js &&
        node --check scripts/ui-smoke.js &&
        cargo test --locked --quiet &&
        python scripts/test-console.py &&
        python scripts/test-ui.py
    if ($LASTEXITCODE) { throw 'Local release checks failed.' }
    Write-Host "Windows checks passed against the working tree based on $(git rev-parse --short HEAD)."
} finally {
    Pop-Location
}
