# update-spyder.ps1 - OUR way of updating: build, verify, deploy, one command.
# (ASCII only on purpose: PowerShell 5.1 reads BOM-less scripts as ANSI, and
#  typographic dashes/quotes break parsing.)
#
# Usage:
#   powershell -ExecutionPolicy Bypass -File .\update-spyder.ps1            # build + xlate tests + deploy
#   powershell -ExecutionPolicy Bypass -File .\update-spyder.ps1 -FullTests # + the whole victory-gpu suite
#   powershell -ExecutionPolicy Bypass -File .\update-spyder.ps1 -SkipTests # build + deploy only (fast)
#
# Rollback floor: Victory-stable-B9449069.zip on the Desktop - untouched
# by this script. deploy-victory.ps1 preserves the stock exe once.
param(
    [switch]$FullTests,
    [switch]$SkipTests
)
$ErrorActionPreference = 'Stop'

$cargo  = Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe'
$repo   = 'C:\Users\green\Desktop\VIctory-NVIDIA-2026.11.29.02'
$deploy = 'C:\Users\green\Desktop\New folder\deploy-victory.ps1'
$exe    = Join-Path $repo 'target\release\spyder.exe'

if (-not (Test-Path $cargo)) { throw "cargo not found at $cargo" }

# 1/3 - build the executable from the main tree (this is the pushed source).
Write-Host '== 1/3 build (release, spyder.exe) ==' -ForegroundColor Cyan
& $cargo build --release -p victory --manifest-path (Join-Path $repo 'Cargo.toml')
if ($LASTEXITCODE -ne 0) { throw "build failed (exit $LASTEXITCODE) - NOT deploying" }
if (-not (Test-Path $exe)) { throw "no build output at $exe" }
$built = Get-Item $exe
Write-Host ("   built: {0} MB, {1}" -f [Math]::Round($built.Length/1MB,1), $built.LastWriteTime)

# 2/3 - verify before it touches the game folder.
if (-not $SkipTests) {
    Write-Host '== 2/3 test ==' -ForegroundColor Cyan
    if ($FullTests) {
        & $cargo test -p victory-gpu --lib --manifest-path (Join-Path $repo 'Cargo.toml')
    } else {
        & $cargo test -p victory-gpu --lib xlate --release --manifest-path (Join-Path $repo 'Cargo.toml')
    }
    if ($LASTEXITCODE -ne 0) { throw "tests failed (exit $LASTEXITCODE) - NOT deploying" }
    Write-Host '   tests green' -ForegroundColor Green
} else {
    Write-Host '== 2/3 test == SKIPPED (-SkipTests)' -ForegroundColor Yellow
}

# 3/3 - deploy (stock preserved, size guard, hash-verified copy).
Write-Host '== 3/3 deploy ==' -ForegroundColor Cyan
powershell -ExecutionPolicy Bypass -File $deploy
if ($LASTEXITCODE -ne 0) { throw "deploy failed (exit $LASTEXITCODE)" }

Write-Host ''
Write-Host 'UPDATE COMPLETE - launch with victory-slam.ps1' -ForegroundColor Green
