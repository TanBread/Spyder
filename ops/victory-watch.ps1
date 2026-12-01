#requires -version 5.1
<#
.SYNOPSIS
  victory-watch.ps1 -- full-session telemetry collector for Victory
  (victory.exe / victory_gpu) and the title running under it.

  Collects EVERYTHING over an entire run and distills it:

    victory-debug.log  distilled events only:
      BUG   ERROR/WARN lines, panics, "GPU device removed", fatal errors
      LOAD  failed loads: textures "memory not there", "held back for room",
            "passed over unmapped", "not all mapped", pipeline drops
            ("without a host pipeline"), indirect empties, DLSS failures,
            "submissions refused", pages "not there", ...
      SLOW  report windows whose slowest frame exceeded -FrameThresholdMs
      FPS   one compact line per report window (fps, ms/frame, draws,
            pipeline drops) -- the timeline to line bad scenes up against
      VRAM  the texture-queue room line each window (VRAM pressure)
      EVT   new Windows event-log errors (GPU/TDR, disk, app crashes)
    victory-raw.log    EVERY log line, verbatim (nothing filtered)
    perf.csv           1 row / sample: CPU, RAM, GPU engines, VRAM, disk,
                       per-process CPU+RAM, log-line velocity
    events.log         all new System+Application warnings/errors
    manifest.json/txt  OS, CPU, GPU+driver version, RAM, disk, SHA256 of the
                       EXEs, all VICTORY_* env vars, folder listing

.EXAMPLE
  # Watch a log victory already writes (VICTORY_LOG_FILE pointed at it):
  .\victory-watch.ps1 -LogPath .\victory-run.log

.EXAMPLE
  # Launch victory.exe and capture everything (recommended for a debug run):
  .\victory-watch.ps1 -Launch -VictoryExe .\victory.exe

.EXAMPLE
  # Attach to a log AND sample system perf + event log too:
  .\victory-watch.ps1 -LogPath .\victory-run.log

.EXAMPLE
  # Parser self-test (no files touched):
  .\victory-watch.ps1 -SelfTest

