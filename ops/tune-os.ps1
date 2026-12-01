#requires -version 5.1
<#
.SYNOPSIS
  OS-level performance tuning for GTA6 under Victory on THIS machine
  (Windows 11 26100, RTX 5070 Ti Laptop, 32 GB RAM, hybrid Intel CPU).
  Findings and recommendations from victory-source-reports\54-windows-system-tuning.md.

  Run AS ADMINISTRATOR (right-click PowerShell -> Run as administrator):
      powershell -ExecutionPolicy Bypass -File .\tune-os.ps1

  Every change is reported and reversible (see -Undo notes inline).
#>
[CmdletBinding()]
param(
    # Preview what would change, touch nothing.
    [switch]$DryRun,
    # Page-file size in MB (report 54 recommends 16384 on this machine:
    # commit peak observed 34.4 GiB vs a 38 GiB limit with margin too thin).
    [int]$PageFileMB = 16384
)
Set-StrictMode -Version 2
$ErrorActionPreference = 'Continue'

$isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
    ).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $isAdmin) {
    Write-Host 'NOT RUNNING AS ADMINISTRATOR - only checks will run, no changes.'
    Write-Host 'Re-run from an elevated PowerShell to apply.'
}

Write-Host '=== 1. Power plan: High Performance ==='
$hp = '8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c'   # High performance
if ($DryRun -or -not $isAdmin) {
    Write-Host "would run: powercfg /setactive $hp   (undo: pick Balanced in Settings)"
} else {
    powercfg /setactive $hp
    Write-Host 'done - power plan set to High Performance.'
}

Write-Host ''
Write-Host '=== 2. Fixed page file on C: (RAM pressure fix) ==='
Write-Host "target: $PageFileMB MB fixed (system-managed today is too thin for the 34.4 GiB commit peak)"
if ($DryRun -or -not $isAdmin) {
    Write-Host 'would set: HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management\PagingFiles = "C:\pagefile.sys <size> <size>"'
    Write-Host 'undo: set back to "C:\pagefile.sys 0 0" (system-managed). REBOOT REQUIRED.'
} else {
    $reg = 'HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management'
    Set-ItemProperty -Path $reg -Name 'PagingFiles' -Value ("C:\pagefile.sys {0} {0}" -f $PageFileMB)
    Write-Host "done - REBOOT to take effect. (undo: set PagingFiles back to 'C:\pagefile.sys 0 0')"
}

Write-Host ''
Write-Host '=== 3. Windows Defender exclusion for the game + build folders ==='
$paths = @('C:\Users\green\Desktop\GTA6.Xbox.v1.0.2.1-CYBERLEEK',
           'C:\Users\green\Desktop\New folder')
if ($DryRun -or -not $isAdmin) {
    Write-Host ("would run: Add-MpPreference -ExclusionPath '{0}'" -f ($paths -join "','"))
} else {
    foreach ($p in $paths) {
        try { Add-MpPreference -ExclusionPath $p -ErrorAction Stop; Write-Host "excluded: $p" }
        catch { Write-Host ("could not exclude {0}: {1}" -f $p, $_.Exception.Message) }
    }
}

Write-Host ''
Write-Host '=== 4. Manual steps (Windows cannot automate these) ==='
Write-Host 'a) NVIDIA Control Panel -> Manage 3D settings -> Program Settings ->'
Write-Host '   game_scarlett_master.exe -> Power management = "Prefer maximum performance"'
Write-Host 'b) Close Brave/Discord/Edge before playing (~5 GiB of RAM back).'
Write-Host 'c) Keep the laptop plugged in + your TDP app on Turbo.'
Write-Host 'd) Optional: Windows Settings -> System -> Power -> Best performance slider.'
Write-Host ''
Write-Host '=== NOT worth doing (checked and rejected) ==='
Write-Host 'Memory Integrity toggling, Game Mode, Win32PrioritySeparation, E-core'
Write-Host 'parking, SysMain/DiagTrack, standby cleaners, TDR edits, DDU/driver churn.'
