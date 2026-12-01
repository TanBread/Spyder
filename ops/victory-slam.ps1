#requires -version 5.1
<#
.SYNOPSIS
  Plain launcher for GTA6 under Victory. No custom switches, no soup.
  1. One-time shader preload (skipped forever after it completes).
  2. Starts the game exactly as the developers intended (stock settings).
  Tuning lives in the OS layer (tune-os.ps1) and the game's own F1 menu.

.EXAMPLE
  .\victory-slam.ps1              # normal launch (preload once, then play)
  .\victory-slam.ps1 -PreloadOnly # just do the one-time preload
#>
[CmdletBinding()]
param(
    [string]$VictoryExe = 'C:\Users\green\Desktop\GTA6.Xbox.v1.0.2.1-CYBERLEEK\spyder.exe',
    [string[]]$GameArgs,
    [switch]$PreloadOnly,
    [switch]$RedoPreload
)
Set-StrictMode -Version 2
$ErrorActionPreference = 'Stop'

$Root = Split-Path -Parent $MyInvocation.MyCommand.Path
if (-not $Root) { $Root = (Get-Location).Path }
$ReportHome = 'C:\Users\green\Desktop\New folder'
if (-not (Test-Path -LiteralPath $ReportHome)) { $ReportHome = $Root }

if (-not (Test-Path -LiteralPath $VictoryExe)) {
    throw ("victory.exe not found at {0}" -f $VictoryExe)
}

# ---- one-time shader preload (before the game ever starts) ----------------
$preloadMarker = Join-Path $ReportHome 'preload-done.txt'
if ($PreloadOnly -or $RedoPreload -or -not (Test-Path -LiteralPath $preloadMarker)) {
    Write-Host ''
    Write-Host '=== SHADER PRELOAD (one time, before the game) ==='
    Write-Host 'Translates every shader and pre-builds every pipeline (20-90 min ONCE).'
    Write-Host 'Interrupt it and it resumes. After this, launches go straight to the game.'
    Write-Host ''
    # BUGFIX: preload needs the title's folder as PATHS (it has no game
    # discovery of its own and no configured game folder) - without it, every
    # launch's preload step failed with "no paths given" and rolled into play.
    $GameFolder = Split-Path -Parent $VictoryExe
    & $VictoryExe preload $GameFolder
    if ($LASTEXITCODE -eq 0) {
        Get-Date -Format 'yyyy-MM-dd HH:mm:ss' | Set-Content -LiteralPath $preloadMarker
        Write-Host 'preload complete - marked done, never runs again.'
    } else {
        Write-Host ("preload exited with code {0} - will resume next launch." -f $LASTEXITCODE)
    }
    if ($PreloadOnly) { return }
}

# ---- launch, stock and clean ---------------------------------------------
# --set VICTORY_NATIVE_SIZE=2560x1440: official workaround for the UI_POOL
# start-crash (issue #2055/PR #2060) on non-16:9 / DPI-scaled displays.
# Passed via --set because the play path strips VICTORY_* env vars.
#
# 2026-11-29: the crash band-aid (VICTORY_SWEEP=0 / VICTORY_TEXTURE_SWEEP=0 /
# VICTORY_SLOT_EVICT=0) is REMOVED. The sweep UAF, torn pipeline library,
# garbage uploads and the other GPU-hang producers are fixed in the source of
# this build (157 fixes); the sweeps run normally again.
#
# 2026-11-29 FINAL: band-aid switches GONE. The sweep UAF (resource.rs busy
# veto), the torn pipeline-library saves (hold_for_save), and the other
# GPU-hang producers are fixed in this build's source. If a GPU crash ever
# returns, re-add: '--set', 'VICTORY_SWEEP=0', '--set', 'VICTORY_TEXTURE_SWEEP=0',
# '--set', 'VICTORY_SLOT_EVICT=0' on the lines below.
Write-Host ''
Write-Host 'launching (1440p pinned, ATRs on, frames-in-flight=2)...'
$setArgs = @('play',
    '--set', 'VICTORY_NATIVE_SIZE=2560x1440',
    '--set', 'VICTORY_DISPLAY_MODE=2560x1440',
    '--set', 'VICTORY_PAINTED_EVERY=4',
    '--set', 'VICTORY_FRAMES_IN_FLIGHT=2',
    '--set', 'VICTORY_RELAY_TIMING=1',
    '--set', 'VICTORY_CARD_METER=1',
    '--set', 'VICTORY_CARD_METER_PIPELINES=1',
    '--set', 'VICTORY_QUEUE_GAPS=1',
    '--set', 'VICTORY_CARD_AWAKE=turns',
    '--set', 'VICTORY_LAZY_COMPARE_MB=8',
    # STEP A (shadow exam, 2026-11-30): every closed chunk also runs through
    # the GPU pipeline and is byte-compared against the CPU reference.
    # Observation only — the game reads nothing we produce. Frame line bar:
    # `xlate-shadow: ... MISMATCHES 0, errors 0, dropped 0`.
    # NOTE: temporary frame-rate dip (double work) until Step B flips.
    # Remove this line to return to normal behavior instantly.
    '--set', 'VICTORY_XLATE=1',
    # EMIT PROBE: the flip's proof - find must collapse from 126-600 ms
    # a frame. Remove after the measurement session.
    '--set', 'VICTORY_EMIT_PROBE=1',
    # 2C THE FLIP: the kernel searches the REAL window table - real
    # resolution, real maps, payload stays title-shaped. Off = identity.
    '--set', 'VICTORY_XLATE_TABLE=1')
if ($GameArgs -and $GameArgs.Count) { $setArgs += $GameArgs }
& $VictoryExe @setArgs