.NOTES
  Victory reports frame times once per ~1 s window ("frame times: N frames,
  median ... longest ..."), so per-frame spikes show up as the window's
  "longest" value. -FrameThresholdMs defaults to 30.
  Ctrl+C stops the run; the summary is always written.
#>
[CmdletBinding(DefaultParameterSetName = 'Tail')]
param(
    [Parameter(ParameterSetName = 'Tail', Mandatory = $true)]
    [string]$LogPath,

    [Parameter(ParameterSetName = 'Launch', Mandatory = $true)]
    [switch]$Launch,

    [Parameter(ParameterSetName = 'Launch')]
    [string]$VictoryExe,

    [Parameter(ParameterSetName = 'Launch', ValueFromRemainingArguments = $true)]
    [string[]]$GameArgs,

    [Parameter(ParameterSetName = 'SelfTest', Mandatory = $true)]
    [switch]$SelfTest,

    # Slowest-frame threshold in milliseconds.
    [double]$FrameThresholdMs = 30.0,

    # Flag report windows whose fps falls below this (single-digit fps scenes).
    [double]$MinFps = 20.0,

    # Output directory for all collected files.
    [string]$OutDir,

    # Also keep frame windows that are NOT slow (full window timeline).
    [switch]$AllFrames,

    # Turn OFF the extra VICTORY_* diagnostic logging flags (keep behavior pristine).
    [switch]$Basic,

    # Perf sampling interval in seconds.
    [int]$SampleSeconds = 2,

    # Log poll interval in milliseconds.
    [int]$PollMs = 250
)

Set-StrictMode -Version 2
$ErrorActionPreference = 'Stop'

# --- reporting destination -------------------------------------------------
# This script may be MOVED anywhere (e.g. next to victory.exe / the game).
# Its findings are reported back to the debug kit folder below; if that is
# missing or unwritable, output falls back to the script's own folder, then
# to %TEMP%\victory-watch. Every distilled event is also printed to the
# PowerShell console as it happens, so nothing is ever lost silently.
$ReportHome = 'C:\Users\green\Desktop\New folder'

$Root = Split-Path -Parent $MyInvocation.MyCommand.Path
if (-not $Root)  { $Root = (Get-Location).Path }

function Test-Writable([string]$Dir) {
    if (-not $Dir -or -not (Test-Path -LiteralPath $Dir)) { return $false }
    $probe = Join-Path $Dir ('.victory-watch-probe-' + [Guid]::NewGuid().ToString('N'))
    try {
        [System.IO.File]::WriteAllText($probe, 'x')
        Remove-Item -LiteralPath $probe -Force
        return $true
    } catch { return $false }
}

if (-not $OutDir) {
    foreach ($cand in @($ReportHome, $Root, (Join-Path $env:TEMP 'victory-watch'))) {
        if (Test-Writable $cand) { $OutDir = $cand; break }
    }
    if (-not $OutDir) { $OutDir = Join-Path $env:TEMP 'victory-watch' }
}
if (-not (Test-Path -LiteralPath $OutDir)) { New-Item -ItemType Directory -Path $OutDir | Out-Null }

if (-not $VictoryExe) {
    $cand = Join-Path $Root 'victory.exe'
    if (Test-Path -LiteralPath $cand) { $VictoryExe = $cand }
    else { $VictoryExe = Join-Path $ReportHome 'victory.exe' }
}

$DebugPath = Join-Path $OutDir 'victory-debug.log'
$PerfCsv   = Join-Path $OutDir 'perf.csv'
$EventsLog = Join-Path $OutDir 'events.log'
$RawLog    = Join-Path $OutDir 'victory-raw.log'

$Inv = [System.Globalization.CultureInfo]::InvariantCulture
function To-Double([string]$s) {
    return [double]::Parse($s, [System.Globalization.NumberStyles]::Float, $Inv)
}

# ---------------------------------------------------------------------------
# Parsing
# ---------------------------------------------------------------------------

function Remove-Ansi([string]$Line) {
    return [regex]::Replace($Line, '\x1b\[[0-9;]*m', '')
}

$script:FrameRe = [regex]'frame times: (?<n>\d+) frames, median (?<med>[\d.]+) ms, p95 (?<p95>[\d.]+), p99 (?<p99>[\d.]+), longest (?<max>[\d.]+); (?<o50>\d+) over 50 ms, (?<o100>\d+) over 100 ms'
$script:LevelRe = [regex]'^\d{4}-\d{2}-\d{2}T\S+\s+(?<level>WARN|ERROR)\s+(?<rest>.*)$'
$script:CrashRe = [regex]'(panicked at |panicked\b|device removed|fatal runtime error|thread panicked)'
$script:StampRe = [regex]'^(?<ts>\d{4}-\d{2}-\d{2}T[\d:.]+Z)\s'
$script:FpsRe   = [regex]'(?<fps>[\d.]+) fps, (?<ms>[\d.]+) ms/frame.*?(?<draws>\d+) draws/frame, dropped (?<drop>[\d.]+) without a host pipeline \((?<making>[\d.]+) being made\) and (?<ind>[\d.]+) indirect'
$script:FpsLooseRe = [regex]'(?<fps>[\d.]+) fps, (?<ms>[\d.]+) ms/frame'
$script:VramRe  = [regex]'texture queue''s room:'

# LOAD patterns: regex with a count group; flagged when count > 0.
$script:LoadPats = @(
    @{ Re = [regex]'(?<c>[\d.]+) without a host pipeline';                 Label = 'draws dropped: no host pipeline' },
    @{ Re = [regex]'and (?<c>[\d.]+) indirect';                             Label = 'indirect draws dropped' },
    @{ Re = [regex]'(?<c>[\d.]+) indirect records a frame ran empty';      Label = 'indirect records ran empty' },
    @{ Re = [regex]'(?<c>[\d.]+) memory not there';                        Label = 'texture memory not there' },
    @{ Re = [regex]'(?<c>[\d.]+) no more of it there';                      Label = 'texture memory partly gone' },
    @{ Re = [regex]'(?<c>[\d.]+) held back for room';                       Label = 'texture held back for room' },
    @{ Re = [regex]'(?<c>[\d.]+) passed over unmapped';                     Label = 'texture passed over unmapped' },
    @{ Re = [regex]'(?<c>[\d.]+) uploads of textures not all mapped';       Label = 'uploads not all mapped' },
    @{ Re = [regex]'(?<c>[\d.]+) looks that found no more mapped';          Label = 'looks found no more mapped' },
    @{ Re = [regex]'(?<c>[\d.]+) made slots found unmapped';                Label = 'slots found unmapped, made null' },
    @{ Re = [regex]'(?<c>[\d.]+) slots made stale';                         Label = 'texture slots made stale' },
    @{ Re = [regex]'(?<c>[\d.]+) waiting for their memory';                 Label = 'textures waiting for memory' },
    @{ Re = [regex]'(?<c>[\d.]+) uploaded in part';                         Label = 'textures uploaded in part' },
    @{ Re = [regex]'(?<c>[\d.]+) pages not there';                          Label = 'readback pages not there' },
    @{ Re = [regex]'(?<c>[\d.]+) of them not all there';                    Label = 'heap record pages not all there' },
    @{ Re = [regex]'upscalings by DLSS, (?<c>[\d.]+) failed';               Label = 'DLSS upscaling failures' },
    @{ Re = [regex]'(?<c>[\d.]+) submissions refused and waited';           Label = 'submissions refused, waited' },
    @{ Re = [regex]'(?<c>[\d.]+) times not given back';                     Label = 'depth planes not given back' },
    @{ Re = [regex]'left null as the host would refuse them: (?<c>[\d.]+)'; Label = 'buffer views refused, left null' }
)

$script:Counters = @{
    Windows = 0; Slow = 0; Bugs = 0; Load = 0; Fps = 0; Vram = 0
    Over50 = 0; Over100 = 0; Samples = 0; Events = 0; Lines = 0
}
$script:LinesSinceSample = 0
$script:TopSlow = New-Object System.Collections.ArrayList

function Write-Entry([string]$Text) {
    [System.IO.File]::AppendAllText($DebugPath, $Text + [Environment]::NewLine)
}

function Get-TimePrefix([string]$Raw) {
    $m = $script:StampRe.Match($Raw)
    if ($m.Success) { return '[' + $m.Groups['ts'].Value + ']' }
    return '[' + [DateTime]::UtcNow.ToString('yyyy-MM-ddTHH:mm:ss.fffZ') + ']'
}

# Returns an array of entry strings for interesting lines (may be empty).
function ConvertTo-Entry([string]$Raw) {
    $line = Remove-Ansi $Raw
    if ([string]::IsNullOrWhiteSpace($line)) { return @() }
    $ts   = Get-TimePrefix $line
    $body = $script:StampRe.Replace($line, '').Trim()

    # --- frame-time windows -------------------------------------------------
    $fm = $script:FrameRe.Match($line)
    if ($fm.Success) {
        $script:Counters.Windows++
        $max = To-Double $fm.Groups['max'].Value
        $o50 = [int]$fm.Groups['o50'].Value; $o100 = [int]$fm.Groups['o100'].Value
        $script:Counters.Over50 += $o50; $script:Counters.Over100 += $o100
        [void]$script:TopSlow.Add($max)
        $slow = ($max -gt $FrameThresholdMs) -or ($o50 -gt 0) -or ($o100 -gt 0)
        if ($slow) { $script:Counters.Slow++ }
        if (-not $slow -and -not $AllFrames) { return @() }
        $tag = if ($slow) { 'SLOW' } else { 'FRAME' }
        return @(('{0} {1,4} {2} frames | median {3} ms | p95 {4} | p99 {5} | longest {6} ms | over50 {7} | over100 {8} | threshold {9} ms' -f `
            $ts, $tag, $fm.Groups['n'].Value, $fm.Groups['med'].Value, `
            $fm.Groups['p95'].Value, $fm.Groups['p99'].Value, $max, $o50, $o100, $FrameThresholdMs))
    }

    # --- fps / frame summary line ------------------------------------------
    if ($line -match ' fps, [\d.]+ ms/frame') {
        $script:Counters.Fps++
        $fpsM = $script:FpsRe.Match($line)
        if ($fpsM.Success) {
            $fps  = To-Double $fpsM.Groups['fps'].Value
            $drop = To-Double $fpsM.Groups['drop'].Value
            $ind  = To-Double $fpsM.Groups['ind'].Value
            $tag  = 'FPS '
            if ($fps -lt $MinFps) { $tag = 'SLOW' }
            elseif ($drop -gt 0 -or $ind -gt 0) { $tag = 'LOAD' }
            if ($drop -gt 0 -or $ind -gt 0) { $script:Counters.Load++ }
            $e = ('{0} {1,4} {2} fps | {3} ms/frame | draws {4} | pipeline drops {5} ({6} building) | indirect drops {7} | minfps {8}' -f `
                $ts, $tag, $fpsM.Groups['fps'].Value, $fpsM.Groups['ms'].Value, `
                $fpsM.Groups['draws'].Value, $fpsM.Groups['drop'].Value, `
                $fpsM.Groups['making'].Value, $fpsM.Groups['ind'].Value, $MinFps)
            return @($e)
        }
        $lm = $script:FpsLooseRe.Match($line)
        if ($lm.Success) {
            $tag = if ((To-Double $lm.Groups['fps'].Value) -lt $MinFps) { 'SLOW' } else { 'FPS ' }
            return @(('{0} {1,4} {2} fps | {3} ms/frame | minfps {4} (unparsed tail)' -f `
                $ts, $tag, $lm.Groups['fps'].Value, $lm.Groups['ms'].Value, $MinFps))
        }
        return @()
    }

    # --- VRAM / texture-queue room -----------------------------------------
    if ($script:VramRe.IsMatch($line)) {
        $script:Counters.Vram++
        return @(('{0} VRAM {1}' -f $ts, $body))
    }

    # --- bugs / crashes -----------------------------------------------------
    $lm2 = $script:LevelRe.Match($line)
    if ($lm2.Success) {
        $script:Counters.Bugs++
        return @(('{0} BUG  {1} {2}' -f $ts, $lm2.Groups['level'].Value, $lm2.Groups['rest'].Value.Trim()))
    }
    if ($script:CrashRe.IsMatch($line)) {
        $script:Counters.Bugs++
        return @(('{0} BUG  CRASH {1}' -f $ts, $body))
    }

    # --- load failures (only when the count is non-zero) --------------------
    foreach ($p in $script:LoadPats) {
        $m = $p.Re.Match($body)
        if ($m.Success) {
            $c = $m.Groups['c']
            if ($c.Success -and (To-Double $c.Value) -gt 0) {
                $script:Counters.Load++
                return @(('{0} LOAD {1} ({2}) | {3}' -f $ts, $p.Label, $c.Value, $body))
            }
            return @()   # matched the shape but count is zero: noise
        }
    }
    return @()
}

