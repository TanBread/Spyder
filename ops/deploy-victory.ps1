# Deploy the freshly built victory.exe to the game folder, keeping a backup.
# Usage: powershell -ExecutionPolicy Bypass -File .\deploy-victory.ps1
$ErrorActionPreference = 'Stop'
$src  = 'C:\Users\green\Desktop\VIctory-NVIDIA-2026.11.29.02\target\release\spyder.exe'
$game = 'C:\Users\green\Desktop\GTA6.Xbox.v1.0.2.1-CYBERLEEK'
$dst  = Join-Path $game 'spyder.exe'
$stock = Join-Path $game 'victory-stock.exe'

if (-not (Test-Path $src)) { throw "no build output at $src" }

# 1. Preserve the stock exe once.
if (-not (Test-Path $stock)) {
    Copy-Item $dst $stock -Force
    Write-Host "stock preserved: victory-stock.exe"
}

# 2. Refuse to deploy a file smaller than 5 MB (broken build guard).
if ((Get-Item $src).Length -lt 5MB) { throw 'build output suspiciously small - not deploying' }

# 3. Deploy.
Copy-Item $src $dst -Force
$a = (Get-FileHash $src -Algorithm SHA256).Hash
$b = (Get-FileHash $dst -Algorithm SHA256).Hash
if ($a -ne $b) { throw 'hash mismatch after copy' }
Write-Host ("deployed: victory.exe ({0} MB, SHA256 {1}...)" -f [math]::Round((Get-Item $dst).Length/1MB,1), $a.Substring(0,16))
Write-Host 'launch with the desktop shortcut: GTA6 - Victory tuned.lnk'