# ---------------------------------------------------------------------------
# Tailing
# ---------------------------------------------------------------------------

$script:TailState = @{}

function Get-NewLines([string]$Path) {
    $st = $script:TailState[$Path]
    if (-not (Test-Path -LiteralPath $Path)) { return @() }
    $fs = [System.IO.File]::Open($Path, [System.IO.FileMode]::Open,
            [System.IO.FileAccess]::Read,
            ([System.IO.FileShare]::ReadWrite -bor [System.IO.FileShare]::Delete))
    try {
        if ($fs.Length -lt $st.Offset) { $st.Offset = 0L; $st.Rest = '' }
        if ($fs.Length -eq $st.Offset) { return @() }
        $fs.Seek($st.Offset, [System.IO.SeekOrigin]::Begin) | Out-Null
        $sr = New-Object System.IO.StreamReader($fs)
        $chunk = $sr.ReadToEnd()
        $st.Offset = $fs.Position
        $text = $st.Rest + $chunk
        $lines = New-Object System.Collections.ArrayList
        $cut = $text.LastIndexOf("`n")
        if ($cut -lt 0) {
            $st.Rest = $text
        } else {
            foreach ($l in ($text.Substring(0, $cut) -split "`n")) {
                [void]$lines.Add($l.TrimEnd("`r"))
            }
            $st.Rest = $text.Substring($cut + 1)
        }
        return $lines.ToArray()
    } finally { $fs.Dispose() }
}

# ---------------------------------------------------------------------------
# Perf sampling / event log
# ---------------------------------------------------------------------------

$script:PerfHeader = 'time,cpu_pct,avail_mb,committed_mb,disk_read_Bps,gpu_util_max_pct,gpu_util_sum_pct,vram_dedicated_mb,victory_cpu_s,victory_ws_mb,game_cpu_s,game_ws_mb,log_lines_per_s'

function Get-PerfRow {
    $cpu = ''; $avail = ''; $comm = ''; $disk = ''
    try {
        $c = Get-Counter @('\Processor(_Total)\% Processor Time', '\Memory\Available MBytes',
                           '\Memory\Committed Bytes', '\PhysicalDisk(_Total)\Disk Read Bytes/sec') -ErrorAction Stop
        foreach ($s in $c.CounterSamples) {
            switch -Wildcard ($s.Path) {
                '*% Processor Time*'      { $cpu   = ('{0:F1}' -f $s.CookedValue) }
                '*Available MBytes*'      { $avail = ('{0:F0}' -f $s.CookedValue) }
                '*Committed Bytes*'       { $comm  = ('{0:F0}' -f ($s.CookedValue / 1MB)) }
                '*Disk Read Bytes*'       { $disk  = ('{0:F0}' -f $s.CookedValue) }
            }
        }
    } catch { }

    $gpuMax = ''; $gpuSum = ''; $vram = ''
    try {
        $g = Get-Counter '\GPU Engine(*)\Utilization Percentage' -ErrorAction Stop
        $vals = @($g.CounterSamples | ForEach-Object { $_.CookedValue } | Where-Object { $_ -ge 0 })
        if ($vals.Count) {
            $gpuMax = ('{0:F1}' -f ($vals | Measure-Object -Maximum).Maximum)
            $gpuSum = ('{0:F1}' -f ($vals | Measure-Object -Sum).Sum)
        }
    } catch { }
    try {
        $v = Get-Counter '\GPU Adapter Memory(*)\Dedicated Usage' -ErrorAction Stop
        $maxV = ($v.CounterSamples | ForEach-Object { $_.CookedValue } | Measure-Object -Maximum).Maximum
        if ($null -ne $maxV) { $vram = ('{0:F0}' -f ($maxV / 1MB)) }
    } catch { }

    $vCpu = ''; $vWs = ''; $gCpu = ''; $gWs = ''
    foreach ($nm in @('victory', 'game_scarlett_master')) {
        $p = @(Get-Process -Name $nm -ErrorAction SilentlyContinue)
        if ($p.Count) {
            $cpuS = ('{0:F1}' -f (($p | ForEach-Object { if ($null -ne $_.CPU) { $_.CPU } else { 0 } } | Measure-Object -Sum).Sum))
            $ws   = ('{0:F0}' -f (($p | ForEach-Object { $_.WorkingSet64 } | Measure-Object -Sum).Sum / 1MB))
            if ($nm -eq 'victory') { $vCpu = $cpuS; $vWs = $ws } else { $gCpu = $cpuS; $gWs = $ws }
        }
    }
    $lineRate = ''
    if ($script:SampleSeconds -gt 0 -and $script:Counters.Lines -ge 0) {
        $lineRate = '{0:F1}' -f ($script:LinesSinceSample / [double]$script:SampleSeconds)
        $script:LinesSinceSample = 0
    }
    return ('{0},{1},{2},{3},{4},{5},{6},{7},{8},{9},{10},{11},{12}' -f `
        (Get-Date -Format 'yyyy-MM-dd HH:mm:ss'), $cpu, $avail, $comm, $disk, `
        $gpuMax, $gpuSum, $vram, $vCpu, $vWs, $gCpu, $gWs, $lineRate)
}

$script:EventCursor = $null
function Get-NewEvents {
    $since = $script:EventCursor
    $script:EventCursor = Get-Date
    if (-not $since) { return }   # first call: establish cursor only
    $found = @()
    foreach ($logName in @('System', 'Application')) {
        try {
            $ev = @(Get-WinEvent -FilterHashtable @{ LogName = $logName; StartTime = $since } -ErrorAction Stop |
                    Where-Object { $_.Level -le 3 })
            $found += $ev
        } catch { }
    }
    foreach ($e in $found) {
        $msg = ($e.Message -replace '\s+', ' ')
        if ($msg.Length -gt 300) { $msg = $msg.Substring(0, 300) + '...' }
        $entry = ('{0} [{1}] {2}/{3} id={4} {5}: {6}' -f `
            ('[' + $e.TimeCreated.ToString('yyyy-MM-ddTHH:mm:ss') + ']'), `
            $e.LevelDisplayName, $e.LogName, $e.ProviderName, $e.Id, $e.MachineName, $msg)
        [System.IO.File]::AppendAllText($EventsLog, $entry + [Environment]::NewLine)
        $script:Counters.Events++
        if ($e.Level -le 2) {
            Write-Entry ('{0} EVT  {1}' -f ('[' + $e.TimeCreated.ToString('yyyy-MM-ddTHH:mm:ss') + ']'), $entry)
            Write-Host ('EVT ' + $entry)
        }
    }
}

function Rotate-PreviousRun {
    # Keep earlier sessions: move existing outputs into runs\<stamp>\ instead of
    # appending over them. Returns silently if there is nothing to rotate.
    $stale = @()
    foreach ($f in @($DebugPath, $PerfCsv, $EventsLog, $RawLog,
                     (Join-Path $OutDir 'manifest.json'), (Join-Path $OutDir 'manifest.txt'))) {
        if ((Test-Path -LiteralPath $f) -and ((Get-Item -LiteralPath $f).Length -gt 0)) { $stale += $f }
    }
    foreach ($d in @((Join-Path $OutDir 'crash-dumps'))) {
        if (Test-Path -LiteralPath $d) { $stale += $d }
    }
    if (-not $stale.Count) { return }
    $stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
    $dest = Join-Path (Join-Path $OutDir 'runs') $stamp
    New-Item -ItemType Directory -Path $dest -Force | Out-Null
    foreach ($f in $stale) {
        Move-Item -LiteralPath $f -Destination $dest -ErrorAction SilentlyContinue
    }
    Write-Host ('previous run archived to {0}' -f $dest)
}

# ---------------------------------------------------------------------------
# Session manifest
# ---------------------------------------------------------------------------

function Write-Manifest {
    $gpu = @(Get-CimInstance Win32_VideoController -ErrorAction SilentlyContinue | ForEach-Object {
        [pscustomobject]@{ Name = $_.Name; DriverVersion = $_.DriverVersion; DriverDate = '' + $_.DriverDate;
                           AdapterRAMMB = [math]::Round($_.AdapterRAM / 1MB); VideoProcessor = $_.VideoProcessor }
    })
    $os = Get-CimInstance Win32_OperatingSystem -ErrorAction SilentlyContinue
    $cpu = Get-CimInstance Win32_Processor -ErrorAction SilentlyContinue | Select-Object -First 1
    $hashes = @()
    $gameCandidates = @(
        (Join-Path $Root 'game_scarlett_master.exe'),
        (Join-Path $OutDir 'game_scarlett_master.exe'),
        (Join-Path $ReportHome 'game_scarlett_master.exe')
    ) | Select-Object -Unique
    foreach ($f in @($VictoryExe) + $gameCandidates) {
        if (Test-Path -LiteralPath $f) {
            $h = Get-FileHash -LiteralPath $f -Algorithm SHA256
            $item = Get-Item -LiteralPath $f
            $hashes += [pscustomobject]@{ Path = $f; SHA256 = $h.Hash; Bytes = $item.Length }
        }
    }
    $envs = @{}
    Get-ChildItem env: | Where-Object { $_.Name -like 'VICTORY*' -or $_.Name -eq 'RUST_BACKTRACE' } |
        ForEach-Object { $envs[$_.Name] = $_.Value }
    $man = [pscustomobject]@{
        captured       = (Get-Date -Format 'o')
        os             = if ($os) { $os.Caption + ' ' + $os.Version + ' build ' + $os.BuildNumber } else { '?' }
        cpu            = if ($cpu) { $cpu.Name } else { '?' }
        ram_mb         = if ($os) { [math]::Round($os.TotalVisibleMemorySize / 1KB) } else { 0 }
        gpus           = $gpu
        exes           = $hashes
        victory_env    = $envs
        mode           = $PSCmdlet.ParameterSetName
        game_args      = @($GameArgs)
        threshold_ms   = $FrameThresholdMs
        min_fps        = $MinFps
        deep_flags     = -not $Basic
    }
    $man | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath (Join-Path $OutDir 'manifest.json') -Encoding UTF8
    $man | Format-List | Out-String | Set-Content -LiteralPath (Join-Path $OutDir 'manifest.txt') -Encoding UTF8
}

function Merge-RawLogs {
    # Stream, don't slurp: session logs can reach hundreds of MB.
    $parts = @()
    foreach ($f in @((Join-Path $OutDir 'victory-console.out.log'),
                     (Join-Path $OutDir 'victory-console.err.log'),
                     (Join-Path $OutDir 'victory-run.log'))) {
        if (Test-Path -LiteralPath $f) { $parts += $f }
    }
    if ($PSCmdlet.ParameterSetName -eq 'Tail' -and (Test-Path -LiteralPath $LogPath)) {
        if ($parts -notcontains $LogPath) { $parts += $LogPath }
    }
    if (-not $parts.Count) { return }
    $out = [System.IO.StreamWriter]::new($RawLog, $false)
    try {
        foreach ($p in $parts) {
            $out.WriteLine("===== $p =====")
            $in = [System.IO.StreamReader]::new($p)
            try {
                while ($null -ne ($line = $in.ReadLine())) { $out.WriteLine($line) }
            } finally { $in.Dispose() }
        }
    } finally { $out.Dispose() }
}

# ---------------------------------------------------------------------------
# Main loop
# ---------------------------------------------------------------------------

function Watch-Loop([string[]]$Paths, [scriptblock]$Done) {
    foreach ($p in $Paths) {
        if (-not $script:TailState.ContainsKey($p)) {
            $script:TailState[$p] = @{ Offset = 0L; Rest = '' }
        }
    }
    $lastSample = Get-Date
    $lastEvent  = Get-Date
    try {
        while ($true) {
            foreach ($p in $Paths) {
                foreach ($raw in (Get-NewLines $p)) {
                    $script:Counters.Lines++
                    $script:LinesSinceSample++
                    foreach ($entry in (ConvertTo-Entry $raw)) {
                        Write-Entry $entry
                        Write-Host $entry
                    }
                }
            }
            $now = Get-Date
            if (($now - $lastSample).TotalSeconds -ge $SampleSeconds) {
                $row = Get-PerfRow
                [System.IO.File]::AppendAllText($PerfCsv, $row + [Environment]::NewLine)
                $script:Counters.Samples++
                $lastSample = $now
            }
            if (($now - $lastEvent).TotalSeconds -ge 10) { Get-NewEvents; $lastEvent = $now }
            if ($Done -and (& $Done)) { break }
            Start-Sleep -Milliseconds $PollMs
        }
    } finally {
        Write-Summary
    }
}

function Merge-CrashDumps {
    # Harvest any WER crash dumps produced during the session (best effort).
    $dumpDirs = @((Join-Path $env:LOCALAPPDATA 'CrashDumps'),
                  (Join-Path $env:TEMP 'victory-dumps'))
    $dest = Join-Path $OutDir 'crash-dumps'
    foreach ($d in $dumpDirs) {
        if (-not (Test-Path -LiteralPath $d)) { continue }
        $dumps = @(Get-ChildItem -LiteralPath $d -File -ErrorAction SilentlyContinue |
                   Where-Object { $_.Name -match 'victory|game_scarlett|\.dmp$' -and $_.LastWriteTime -gt (Get-Date).AddHours(-12) })
        if ($dumps.Count) {
            if (-not (Test-Path -LiteralPath $dest)) { New-Item -ItemType Directory -Path $dest | Out-Null }
            foreach ($f in $dumps) {
                Copy-Item -LiteralPath $f.FullName -Destination $dest -ErrorAction SilentlyContinue
                Write-Entry ('{0} DUMP {1} ({2} KB)' -f '[end]', $f.Name, [math]::Round($f.Length / 1KB))
            }
        }
    }
}

function Write-Summary {
    $c = $script:Counters
    $sorted = @($script:TopSlow | Sort-Object -Descending | Select-Object -First 10)
    $top = if ($sorted.Count) { ($sorted -join ', ') + ' ms' } else { 'none' }
    try { Get-NewEvents } catch { }
    Write-Entry ''
    Write-Entry ('{0} SUMMARY report windows {1} | slow frames {2} | low-fps+load fps-lines {3} | load failures {4} | bugs {5} | windows-event errors {6}' -f `
        '[end]', $c.Windows, $c.Slow, $c.Fps, $c.Load, $c.Bugs, $c.Events)
    Write-Entry ('{0} frames over 50 ms {1} | over 100 ms {2} | threshold {3} ms | minfps {4}' -f `
        '[end]', $c.Over50, $c.Over100, $FrameThresholdMs, $MinFps)
    Write-Entry ('{0} slowest windows (longest frame each): {1}' -f '[end]', $top)
    Write-Entry ('{0} log lines seen {1} | perf samples {2}' -f '[end]', $c.Lines, $c.Samples)
    Merge-CrashDumps
    if ($c.Slow -eq $c.Windows -and $c.Windows -gt 2 -and $c.Over50 -eq 0) {
        $hint = '[end] every window exceeded the threshold but none over 50 ms; if the title is capped at 30 fps (median ~33.3 ms) re-run with -FrameThresholdMs 35'
        Write-Entry $hint
        Write-Host $hint
    }
    Merge-RawLogs
    Write-Host ''
    Write-Host ('debug:  {0}' -f $DebugPath)
    Write-Host ('raw:    {0}' -f $RawLog)
    Write-Host ('perf:   {0}' -f $PerfCsv)
    Write-Host ('events: {0}' -f $EventsLog)
}

# ---------------------------------------------------------------------------
# Modes
# ---------------------------------------------------------------------------

if ($SelfTest) {
    $esc = [char]27
    $T = '2026-11-29T05:02:00.000000Z'
    $samples = @(
        "$esc[2m${T}$esc[0m $esc[32m INFO$esc[0m victory_gpu::frame_times: frame times: 31 frames, median 33.3 ms, p95 35.2, p99 37.3, longest 37.3; 0 over 50 ms, 0 over 100 ms",
        "${T}  INFO victory_gpu::frame_times: frame times: 60 frames, median 16.5 ms, p95 16.9, p99 17.2, longest 16.9; 0 over 50 ms, 0 over 100 ms",
        "${T}  INFO victory_gpu::host: the relay per frame (VICTORY_RELAY=1): noise that must be dropped",
        "${T} ERROR victory_gpu::host: host GPU device removed after 12 submissions sent ahead (VICTORY_LATE_WAIT=1) of 4",
        "${T}  WARN victory_gpu::land: a job of landing panicked",
        "thread 'victory-submit' panicked at src/host.rs:1234: index out of bounds",
        "${T}  INFO victory_gpu::host: 30.4 fps, 32.9 ms/frame (0.3 preparing: x), 13 draws/frame, dropped 0 without a host pipeline (0 being made) and 0 indirect (0 of all these left out on purpose)",
        "${T}  INFO victory_gpu::host: 8.1 fps, 123.4 ms/frame (2.0 preparing: x), 4 draws/frame, dropped 7 without a host pipeline (3 being made) and 2 indirect (0 left out)",
        "${T}  INFO victory_gpu::host: the texture queue's room: 1688 MB in use - 24 MB free in texture blocks + 850 MB kept + 2736 MB kept = 5250 MB against a line of 8940 MB: room",
        "${T}  INFO victory_gpu::host: slots taken 12: 0 looked at again and unchanged, 4 memory not there, 2 no more of it there, 3 held back for room, 0 the same as their host copy",
        "${T}  INFO victory_gpu::host: slots taken 12: 0 looked at again and unchanged, 0 memory not there, 0 no more of it there, 0 held back for room, 0 the same as their host copy",
        "${T}  INFO victory_gpu::host: 0.00 indirect records a frame ran empty for want of their list's budget (2^27), the largest cost of one 0 (0: under 2^22)"
    )
    Write-Host 'SelfTest: parser output (noise lines must vanish):'
    foreach ($s in $samples) {
        foreach ($e in (ConvertTo-Entry $s)) { Write-Host ('  ' + $e) }
    }
    $c = $script:Counters
    Write-Host ''
    Write-Host ('windows {0}, slow {1}, fps-lines {2}, load {3}, bugs {4}, vram {5}, over50 {6}, over100 {7}' -f `
        $c.Windows, $c.Slow, $c.Fps, $c.Load, $c.Bugs, $c.Vram, $c.Over50, $c.Over100)
    if ($c.Windows -ne 2)   { throw 'SelfTest FAILED: expected 2 frame windows' }
    if ($c.Slow -ne 1)      { throw 'SelfTest FAILED: expected exactly 1 slow window' }
    if ($c.Bugs -ne 3)      { throw 'SelfTest FAILED: expected 3 bugs' }
    if ($c.Fps -ne 2)       { throw 'SelfTest FAILED: expected 2 fps lines' }
    if ($c.Load -ne 2)      { throw 'SelfTest FAILED: expected 2 load failures (texture stall + pipeline drops)' }
    if ($c.Vram -ne 1)      { throw 'SelfTest FAILED: expected 1 vram line' }
    Write-Host 'SelfTest PASSED'
    return
}

# ---- real run -------------------------------------------------------------

Rotate-PreviousRun
Set-Content -LiteralPath $PerfCsv -Value $script:PerfHeader -Encoding UTF8
Write-Manifest
Write-Entry ('{0} victory-watch start | source: {1} | threshold {2} ms | minfps {3} | deep {4} | {5}' -f `
    '[run]', $(if ($PSCmdlet.ParameterSetName -eq 'Launch') { 'launch of ' + $VictoryExe } else { $LogPath }), `
    $FrameThresholdMs, $MinFps, (-not $Basic), (Get-Date -Format 'yyyy-MM-dd HH:mm:ss'))

if ($PSCmdlet.ParameterSetName -eq 'Launch') {
    $outLog = Join-Path $OutDir 'victory-console.out.log'
    $errLog = Join-Path $OutDir 'victory-console.err.log'
    $runLog = Join-Path $OutDir 'victory-run.log'

    # Ask Victory for its own log file; harmless if the value format is rejected
    # (you would see "VICTORY_LOG_FILE: no log file" and console capture still works).
    $env:VICTORY_LOG_FILE = $runLog
    $env:RUST_BACKTRACE = '1'
    if (-not $Basic) {
        # Extra diagnostic logging switches found in victory.exe's string table.
        # -Basic restores pristine behavior.
        # NOTE: VICTORY_GPU_TIMING is deliberately NOT set: host.rs:2820 forces
        # VICTORY_LATE_WAIT=0 when it is on, silently disabling the async
        # submission path and corrupting any perf measurement.
        $env:VICTORY_TIMER_LOG     = '1'
        $env:VICTORY_DSTORAGE_LOG  = '1'
        $env:VICTORY_STREAM_NOTICE = '1'
        $env:VICTORY_SHADER_CENSUS = '1'
        $env:VICTORY_POOL_STATS    = '1'
        $env:VICTORY_FAIL_DUMP     = '1'
    }

    if ($GameArgs -and $GameArgs.Count) {
        $proc = Start-Process -FilePath $VictoryExe -ArgumentList $GameArgs `
            -RedirectStandardOutput $outLog -RedirectStandardError $errLog -PassThru
    } else {
        $proc = Start-Process -FilePath $VictoryExe `
            -RedirectStandardOutput $outLog -RedirectStandardError $errLog -PassThru
    }
    Write-Host ('launched pid {0}' -f $proc.Id)
    Write-Host ('watching {0}' -f $outLog)
    Write-Host ('         {0}' -f $errLog)
    Write-Host ('         {0}' -f $runLog)

    $script:ExitSeen = $null
    $doneCheck = {
        if ($proc.HasExited) {
            if (-not $script:ExitSeen) { $script:ExitSeen = Get-Date; Write-Host 'process exited; draining logs...' }
            return (((Get-Date) - $script:ExitSeen).TotalSeconds -gt 15)
        }
        return $false
    }
    Watch-Loop -Paths @($outLog, $errLog, $runLog) -Done $doneCheck
} else {
    Write-Host ('tailing {0} (Ctrl+C to stop)' -f $LogPath)
    Watch-Loop -Paths @($LogPath) -Done $null
}
