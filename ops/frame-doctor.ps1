#requires -version 5.1
<#
.SYNOPSIS
  frame-doctor.ps1 -- the "why is my fps bad" answer machine for victory.

  Modes:
    -Run       Launch the game (stock launcher flow: victory.exe in the game
               folder, args passed through) with VICTORY_PROF=1 so the
               profiling backend writes windowed per-frame captures to
               %LOCALAPPDATA%\victory\prof\frame-profile-*.csv. While it runs:
               system perf is sampled every 2 s to perf.csv (CPU%, GPU engine
               util max/sum, dedicated VRAM, free RAM, ... - the same counters
               victory-watch.ps1 uses) and the play log is tailed so every
               play log line lands in the output dir. Everything is written to
               <kit>\doctor\<timestamp>\. When the game exits, -Analyze runs
               automatically and the report path is printed.
    -Analyze   (default when a doctor run dir exists) Parse the frame CSV +
               play log + perf CSV of a doctor run dir and write report.md:
               window timeline ("average over the last 3 seconds, every 15
               seconds" - the capture windows the profiler writes), frame-time
               distribution, ranked bucket table (slow vs fast frames),
               worst-frame table, correlations (GPU-bound or CPU-bound?),
               counter trends, between-window gaps, a plain-English GLOSSARY
               for every column, and a verdict with cause rules. With
               -Baseline <report dir> a per-bucket A/B delta table is added.
    -SelfTest  Generate a synthetic windowed frame CSV + play log + perf CSV
               (10 frames, one slow frame, two windows) and run the real
               analyzer over it to prove the pipeline works.

  The profiling backend writes WINDOWED captures: every ~15 s a 3 s slice of
  complete per-frame rows (0.01 ms resolution) with a window_id column and
  `# window <n> began at <ts>` comment rows; gaps between windows have no
  rows. This script slices the CSV by window_id (or by timestamp gaps > 10 s
  when the column is missing) and reports per window and per frame.

  Columns are matched BY HEADER NAME - the CSV may have extra or missing
  columns and the analysis still works.

.EXAMPLE
  .\frame-doctor.ps1 -Run                 # play, capture, then report
  .\frame-doctor.ps1 -Run play --res 4k   # pass launcher args through
  .\frame-doctor.ps1 -Analyze             # newest doctor\<timestamp> dir
  .\frame-doctor.ps1 -Analyze -RunDir .\doctor\20261129-054300
  .\frame-doctor.ps1 -Analyze -Baseline .\doctor\20261128-201500
  .\frame-doctor.ps1 -SelfTest

.NOTES
  PS 5.1 compatible, no external modules. ANSI escapes are stripped from
  logs (\x1b\[[0-9;]*m). Exits with the report path printed.
#>
[CmdletBinding()]
param(
    [switch]$Run,
    [switch]$Analyze,
    [switch]$SelfTest,

    # Doctor run dir to analyze (default: the newest under <kit>\doctor).
    [string]$RunDir,

    # Baseline doctor run dir for A/B per-bucket deltas.
    [string]$Baseline,

    # victory.exe to launch (default: the one in the game folder).
    [string]$VictoryExe,

    # Launcher arguments passed through to victory.exe.
    [Parameter(ValueFromRemainingArguments = $true)]
    [string[]]$GameArgs,

    # Root for doctor run dirs (default: <script dir>\doctor).
    [string]$OutRoot,

    # System perf sampling interval in seconds.
    [int]$SampleSeconds = 2,

    # Slow-frame threshold: frame_ms above this counts as slow (75 ms).
    [double]$SlowMs = 75.0,

    # Stall threshold: frame_ms above this counts as a stall (100 ms).
    [double]$StallMs = 100.0,

    # Log poll interval in milliseconds.
    [int]$PollMs = 250
)

Set-StrictMode -Version 2
$ErrorActionPreference = 'Stop'

# ---------------------------------------------------------------------------
# Locations
# ---------------------------------------------------------------------------

$KitRoot = Split-Path -Parent $MyInvocation.MyCommand.Path
if (-not $KitRoot) { $KitRoot = (Get-Location).Path }
if ($OutRoot) { $DoctorRoot = $OutRoot } else { $DoctorRoot = Join-Path $KitRoot 'doctor' }
$GameDir   = 'C:\Users\green\Desktop\GTA6.Xbox.v1.0.2.1-CYBERLEEK'
$ProfDir   = Join-Path $env:LOCALAPPDATA 'victory\prof'
$VicLogDir = Join-Path $env:LOCALAPPDATA 'victory\logs'
$Inv = [System.Globalization.CultureInfo]::InvariantCulture

if (-not $VictoryExe) {
    $cand = Join-Path $GameDir 'victory.exe'
    if (Test-Path -LiteralPath $cand) { $VictoryExe = $cand }
    else { $VictoryExe = Join-Path $KitRoot 'victory.exe' }
}

# ---------------------------------------------------------------------------
# Small helpers
# ---------------------------------------------------------------------------

function Remove-Ansi([string]$Line) {
    return [regex]::Replace($Line, '\x1b\[[0-9;]*m', '')
}

# Invariant-culture string -> double, or $null when it is not a number.
function ConvertTo-N([string]$s) {
    if ($null -eq $s) { return $null }
    $s = $s.Trim().Trim('"')
    if ($s -eq '' -or $s -eq '-') { return $null }
    $d = 0.0
    if ([double]::TryParse($s, [System.Globalization.NumberStyles]::Float, $Inv, [ref]$d)) { return $d }
    return $null
}

function Format-N($v, [string]$fmt) {
    if ($null -eq $v) { return '--' }
    return ($fmt -f [double]$v)
}

# String -> UTC DateTime or $null. Handles ISO stamps and epoch s / ms.
function ConvertTo-Time([string]$s) {
    if ([string]::IsNullOrWhiteSpace($s)) { return $null }
    $s = $s.Trim().Trim('"')
    if ($s -match '^\d+(\.\d+)?$') {
        $v = [double]::Parse($s, $Inv)
        try {
            if ($v -gt 1e12) { return [DateTimeOffset]::FromUnixTimeMilliseconds([int64]$v).UtcDateTime }
            if ($v -gt 1e8)  { return [DateTimeOffset]::FromUnixTimeSeconds([int64]$v).UtcDateTime }
        } catch { }
        return $null
    }
    try {
        $styles = [System.Globalization.DateTimeStyles]::AssumeUniversal -bor [System.Globalization.DateTimeStyles]::AdjustToUniversal
        return [DateTime]::Parse($s, $Inv, $styles)
    } catch { return $null }
}

# Nearest-rank percentile over an already-sorted double array.
function Get-Percentile([double[]]$Sorted, [double]$P) {
    if ($null -eq $Sorted -or $Sorted.Count -eq 0) { return $null }
    $idx = [int][Math]::Ceiling($P / 100.0 * $Sorted.Count) - 1
    if ($idx -lt 0) { $idx = 0 }
    if ($idx -ge $Sorted.Count) { $idx = $Sorted.Count - 1 }
    return [double]$Sorted[$idx]
}

function Get-Stats($Values) {
    $list = New-Object System.Collections.ArrayList
    foreach ($v in @($Values)) { if ($null -ne $v) { [void]$list.Add([double]$v) } }
    $a = @($list.ToArray() | Sort-Object)
    $n = $a.Count
    $r = @{ N = $n; Mean = $null; Median = $null; P95 = $null; P99 = $null; Max = $null; Min = $null }
    if ($n -eq 0) { return $r }
    $sum = 0.0; foreach ($v in $a) { $sum += $v }
    $r.Mean   = $sum / $n
    $r.Median = Get-Percentile $a 50.0
    $r.P95    = Get-Percentile $a 95.0
    $r.P99    = Get-Percentile $a 99.0
    $r.Max    = [double]$a[$n - 1]
    $r.Min    = [double]$a[0]
    return $r
}

# Pearson correlation of two aligned double arrays (pairwise-complete).
function Get-Pearson($X, $Y) {
    $xs = New-Object System.Collections.ArrayList
    $ys = New-Object System.Collections.ArrayList
    $n = [Math]::Min(@($X).Count, @($Y).Count)
    for ($i = 0; $i -lt $n; $i++) {
        $a = @($X)[$i]; $b = @($Y)[$i]
        if ($null -ne $a -and $null -ne $b) { [void]$xs.Add([double]$a); [void]$ys.Add([double]$b) }
    }
    $m = $xs.Count
    if ($m -lt 3) { return $null }
    $sx = 0.0; $sy = 0.0
    for ($i = 0; $i -lt $m; $i++) { $sx += $xs[$i]; $sy += $ys[$i] }
    $mx = $sx / $m; $my = $sy / $m
    $num = 0.0; $dx2 = 0.0; $dy2 = 0.0
    for ($i = 0; $i -lt $m; $i++) {
        $dx = $xs[$i] - $mx; $dy = $ys[$i] - $my
        $num += $dx * $dy; $dx2 += $dx * $dx; $dy2 += $dy * $dy
    }
    if ($dx2 -le 0 -or $dy2 -le 0) { return $null }
    return $num / [Math]::Sqrt($dx2 * $dy2)
}

function Add-MdTable($Lines, [string[]]$Headers, $Rows) {
    [void]$Lines.Add('| ' + (($Headers | ForEach-Object { ('{0}' -f $_) -replace '\|', '/' }) -join ' | ') + ' |')
    [void]$Lines.Add('|' + (('-' * 3 + '|') * $Headers.Count))
    foreach ($r in @($Rows)) {
        $cells = @($r | ForEach-Object { ('{0}' -f $_) -replace '\|', '/' })
        [void]$Lines.Add('| ' + ($cells -join ' | ') + ' |')
    }
    [void]$Lines.Add('')
}

# ---------------------------------------------------------------------------
# Glossary (plain English) + cause cheat sheet
# Ordered: first pattern that matches the column name wins.
# ---------------------------------------------------------------------------

$script:GlossaryDefs = @(
    @{ Re = [regex]'(^|_|-)frame(_|ms|-)'; Text = 'total time for one frame, start to finish (stay under 16.7 ms for 60 fps, 33.3 ms for a 30 fps cap)' },
    @{ Re = [regex]'waiting_for_flights'; Text = 'CPU doing nothing: waiting for the GPU to finish earlier work it must not disturb' },
    @{ Re = [regex]'queue_wait';          Text = 'time waiting for room in the GPU work queue (backpressure: the GPU fell behind)' },
    @{ Re = [regex]'gpu_busy';            Text = 'real GPU rendering time per frame' },
    @{ Re = [regex]'list_steps_refresh';  Text = 'CPU->GPU coherence copies (Xbox games read system RAM directly; PC cannot)' },
    @{ Re = [regex]'write_watch_ask';     Text = 'asking Windows which memory pages the game wrote' },
    @{ Re = [regex]'write_watch_refresh'; Text = 're-arming Windows write-watch after the changed pages were copied' },
    @{ Re = [regex]'write_watch_copy';    Text = 'copying out the memory pages Windows reported as written' },
    @{ Re = [regex]'write_watch';         Text = 'Windows write-watch bookkeeping: tracking which memory pages the game wrote' },
    @{ Re = [regex]'heap_records';        Text = 'descriptor-heap bookkeeping: tracking the GPU resource handles the game creates' },
    @{ Re = [regex]'sweep';               Text = 'the once-a-second memory sweep: tidying up texture and buffer memory' },
    @{ Re = [regex]'fills';               Text = 'small constant-buffer copies and card-side copy steps' },
    @{ Re = [regex]'copy';                Text = 'small constant-buffer copies and card-side copy steps' },
    @{ Re = [regex]'submission';          Text = 'batches of GPU work sent per frame (4 is normal; 37 is overhead)' },
    @{ Re = [regex]'draw';                Text = 'draw calls issued per frame (each tells the GPU to draw something)' },
    @{ Re = [regex]'drop';                Text = 'draws dropped without a host pipeline (shader/pipeline not ready in time)' },
    @{ Re = [regex]'refresh';             Text = 'coherence refresh: re-syncing CPU-written data so the GPU can see it' },
    @{ Re = [regex]'upload';              Text = 'texture/buffer uploads into GPU memory' },
    @{ Re = [regex]'wait|stall|block';    Text = 'time blocked waiting on something outside this scope' }
)

function Get-Glossary([string]$Name) {
    if ([string]::IsNullOrWhiteSpace($Name)) { return '' }
    $n = $Name.ToLower()
    foreach ($d in $script:GlossaryDefs) {
        if ($d.Re.IsMatch($n)) { return $d.Text }
    }
    return ('time spent in the ''{0}'' scope of the frame loop (scope contents unknown to frame-doctor: add a one-line definition to $GlossaryDefs)' -f $Name)
}

function Get-Cause([string]$Name) {
    $n = $Name.ToLower()
    if ($n -match 'waiting_for_flights' -or $n -match 'queue_wait') { return 'GPU-bound (lower res / DLSS quality)' }
    if ($n -match 'list_steps_refresh') { return 'coherence copy tax (37 submissions / refresh asks)' }
    if ($n -match 'write_watch')        { return 'write-watch asks' }
    if ($n -match 'heap_records' -or $n -match 'sweep') { return 'sync/sweep churn' }
    if ($n -match 'gpu_busy')           { return 'real GPU load (DLAA native 1440p)' }
    if ($n -match 'submission')         { return 'submission overhead' }
    if ($n -match 'refresh')            { return 'coherence copy tax (37 submissions / refresh asks)' }
    if ($n -match 'fills' -or $n -match 'copy') { return 'constant-buffer / copy-step work' }
    return ('unmapped scope - investigate {0}' -f $Name)
}

# ---------------------------------------------------------------------------
# Frame CSV reader (windowed captures; columns matched by header name)
# ---------------------------------------------------------------------------
#
# The profiling backend writes: per-frame rows (frame_no, timestamp, frame_ms,
# scoped CPU buckets, gpu_busy_ms, counters) at 0.01 ms resolution, a
# window_id column, and `# window <n> began at <ts>` comment rows. Windows
# are slices of ~3 s every ~15 s; between windows there are no rows.
#
# Returns @{ Windows; AllRows; Buckets; Counters; TotalCol; GpuCol;
#            FrameNoCol; TimeCol; WindowCol; Notes; Path }
# Rows are hashtables: column name -> double|$null plus __no, __ts, __t, __tn.

function Read-FrameCsv([string]$Path) {
    $res = @{
        Path = $Path
        Windows = New-Object System.Collections.ArrayList
        AllRows = New-Object System.Collections.ArrayList
        Buckets = @(); Counters = @()
        TotalCol = $null; GpuCol = $null; FrameNoCol = $null; TimeCol = $null; WindowCol = $null
        Notes = New-Object System.Collections.ArrayList
    }
    $counterPat = [regex]'(submission|draw|drop|queue_wait|_count$|^count$|frames$)'
    $allLines = [System.IO.File]::ReadAllLines($Path)

    # ---- pass 1: find the header (first non-comment line) and classify ----
    $cols = @()
    $headerFound = $false
    foreach ($raw in $allLines) {
        $line = (Remove-Ansi $raw).TrimEnd("`r")
        if ([string]::IsNullOrWhiteSpace($line)) { continue }
        if ($line.TrimStart().StartsWith('#')) { continue }
        $cols = @($line -split ',' | ForEach-Object { $_.Trim().Trim('"') })
        for ($i = 0; $i -lt $cols.Count; $i++) {
            $n = $cols[$i].ToLower()
            if ($n -eq '') { $cols[$i] = ('col{0}' -f $i); $n = $cols[$i].ToLower() }
            if ($n -match '^(frame_no|frameno|frame_number|frame_num|frame)$') { if (-not $res.FrameNoCol) { $res.FrameNoCol = $cols[$i] }; continue }
            if ($n -match '^(timestamp|time|ts|t|when)$')                        { if (-not $res.TimeCol)    { $res.TimeCol    = $cols[$i] }; continue }
            if ($n -match '^(window_id|windowid|window|win|window_no)$')         { if (-not $res.WindowCol)  { $res.WindowCol  = $cols[$i] }; continue }
            if ($n -match '^(frame_ms|frame_time|frametime|frame_time_ms|ms_per_frame|total_ms)$') { if (-not $res.TotalCol) { $res.TotalCol = $cols[$i] }; continue }
            if ($n -match '^(gpu_busy_ms|gpu_busy|gpu_ms|gpu_time|gpu_render_ms)$')               { if (-not $res.GpuCol)   { $res.GpuCol   = $cols[$i] }; continue }
        }
        # buckets vs counters (everything not id/total/gpu)
        $buckets = New-Object System.Collections.ArrayList
        $counters = New-Object System.Collections.ArrayList
        foreach ($c in $cols) {
            if ($c -eq $res.FrameNoCol -or $c -eq $res.TimeCol -or $c -eq $res.WindowCol) { continue }
            if ($c -eq $res.TotalCol -or $c -eq $res.GpuCol) { continue }
            $n = $c.ToLower()
            if ($counterPat.IsMatch($n)) { [void]$counters.Add($c) } else { [void]$buckets.Add($c) }
        }
        $res.Buckets = @($buckets.ToArray())
        $res.Counters = @($counters.ToArray())
        $headerFound = $true
        break
    }
    if (-not $headerFound) { return $res }

    # ---- pass 2: stream comments + rows, grouping into windows -----------
    $curWin = $null
    $byId = @{}
    $pendingBegins = @{}   # window id (string) -> DateTime from comment rows
    $seenHeader = $false

    foreach ($raw in $allLines) {
        $line = (Remove-Ansi $raw).TrimEnd("`r")
        if ([string]::IsNullOrWhiteSpace($line)) { continue }

        if ($line.TrimStart().StartsWith('#')) {
            $m = [regex]::Match($line, '^\s*#\s*window\s+(?<id>\S+)\s+began\s+at\s+(?<ts>.+?)\s*$')
            if ($m.Success) {
                $t = ConvertTo-Time $m.Groups['ts'].Value
                $pendingBegins[$m.Groups['id'].Value] = $t
                if ($null -eq $res.WindowCol) {
                    # no window_id column: comment rows ARE the window boundaries
                    $curWin = @{ Id = $m.Groups['id'].Value; Began = $t; Rows = New-Object System.Collections.ArrayList }
                    [void]$res.Windows.Add($curWin)
                }
            } else {
                [void]$res.Notes.Add($line.Trim())
            }
            continue
        }

        if (-not $seenHeader) { $seenHeader = $true; continue }   # the header itself

        # --- data row ---
        $cells = @($line -split ',')
        $row = @{}
        for ($i = 0; $i -lt $cols.Count -and $i -lt $cells.Count; $i++) {
            $c = $cols[$i]
            if ($c -eq $res.TimeCol) {
                $rawt = $cells[$i].Trim().Trim('"')
                $row['__ts'] = $rawt
                $row['__t']  = ConvertTo-Time $rawt
                $row['__tn'] = ConvertTo-N $rawt
            } elseif ($c -eq $res.FrameNoCol) {
                $row['__no'] = ConvertTo-N $cells[$i]
            } elseif ($c -eq $res.WindowCol) {
                $row['__win'] = $cells[$i].Trim().Trim('"')
            } else {
                $row[$c] = ConvertTo-N $cells[$i]
            }
        }
        if (-not $row.ContainsKey('__win')) {
            if ($curWin) { $row['__win'] = [string]$curWin.Id } else { $row['__win'] = '' }
        }
        [void]$res.AllRows.Add($row)

        if ($null -ne $res.WindowCol) {
            $wid = [string]$row['__win']
            if ($wid -eq '') { $wid = '(blank)' }
            if (-not $byId.ContainsKey($wid)) {
                $byId[$wid] = @{ Id = $wid; Began = $null; Rows = New-Object System.Collections.ArrayList }
                [void]$res.Windows.Add($byId[$wid])
            }
            [void]$byId[$wid].Rows.Add($row)
        } elseif ($curWin) {
            [void]$curWin.Rows.Add($row)
        } else {
            $curWin = @{ Id = '1'; Began = $null; Rows = New-Object System.Collections.ArrayList }
            [void]$res.Windows.Add($curWin)
            [void]$curWin.Rows.Add($row)
        }
    }

    # attach comment "began at" times
    foreach ($w in $res.Windows) {
        if ($pendingBegins.ContainsKey([string]$w.Id)) { $w.Began = $pendingBegins[[string]$w.Id] }
        if ($null -eq $w.Began) {
            foreach ($r in $w.Rows) { if ($null -ne $r['__t']) { $w.Began = $r['__t']; break } }
        }
    }

    # fallback slicing: no window_id column and no comment rows -> gaps > 10 s
    if ($null -eq $res.WindowCol -and $pendingBegins.Count -eq 0 -and $res.AllRows.Count -gt 0) {
        $sliced = New-Object System.Collections.ArrayList
        $cur = $null
        $prevT = $null; $prevTn = $null
        $gapSeconds = 10.0
        foreach ($r in $res.AllRows) {
            $t = $r['__t']; $tn = $r['__tn']
            $newWindow = $false
            if ($null -eq $cur) { $newWindow = $true }
            elseif ($null -ne $t -and $null -ne $prevT) {
                if (([double]($t - $prevT).TotalSeconds) -gt $gapSeconds) { $newWindow = $true }
            } elseif ($null -ne $tn -and $null -ne $prevTn) {
                $d = [double]$tn - [double]$prevTn
                if ([Math]::Abs($tn) -gt 1e11) { $d = $d / 1000.0 }   # ms stamps
                if ($d -gt $gapSeconds) { $newWindow = $true }
            }
            if ($newWindow) {
                $cur = @{ Id = ([string]($sliced.Count + 1)); Began = $r['__t']; Rows = New-Object System.Collections.ArrayList }
                [void]$sliced.Add($cur)
            }
            [void]$cur.Rows.Add($r)
            if ($null -ne $t)  { $prevT = $t }
            if ($null -ne $tn) { $prevTn = $tn }
        }
        $res.Windows = $sliced
    }

    $res.Windows = @($res.Windows)
    $res.AllRows = @($res.AllRows)
    return $res
}

# All non-null doubles of one column across rows.
function Get-Col($Rows, [string]$Col) {
    if (-not $Col) { return ,@() }
    $vals = New-Object System.Collections.ArrayList
    foreach ($r in @($Rows)) {
        if ($r.ContainsKey($Col)) {
            $v = $r[$Col]
            if ($null -ne $v) { [void]$vals.Add([double]$v) }
        }
    }
    return ,@($vals.ToArray())
}

# ---------------------------------------------------------------------------
# Play-log parsing (frame-times lines; used for the between-window gaps)
# ---------------------------------------------------------------------------

$script:FrameTimesRe = [regex]'frame times: (?<n>\d+) frames, median (?<med>[\d.]+) ms, p95 (?<p95>[\d.]+), p99 (?<p99>[\d.]+), longest (?<max>[\d.]+); (?<o50>\d+) over 50 ms, (?<o100>\d+) over 100 ms'
$script:StampRe     = [regex]'(?<ts>\d{4}-\d{2}-\d{2}T[\d:.]+Z?)'

function Read-FrameTimes([string[]]$LogPaths) {
    $seen = @{}
    $out = New-Object System.Collections.ArrayList
    foreach ($p in @($LogPaths)) {
        if (-not $p -or -not (Test-Path -LiteralPath $p)) { continue }
        foreach ($raw in [System.IO.File]::ReadLines($p)) {
            $line = Remove-Ansi $raw
            $m = $script:FrameTimesRe.Match($line)
            if (-not $m.Success) { continue }
            if ($seen.ContainsKey($line)) { continue }
            $seen[$line] = $true
            $t = $null
            $sm = $script:StampRe.Match($line)
            if ($sm.Success) { $t = ConvertTo-Time $sm.Groups['ts'].Value }
            [void]$out.Add(@{
                T   = $t
                N   = ConvertTo-N $m.Groups['n'].Value
                Med = ConvertTo-N $m.Groups['med'].Value
                Max = ConvertTo-N $m.Groups['max'].Value
                O50 = ConvertTo-N $m.Groups['o50'].Value
                O100 = ConvertTo-N $m.Groups['o100'].Value
                Line = $line.Trim()
            })
        }
    }
    return ,@($out.ToArray())
}

# ---------------------------------------------------------------------------
# Perf CSV summary (optional input)
# ---------------------------------------------------------------------------

function Read-PerfSummary([string]$Path) {
    $r = @{ Found = $false; Samples = 0; CpuAvg = $null; CpuPeak = $null
            GpuMaxPeak = $null; GpuSumPeak = $null; VramPeakMb = $null; AvailMinMb = $null }
    if (-not $Path -or -not (Test-Path -LiteralPath $Path)) { return $r }
    $lines = [System.IO.File]::ReadAllLines($Path)
    if ($lines.Count -lt 2) { return $r }
    $hdr = @($lines[0] -split ',' | ForEach-Object { $_.Trim().ToLower() })
    $cpu = New-Object System.Collections.ArrayList
    $gpuMax = New-Object System.Collections.ArrayList
    $gpuSum = New-Object System.Collections.ArrayList
    $vram = New-Object System.Collections.ArrayList
    $avail = New-Object System.Collections.ArrayList
    for ($i = 1; $i -lt $lines.Count; $i++) {
        if ([string]::IsNullOrWhiteSpace($lines[$i])) { continue }
        $cells = @($lines[$i] -split ',')
        for ($j = 0; $j -lt $hdr.Count -and $j -lt $cells.Count; $j++) {
            $v = ConvertTo-N $cells[$j]
            if ($null -eq $v) { continue }
            switch -Regex ($hdr[$j]) {
                '^cpu_pct$'            { [void]$cpu.Add($v) }
                '^gpu_util_max_pct$'   { [void]$gpuMax.Add($v) }
                '^gpu_util_sum_pct$'   { [void]$gpuSum.Add($v) }
                '^vram_dedicated_mb$'  { [void]$vram.Add($v) }
                '^avail_mb$'           { [void]$avail.Add($v) }
            }
        }
    }
    $r.Found = ($cpu.Count -gt 0 -or $gpuMax.Count -gt 0)
    $r.Samples = $cpu.Count
    if ($cpu.Count)   { $r.CpuAvg = [double](($cpu | Measure-Object -Average).Average); $r.CpuPeak = [double](($cpu | Measure-Object -Maximum).Maximum) }
    if ($gpuMax.Count){ $r.GpuMaxPeak = [double](($gpuMax | Measure-Object -Maximum).Maximum) }
    if ($gpuSum.Count){ $r.GpuSumPeak = [double](($gpuSum | Measure-Object -Maximum).Maximum) }
    if ($vram.Count)  { $r.VramPeakMb = [double](($vram | Measure-Object -Maximum).Maximum) }
    if ($avail.Count) { $r.AvailMinMb = [double](($avail | Measure-Object -Minimum).Minimum) }
    return $r
}

# ---------------------------------------------------------------------------
# Analyzer core
# ---------------------------------------------------------------------------

function Get-WindowPhase($Rows, $TotalCol, $GpuCol, $Buckets) {
    $f = Get-Stats (Get-Col $Rows $TotalCol)
    if ($null -eq $f.Median -or $f.Median -le 0) { return 'n/a' }
    $waitsShare = 0.0
    foreach ($b in @($Buckets)) {
        if ($b -match 'waiting_for_flights|queue_wait') {
            $s = Get-Stats (Get-Col $Rows $b)
            if ($null -ne $s.Median) { $waitsShare = [Math]::Max($waitsShare, [double]$s.Median) }
        }
    }
    $waitsShare = $waitsShare / [double]$f.Median
    $gpuShare = 0.0
    if ($GpuCol) {
        $g = Get-Stats (Get-Col $Rows $GpuCol)
        if ($null -ne $g.Median) { $gpuShare = [double]$g.Median / [double]$f.Median }
    }
    $cpuSumMed = 0.0
    $sums = New-Object System.Collections.ArrayList
    foreach ($r in @($Rows)) {
        $s = 0.0
        foreach ($b in @($Buckets)) { if ($r.ContainsKey($b) -and $null -ne $r[$b]) { $s += [double]$r[$b] } }
        [void]$sums.Add($s)
    }
    if ($sums.Count) { $ss = Get-Stats @($sums.ToArray()); if ($null -ne $ss.Median) { $cpuSumMed = [double]$ss.Median } }
    $cpuShare = $cpuSumMed / [double]$f.Median

    if ($waitsShare -gt 0.5 -and $gpuShare -gt 0.5) { return 'GPU-BOUND' }
    if ($waitsShare -gt 0.5)                        { return 'DEPENDENCY-BOUND' }
    if ($gpuShare -gt 0.5)                          { return 'GPU-BOUND' }
    if ($cpuShare -gt 0.7)                          { return 'CPU-BOUND' }
    return 'MIXED'
}

function Invoke-Analyze([string]$Dir, [string]$BaselineDir) {
    if (-not (Test-Path -LiteralPath $Dir)) { throw ("run dir not found: {0}" -f $Dir) }

    # ---- locate inputs ----------------------------------------------------
    $frameCsv = $null
    foreach ($pat in @('frame-profile*.csv', 'doctor-frames*.csv')) {
        $c = @(Get-ChildItem -LiteralPath $Dir -Filter $pat -File -ErrorAction SilentlyContinue)
        if ($c.Count) { $frameCsv = ($c | Sort-Object LastWriteTime -Descending | Select-Object -First 1).FullName; break }
    }
    if (-not $frameCsv) {
        $c = @(Get-ChildItem -LiteralPath $Dir -Filter '*.csv' -File -ErrorAction SilentlyContinue |
               Where-Object { $_.Name -ne 'perf.csv' })
        if ($c.Count) { $frameCsv = ($c | Sort-Object LastWriteTime -Descending | Select-Object -First 1).FullName }
    }
    $frameCsvFallback = $false
    if (-not $frameCsv) {
        $c = @(Get-ChildItem -LiteralPath $ProfDir -Filter 'frame-profile*.csv' -File -ErrorAction SilentlyContinue)
        if ($c.Count) { $frameCsv = ($c | Sort-Object LastWriteTime -Descending | Select-Object -First 1).FullName; $frameCsvFallback = $true }
    }

    $logPaths = @()
    foreach ($name in @('play-log.txt', 'victory-run.log', 'victory-console.out.log', 'victory-console.err.log')) {
        $p = Join-Path $Dir $name
        if (Test-Path -LiteralPath $p) { $logPaths += $p }
    }
    $perfCsv = Join-Path $Dir 'perf.csv'

    $reportPath = Join-Path $Dir 'report.md'
    $L = New-Object System.Collections.ArrayList

    [void]$L.Add('# frame-doctor report')
    [void]$L.Add('')
    [void]$L.Add(('- run dir: `{0}`' -f $Dir))
    if ($frameCsv) {
        [void]$L.Add(('- frame CSV: `{0}`{1}' -f $frameCsv, $(if ($frameCsvFallback) { ' (from the live prof dir - not copied into the run dir)' } else { '' })))
    } else {
        [void]$L.Add('- frame CSV: **none found** - window/bucket sections below are empty')
    }
    [void]$L.Add(('- play log: {0}' -f $(if ($logPaths.Count) { ($logPaths | ForEach-Object { '`' + $_ + '`' }) -join ', ' } else { '**none found**' })))
    [void]$L.Add(('- thresholds: slow > {0} ms, stall > {1} ms' -f $SlowMs, $StallMs))
    [void]$L.Add(('- generated: {0}' -f (Get-Date -Format 'yyyy-MM-dd HH:mm:ss')))
    [void]$L.Add('')

    # ---- read frame data --------------------------------------------------
    $data = $null
    if ($frameCsv) {
        try { $data = Read-FrameCsv $frameCsv } catch {
            [void]$L.Add(('**frame CSV could not be parsed: {0}**' -f $_))
            $data = $null
        }
    }

    if ($data) {
        $totalCol = $data.TotalCol
        $gpuCol   = $data.GpuCol
        $buckets  = @($data.Buckets)
        $counters = @($data.Counters)
        $allRows  = @($data.AllRows)

        # =================== GLOSSARY =====================================
        [void]$L.Add('## Glossary (what every column means)')
        [void]$L.Add('')
        [void]$L.Add('Every table below uses these names. One line each, plain English:')
        [void]$L.Add('')
        $gl = New-Object System.Collections.ArrayList
        $seenCols = New-Object System.Collections.ArrayList
        if ($totalCol) { [void]$seenCols.Add($totalCol) }
        if ($gpuCol)   { [void]$seenCols.Add($gpuCol) }
        foreach ($b in $buckets)  { [void]$seenCols.Add($b) }
        foreach ($c in $counters) { [void]$seenCols.Add($c) }
        foreach ($c in $seenCols) {
            [void]$gl.Add(('| `{0}` | {1} |' -f $c, (Get-Glossary $c)))
        }
        [void]$L.Add('| column | what it means |')
        [void]$L.Add('|---|---|')
        foreach ($g in $gl) { [void]$L.Add($g) }
        [void]$L.Add('')

        # =================== WINDOW TIMELINE ==============================
        [void]$L.Add('## Window timeline (the primary view)')
        [void]$L.Add('')
        [void]$L.Add('The profiler captures a complete 3-second slice of frames every ~15 seconds (`window_id` + `# window <n> began at` rows).')
        [void]$L.Add('Each row below is one capture window: this is the "average over the last 3 seconds, every 15 seconds" view,')
        [void]$L.Add('with millisecond-precise per-frame data underneath (sections after this one).')
        [void]$L.Add('')

        $winRows = New-Object System.Collections.ArrayList
        $winStat = New-Object System.Collections.ArrayList
        $wIdx = 0
        foreach ($w in $data.Windows) {
            $wIdx++
            $rows = @($w.Rows)
            if (-not $rows.Count) { continue }
            $f = Get-Stats (Get-Col $rows $totalCol)
            $over75 = 0; $over100 = 0
            if ($totalCol) {
                foreach ($r in $rows) {
                    $v = $r[$totalCol]
                    if ($null -eq $v) { continue }
                    if ([double]$v -gt $SlowMs)  { $over75++ }
                    if ([double]$v -gt $StallMs) { $over100++ }
                }
            }
            # top buckets by median within this window
            $bmed = New-Object System.Collections.ArrayList
            foreach ($b in $buckets) {
                $s = Get-Stats (Get-Col $rows $b)
                if ($null -ne $s.Median -and [double]$s.Median -gt 0) {
                    [void]$bmed.Add(@{ N = $b; V = [double]$s.Median })
                }
            }
            $topB = @($bmed | Sort-Object { $_.V } -Descending | Select-Object -First 3 |
                      ForEach-Object { '{0} {1}' -f $_.N, (Format-N $_.V '{0:F2}') })
            $beganTxt = '--'
            if ($null -ne $w.Began) { $beganTxt = ([datetime]$w.Began).ToString('HH:mm:ss') }
            $phase = Get-WindowPhase $rows $totalCol $gpuCol $buckets
            [void]$winRows.Add(@(
                ('{0}' -f $w.Id), $beganTxt, ('{0}' -f $rows.Count),
                (Format-N $f.Mean '{0:F2}'), (Format-N $f.Median '{0:F2}'),
                (Format-N $f.P95 '{0:F2}'), (Format-N $f.Max '{0:F2}'),
                ('{0}' -f $over75), ('{0}' -f $over100), $phase,
                $(if ($topB.Count) { $topB -join ' | ' } else { '--' })
            ))
            [void]$winStat.Add(@{ Win = $w; Rows = $rows; Frame = $f; Phase = $phase; Over75 = $over75; Over100 = $over100; Index = $wIdx })
        }
        Add-MdTable $L @('window', 'began', 'frames', 'frame mean', 'frame median', 'frame p95', 'worst', ('>' + $SlowMs + 'ms'), ('>' + $StallMs + 'ms'), 'phase', 'top buckets (median ms)') $winRows

        if ($buckets.Count) {
            [void]$L.Add('### Per-window bucket medians (ms)')
            [void]$L.Add('')
            $matHdr = @('window') + $buckets
            $matRows = New-Object System.Collections.ArrayList
            foreach ($ws in $winStat) {
                $cells = New-Object System.Collections.ArrayList
                [void]$cells.Add(('{0}' -f $ws.Win.Id))
                foreach ($b in $buckets) {
                    $s = Get-Stats (Get-Col $ws.Rows $b)
                    [void]$cells.Add((Format-N $s.Median '{0:F2}'))
                }
                [void]$matRows.Add(@($cells.ToArray()))
            }
            Add-MdTable $L $matHdr $matRows

            [void]$L.Add('### Per-window bucket detail (mean / median / p95 ms)')
            [void]$L.Add('')
            foreach ($ws in $winStat) {
                $beganTxt = '--'
                if ($null -ne $ws.Win.Began) { $beganTxt = ([datetime]$ws.Win.Began).ToString('HH:mm:ss') }
                [void]$L.Add(('- **window {0}** @ {1}: {2} frames, frame median {3} ms, phase {4}' -f `
                    $ws.Win.Id, $beganTxt, $ws.Rows.Count, (Format-N $ws.Frame.Median '{0:F2}'), $ws.Phase))
                $dRows = New-Object System.Collections.ArrayList
                $fmed = 0.0
                if ($null -ne $ws.Frame.Median) { $fmed = [double]$ws.Frame.Median }
                foreach ($b in ($buckets | Sort-Object { $_ })) {
                    $s = Get-Stats (Get-Col $ws.Rows $b)
                    $share = '--'
                    if ($fmed -gt 0 -and $null -ne $s.Median) { $share = ('{0:F1}%' -f (100.0 * [double]$s.Median / $fmed)) }
                    [void]$dRows.Add(@($b, (Format-N $s.Mean '{0:F2}'), (Format-N $s.Median '{0:F2}'), (Format-N $s.P95 '{0:F2}'), $share))
                }
                Add-MdTable $L @('bucket', 'mean', 'median', 'p95', '% of frame median') $dRows
            }
        }

        # =================== FRAME-TIME DISTRIBUTION =======================
        [void]$L.Add('## Frame-time distribution (all captured frames)')
        [void]$L.Add('')
        $fAll = Get-Stats (Get-Col $allRows $totalCol)
        $over75 = 0; $over100 = 0
        foreach ($r in $allRows) {
            $v = $r[$totalCol]
            if ($null -eq $v) { continue }
            if ([double]$v -gt $SlowMs)  { $over75++ }
            if ([double]$v -gt $StallMs) { $over100++ }
        }
        $distRows = @(
            @('frames captured', ('{0}' -f $fAll.N)),
            @('mean',   (Format-N $fAll.Mean   '{0:F2} ms')),
            @('median', (Format-N $fAll.Median '{0:F2} ms')),
            @('p95',    (Format-N $fAll.P95    '{0:F2} ms')),
            @('p99',    (Format-N $fAll.P99    '{0:F2} ms')),
            @('worst',  (Format-N $fAll.Max    '{0:F2} ms')),
            @(('frames over {0} ms' -f $SlowMs),  ('{0}' -f $over75)),
            @(('frames over {0} ms' -f $StallMs), ('{0}' -f $over100))
        )
        Add-MdTable $L @('metric', 'value') $distRows

        # =================== RANKED BUCKETS (slow vs fast) =================
        [void]$L.Add(('## Ranked buckets: where the ms go (frames over {0} ms vs the rest)' -f $SlowMs))
        [void]$L.Add('')
        $slowRows = @($allRows | Where-Object {
            $v = $_[$totalCol]; ($null -ne $v -and [double]$v -gt $SlowMs)
        })
        $fastRows = @($allRows | Where-Object {
            $v = $_[$totalCol]; ($null -ne $v -and [double]$v -le $SlowMs)
        })
        $rankRows = New-Object System.Collections.ArrayList
        $rankData = New-Object System.Collections.ArrayList
        foreach ($b in $buckets) {
            $ss = Get-Stats (Get-Col $slowRows $b)
            $fs = Get-Stats (Get-Col $fastRows $b)
            [void]$rankData.Add(@{ B = $b; SS = $ss; FS = $fs })
        }
        foreach ($d in ($rankData | Sort-Object { if ($null -ne $_.SS.Mean) { [double]$_.SS.Mean } else { 0.0 } } -Descending)) {
            $ratio = '--'
            if ($null -ne $d.FS.Mean -and [double]$d.FS.Mean -gt 0 -and $null -ne $d.SS.Mean) {
                $ratio = ('{0:F1}x' -f ([double]$d.SS.Mean / [double]$d.FS.Mean))
            }
            [void]$rankRows.Add(@(
                $d.B, (Format-N $d.SS.Mean '{0:F2}'), (Format-N $d.SS.P95 '{0:F2}'),
                (Format-N $d.FS.Mean '{0:F2}'), (Format-N $d.FS.P95 '{0:F2}'), $ratio
            ))
        }
        Add-MdTable $L @('bucket', 'slow mean', 'slow p95', 'fast mean', 'fast p95', 'slow/fast') $rankRows

        # =================== WORST FRAMES =================================
        [void]$L.Add('## Worst frames (per-frame offenders)')
        [void]$L.Add('')
        $top = @($allRows | Sort-Object { $v = $_[$totalCol]; if ($null -eq $v) { 0.0 } else { [double]$v } } -Descending |
                 Select-Object -First 10)
        $wRows = New-Object System.Collections.ArrayList
        foreach ($r in $top) {
            $bSum = 0.0
            $domName = '--'; $domVal = $null; $runName = '--'; $runVal = $null
            foreach ($b in $buckets) {
                $v = $r[$b]
                if ($null -eq $v) { continue }
                $bSum += [double]$v
                if ($null -eq $domVal -or [double]$v -gt [double]$domVal) {
                    $runName = $domName; $runVal = $domVal
                    $domName = $b; $domVal = $v
                } elseif ($null -eq $runVal -or [double]$v -gt [double]$runVal) {
                    $runName = $b; $runVal = $v
                }
            }
            $ts = '--'
            if ($r.ContainsKey('__ts') -and $r['__ts']) { $ts = [string]$r['__ts'] }
            $no = '--'
            if ($r.ContainsKey('__no') -and $null -ne $r['__no']) { $no = '{0:F0}' -f [double]$r['__no'] }
            $gpuV = '--'; if ($gpuCol -and $r.ContainsKey($gpuCol)) { $gpuV = Format-N $r[$gpuCol] '{0:F2}' }
            $qwName = $null
            foreach ($c in $counters) { if ($c -match 'queue_wait') { $qwName = $c; break } }
            $qwV = '--'; if ($qwName -and $r.ContainsKey($qwName)) { $qwV = Format-N $r[$qwName] '{0:F2}' }
            [void]$wRows.Add(@(
                $no, ('{0}' -f $r['__win']), $ts,
                (Format-N $r[$totalCol] '{0:F2}'),
                $domName, (Format-N $domVal '{0:F2}'),
                $runName, (Format-N $runVal '{0:F2}'),
                (Format-N $bSum '{0:F2}'), $gpuV, $qwV
            ))
        }
        Add-MdTable $L @('frame', 'window', 'timestamp', 'frame_ms', 'dominant bucket', 'ms', 'runner-up', 'ms', 'bucket sum', 'gpu_busy', 'queue_waiting') $wRows

        # =================== CORRELATIONS =================================
        [void]$L.Add('## Correlations: is it GPU-bound or CPU-bound?')
        [void]$L.Add('')
        $fVals = Get-Col $allRows $totalCol
        $corrRows = New-Object System.Collections.ArrayList
        $gpuR = $null; $qwR = $null
        if ($gpuCol) {
            $gpuR = Get-Pearson (Get-Col $allRows $gpuCol) $fVals
            $txt = 'weak link'
            if ($null -ne $gpuR) {
                if ($gpuR -ge 0.7) { $txt = 'frame time moves with GPU load -> GPU-bound overall' }
                elseif ($gpuR -le -0.7) { $txt = 'frames are SLOWER when the GPU is idle -> CPU/dependency-bound' }
                else { $txt = 'weak link - GPU load alone does not explain frame time' }
            }
            [void]$corrRows.Add(@('gpu_busy_ms vs frame_ms', (Format-N $gpuR '{0:F3}'), $txt))
        }
        $qwName = $null
        foreach ($c in $counters) { if ($c -match 'queue_wait') { $qwName = $c; break } }
        if ($qwName) {
            $qwR = Get-Pearson (Get-Col $allRows $qwName) $fVals
            $txt = 'weak link'
            if ($null -ne $qwR) {
                if ($qwR -ge 0.7) { $txt = 'frame time moves with queue waiting -> dependency/scheduling-bound' }
                elseif ($qwR -le -0.7) { $txt = 'queue waits rise when frames are fast -> waits are not the problem' }
                else { $txt = 'weak link - queue waiting does not track frame time' }
            }
            [void]$corrRows.Add(@(('{0} vs frame_ms' -f $qwName), (Format-N $qwR '{0:F3}'), $txt))
        }
        if ($corrRows.Count) {
            [void]$L.Add('(Pearson r over all captured frames; r >= 0.7 = strong)')
            [void]$L.Add('')
            Add-MdTable $L @('pair', 'r', 'reading') $corrRows
        } else {
            [void]$L.Add('_No gpu_busy or queue_waiting column in the CSV - correlation skipped._')
            [void]$L.Add('')
        }
        [void]$L.Add('Per-window phase (from the window timeline above): the phase column applies the same')
        [void]$L.Add('GPU-bound vs dependency-wait rule per capture window ("per phase").')
        [void]$L.Add('')

        # =================== COUNTER TRENDS ===============================
        if ($counters.Count) {
            [void]$L.Add('## Counter trends')
            [void]$L.Add('')
            $cHdr = @('window') + $counters
            $cRows = New-Object System.Collections.ArrayList
            foreach ($ws in $winStat) {
                $cells = New-Object System.Collections.ArrayList
                [void]$cells.Add(('{0}' -f $ws.Win.Id))
                foreach ($c in $counters) {
                    $s = Get-Stats (Get-Col $ws.Rows $c)
                    [void]$cells.Add((Format-N $s.Mean '{0:F2}'))
                }
                [void]$cRows.Add(@($cells.ToArray()))
            }
            Add-MdTable $L $cHdr $cRows
            foreach ($c in $counters) {
                $first = $null; $last = $null
                if ($winStat.Count) {
                    $f1 = Get-Stats (Get-Col $winStat[0].Rows $c)
                    $f2 = Get-Stats (Get-Col $winStat[$winStat.Count - 1].Rows $c)
                    $first = $f1.Mean; $last = $f2.Mean
                }
                if ($null -ne $first -and $null -ne $last) {
                    $d = [double]$last - [double]$first
                    $trend = 'flat'
                    if ($d -gt 0.5) { $trend = 'rising' }
                    elseif ($d -lt -0.5) { $trend = 'falling' }
                    [void]$L.Add(('- `{0}`: {1} -> {2} (delta {3}, {4})' -f $c, (Format-N $first '{0:F2}'), (Format-N $last '{0:F2}'), ('{0:+0.00;-0.00}' -f $d), $trend))
                }
            }
            [void]$L.Add('')
        }

        # =================== BETWEEN-WINDOW GAPS ==========================
        [void]$L.Add('## Between-window gaps (what the captures miss)')
        [void]$L.Add('')
        [void]$L.Add('The profiler only captures 3 s slices. The play log reports every ~1 s of play.')
        [void]$L.Add('Slow stretches that fall BETWEEN capture windows are listed here so nothing hides in the gaps.')
        [void]$L.Add('')
        $frameTimes = Read-FrameTimes $logPaths
        if (-not $frameTimes.Count) {
            [void]$L.Add('_No `frame times:` lines found in the play log - gap check skipped._')
            [void]$L.Add('')
        } else {
            $gapRows = New-Object System.Collections.ArrayList
            $betweenSlow = 0; $coveredSlow = 0; $unplaced = 0
            foreach ($ft in $frameTimes) {
                $isSlow = ([double]$ft.Max -gt $SlowMs) -or ([double]$ft.O50 -gt 0) -or ([double]$ft.O100 -gt 0)
                if (-not $isSlow) { continue }
                $where = 'unplaced (no timestamp)'
                if ($null -ne $ft.T) {
                    $covered = $false
                    foreach ($ws in $winStat) {
                        if ($null -eq $ws.Win.Began) { continue }
                        $dt = ([datetime]$ft.T - [datetime]$ws.Win.Began).TotalSeconds
                        # the frame-times line is printed at the end of its ~1 s window
                        if ($dt -ge -3.0 -and $dt -le 6.0) { $covered = $true; break }
                    }
                    if ($covered) { $where = 'inside a capture window'; $coveredSlow++ }
                    else { $where = '**BETWEEN capture windows**'; $betweenSlow++ }
                } else { $unplaced++ }
                $tTxt = '--'
                if ($null -ne $ft.T) { $tTxt = ([datetime]$ft.T).ToString('HH:mm:ss') }
                [void]$gapRows.Add(@($tTxt, (Format-N $ft.Max '{0:F2}'), ('{0}' -f $ft.O50), ('{0}' -f $ft.O100), $where))
            }
            if ($gapRows.Count) {
                Add-MdTable $L @('at', 'longest frame ms', 'over 50', 'over 100', 'coverage') $gapRows
            }
            [void]$L.Add(('- slow play-log stretches: {0} inside capture windows, **{1} BETWEEN windows**, {2} unplaced' -f $coveredSlow, $betweenSlow, $unplaced))
            if ($betweenSlow -gt 0) {
                [void]$L.Add('- a bad stretch ran BETWEEN captures: its per-frame detail is not in the frame CSV; re-run with the bad scene inside a capture window (captures happen every ~15 s) or raise the capture cadence.')
            }
            [void]$L.Add('')
        }

        # =================== SYSTEM PERF ==================================
        $perf = Read-PerfSummary $perfCsv
        [void]$L.Add('## System perf (perf.csv)')
        [void]$L.Add('')
        if ($perf.Found) {
            $pRows = @(
                @('samples', ('{0}' -f $perf.Samples)),
                @('CPU % avg / peak', ('{0:F1} / {1:F1}' -f $perf.CpuAvg, $perf.CpuPeak)),
                @('GPU engine util max % peak', (Format-N $perf.GpuMaxPeak '{0:F1}')),
                @('GPU engine util sum % peak', (Format-N $perf.GpuSumPeak '{0:F1}')),
                @('dedicated VRAM MB peak', (Format-N $perf.VramPeakMb '{0:F0}')),
                @('free RAM MB min', (Format-N $perf.AvailMinMb '{0:F0}'))
            )
            Add-MdTable $L @('metric', 'value') $pRows
        } else {
            [void]$L.Add('_No perf.csv in the run dir (only written by -Run). System counters skipped._')
            [void]$L.Add('')
        }

        # =================== VERDICT ======================================
        [void]$L.Add('## Verdict')
        [void]$L.Add('')

        # explicit GPU-bound vs dependency-wait rule over slow frames
        $scopeRows = $slowRows
        $scopeName = ('slow frames (frame_ms > {0})' -f $SlowMs)
        if (-not $scopeRows.Count) { $scopeRows = $allRows; $scopeName = 'all frames (no slow frames captured)' }
        $fS = Get-Stats (Get-Col $scopeRows $totalCol)
        $waitsVal = 0.0; $waitsColName = $null
        foreach ($b in $buckets) {
            if ($b -match 'waiting_for_flights|queue_wait') {
                $s = Get-Stats (Get-Col $scopeRows $b)
                if ($null -ne $s.Mean -and [double]$s.Mean -gt $waitsVal) { $waitsVal = [double]$s.Mean; $waitsColName = $b }
            }
        }
        $gpuVal = 0.0
        if ($gpuCol) {
            $g = Get-Stats (Get-Col $scopeRows $gpuCol)
            if ($null -ne $g.Mean) { $gpuVal = [double]$g.Mean }
        }
        $fMean = 0.0
        if ($null -ne $fS.Mean) { $fMean = [double]$fS.Mean }
        $waitsPct = 0.0; $gpuPct = 0.0
        if ($fMean -gt 0) { $waitsPct = 100.0 * $waitsVal / $fMean; $gpuPct = 100.0 * $gpuVal / $fMean }

        [void]$L.Add('### GPU-bound vs dependency-wait rule (explicit)')
        [void]$L.Add('')
        [void]$L.Add(('- measured over {0}: mean frame {1} ms' -f $scopeName, (Format-N $fMean '{0:F2}')))
        [void]$L.Add(('- waiting ({0}): {1} ms/frame = {2:F1}% of frame' -f $(if ($waitsColName) { $waitsColName } else { 'waiting_for_flights' }), (Format-N $waitsVal '{0:F2}'), $waitsPct))
        [void]$L.Add(('- gpu_busy_ms: {0} ms/frame = {1:F1}% of frame' -f (Format-N $gpuVal '{0:F2}'), $gpuPct))
        [void]$L.Add('')
        if ($waitsPct -gt 50 -and $gpuPct -gt 50) {
            [void]$L.Add('**=> GPU-BOUND: reduce GPU load (DLSS quality / lower res)**')
            [void]$L.Add('')
            [void]$L.Add('(rule fired: waiting_for_flights > 50% of frame AND gpu_busy_ms > 50% of frame)')
        } elseif ($waitsPct -gt 50) {
            [void]$L.Add('**=> DEPENDENCY-BOUND: scheduling fixes**')
            [void]$L.Add('')
            [void]$L.Add('(rule fired: waiting_for_flights > 50% of frame but gpu_busy_ms is NOT over 50% - the CPU is waiting on dependencies, not on GPU rendering)')
        } elseif ($gpuPct -gt 50) {
            [void]$L.Add('**=> GPU-BOUND: reduce GPU load (DLSS quality / lower res)**')
            [void]$L.Add('')
            [void]$L.Add('(rule fired: gpu_busy_ms alone over 50% of frame - the GPU is rendering solidly)')
        } else {
            [void]$L.Add('**=> NEITHER RULE FIRED: mixed/CPU-side frame** (waits and gpu_busy each under 50% of frame - see the bucket bullets below)')
        }
        [void]$L.Add('')

        # per-bucket verdict bullets over slow frames
        [void]$L.Add('### Findings')
        [void]$L.Add('')
        $bullets = New-Object System.Collections.ArrayList
        $bStats = New-Object System.Collections.ArrayList
        foreach ($b in $buckets) {
            $s = Get-Stats (Get-Col $slowRows $b)
            if ($null -eq $s.Mean) { $s = Get-Stats (Get-Col $allRows $b) }
            if ($null -ne $s.Mean) { [void]$bStats.Add(@{ B = $b; S = $s }) }
        }
        foreach ($d in ($bStats | Sort-Object { [double]$_.S.Mean } -Descending)) {
            $pctTxt = ''
            if ($fMean -gt 0) { $pctTxt = (' ({0:F1}% of frame)' -f (100.0 * [double]$d.S.Mean / $fMean)) }
            [void]$bullets.Add(('- {0} ms/frame in `{1}`{2} - {3} - likely cause: {4}' -f `
                (Format-N $d.S.Mean '{0:F2}'), $d.B, $pctTxt, (Get-Glossary $d.B), (Get-Cause $d.B)))
        }
        foreach ($c in $counters) {
            $s = Get-Stats (Get-Col $allRows $c)
            if ($null -eq $s.Mean) { continue }
            if ($c -match 'submission' -and [double]$s.Mean -gt 10) {
                [void]$bullets.Add(('- {0} `{1}` per frame (mean) - {2} - likely cause: submission overhead' -f (Format-N $s.Mean '{0:F2}'), $c, (Get-Glossary $c)))
            } elseif ($c -match 'drop' -and [double]$s.Mean -gt 0) {
                [void]$bullets.Add(('- {0} `{1}` per frame (mean) - {2} - likely cause: pipelines/shaders not ready; run the shader preload' -f (Format-N $s.Mean '{0:F2}'), $c, (Get-Glossary $c)))
            } elseif ($c -match 'queue_wait' -and [double]$s.Mean -gt 5) {
                [void]$bullets.Add(('- {0} `{1}` per frame (mean) - {2} - likely cause: GPU falling behind the CPU' -f (Format-N $s.Mean '{0:F2}'), $c, (Get-Glossary $c)))
            }
        }
        [void]$bullets.Add(('- {0} frames over {1} ms and {2} over {3} ms in the captures (median {4} ms)' -f `
            $over75, $SlowMs, $over100, $StallMs, (Format-N $fAll.Median '{0:F2}')))
        foreach ($b in $bullets) { [void]$L.Add($b) }
        [void]$L.Add('')

        # =================== BASELINE A/B =================================
        if ($BaselineDir) {
            [void]$L.Add('## Baseline A/B')
            [void]$L.Add('')
            [void]$L.Add(('- baseline: `{0}`' -f $BaselineDir))
            [void]$L.Add(('- current:  `{0}`' -f $Dir))
            [void]$L.Add('')
            $baseCsv = $null
            foreach ($pat in @('frame-profile*.csv', 'doctor-frames*.csv')) {
                $c = @(Get-ChildItem -LiteralPath $BaselineDir -Filter $pat -File -ErrorAction SilentlyContinue)
                if ($c.Count) { $baseCsv = ($c | Sort-Object LastWriteTime -Descending | Select-Object -First 1).FullName; break }
            }
            if (-not $baseCsv) {
                $c = @(Get-ChildItem -LiteralPath $BaselineDir -Filter '*.csv' -File -ErrorAction SilentlyContinue |
                       Where-Object { $_.Name -ne 'perf.csv' })
                if ($c.Count) { $baseCsv = ($c | Sort-Object LastWriteTime -Descending | Select-Object -First 1).FullName }
            }
            if (-not $baseCsv) {
                [void]$L.Add('_No frame CSV in the baseline dir - A/B skipped._')
                [void]$L.Add('')
            } else {
                $bData = Read-FrameCsv $baseCsv
                $bAll = @($bData.AllRows)
                $bF = Get-Stats (Get-Col $bAll $bData.TotalCol)
                $deltaRows = New-Object System.Collections.ArrayList
                $fDeltaMean = $null; $fDeltaMed = $null
                if ($null -ne $fAll.Mean -and $null -ne $bF.Mean)   { $fDeltaMean = [double]$fAll.Mean - [double]$bF.Mean }
                if ($null -ne $fAll.Median -and $null -ne $bF.Median) { $fDeltaMed = [double]$fAll.Median - [double]$bF.Median }
                [void]$deltaRows.Add(@('frame_ms mean', (Format-N $bF.Mean '{0:F2}'), (Format-N $fAll.Mean '{0:F2}'), $(if ($null -ne $fDeltaMean) { '{0:+0.00;-0.00}' -f $fDeltaMean } else { '--' })))
                [void]$deltaRows.Add(@('frame_ms median', (Format-N $bF.Median '{0:F2}'), (Format-N $fAll.Median '{0:F2}'), $(if ($null -ne $fDeltaMed) { '{0:+0.00;-0.00}' -f $fDeltaMed } else { '--' })))
                $allBucketNames = @($buckets + @($bData.Buckets) | Select-Object -Unique)
                $bd = New-Object System.Collections.ArrayList
                foreach ($b in $allBucketNames) {
                    $sNow = Get-Stats (Get-Col $allRows $b)
                    $sBase = Get-Stats (Get-Col $bAll $b)
                    $delta = $null
                    if ($null -ne $sNow.Mean -and $null -ne $sBase.Mean) { $delta = [double]$sNow.Mean - [double]$sBase.Mean }
                    [void]$bd.Add(@{ B = $b; Now = $sNow; Base = $sBase; D = $delta })
                }
                foreach ($d in ($bd | Sort-Object { if ($null -ne $_.D) { [Math]::Abs([double]$_.D) } else { 0.0 } } -Descending)) {
                    [void]$deltaRows.Add(@($d.B, (Format-N $d.Base.Mean '{0:F2}'), (Format-N $d.Now.Mean '{0:F2}'),
                        $(if ($null -ne $d.D) { '{0:+0.00;-0.00}' -f [double]$d.D } else { '--' })))
                }
                Add-MdTable $L @('metric / bucket (mean ms)', 'baseline', 'current', 'delta (cur - base)') $deltaRows
                foreach ($d in ($bd | Where-Object { $null -ne $_.D -and [Math]::Abs([double]$_.D) -ge 1.0 } | Sort-Object { [Math]::Abs([double]$_.D) } -Descending)) {
                    $dir2 = 'worse'
                    if ([double]$d.D -lt 0) { $dir2 = 'better' }
                    [void]$L.Add(('- `{0}`: {1} ms {2} ({3})' -f $d.B, ('{0:+0.00;-0.00}' -f [double]$d.D), $dir2, (Get-Cause $d.B)))
                }
                [void]$L.Add('')
            }
        }

        # ---- per-bucket share summary for the verdict glossary footnote ----
        [void]$L.Add('---')
        [void]$L.Add('')
        [void]$L.Add(('*report generated by frame-doctor.ps1 from `{0}` ({1} frames, {2} capture windows){3}*' -f `
            $frameCsv, $fAll.N, $winStat.Count, $(if ($BaselineDir) { '; A/B against ' + $BaselineDir } else { '' })))

    } else {
        [void]$L.Add('_No frame CSV to analyze._')
    }

    $text = ($L -join "`r`n") + "`r`n"
    [System.IO.File]::WriteAllText($reportPath, $text)
    return $reportPath
}

# ---------------------------------------------------------------------------
# Log tailing (victory-watch style) + perf sampling
# ---------------------------------------------------------------------------

$script:TailState = @{}

function Get-NewLines([string]$Path) {
    if (-not $script:TailState.ContainsKey($Path)) {
        $script:TailState[$Path] = @{ Offset = 0L; Rest = '' }
    }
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
        return ,@($lines.ToArray())
    } finally { $fs.Dispose() }
}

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
    if ($script:SampleSeconds -gt 0) {
        $lineRate = '{0:F1}' -f ($script:LinesSinceSample / [double]$script:SampleSeconds)
        $script:LinesSinceSample = 0
    }
    return ('{0},{1},{2},{3},{4},{5},{6},{7},{8},{9},{10},{11},{12}' -f `
        (Get-Date -Format 'yyyy-MM-dd HH:mm:ss'), $cpu, $avail, $comm, $disk, `
        $gpuMax, $gpuSum, $vram, $vCpu, $vWs, $gCpu, $gWs, $lineRate)
}

# Distilled entries (victory-watch style) for the debug log + console.
$script:LevelRe  = [regex]'^\d{4}-\d{2}-\d{2}T\S+\s+(?<level>WARN|ERROR)\s+(?<rest>.*)$'
$script:CrashRe  = [regex]'(panicked at |panicked\b|device removed|fatal runtime error|thread panicked)'
$script:FpsLooseRe = [regex]'(?<fps>[\d.]+) fps, (?<ms>[\d.]+) ms/frame'

function ConvertTo-Entry([string]$Raw) {
    $line = Remove-Ansi $Raw
    if ([string]::IsNullOrWhiteSpace($line)) { return @() }
    $body = $script:StampRe.Replace($line, '').Trim()
    if ($script:FrameTimesRe.IsMatch($line)) {
        $m = $script:FrameTimesRe.Match($line)
        $slow = ([double](ConvertTo-N $m.Groups['max'].Value) -gt $SlowMs) -or ([double](ConvertTo-N $m.Groups['o50'].Value) -gt 0)
        if ($slow) { return @(('FRAME SLOW {0}' -f $body)) }
        return @()
    }
    if ($line -match ' fps, [\d.]+ ms/frame') {
        $lm = $script:FpsLooseRe.Match($line)
        if ($lm.Success) { return @(('FPS  {0} fps | {1} ms/frame' -f $lm.Groups['fps'].Value, $lm.Groups['ms'].Value)) }
        return @()
    }
    $lv = $script:LevelRe.Match($line)
    if ($lv.Success) { return @(('BUG  {0} {1}' -f $lv.Groups['level'].Value, $lv.Groups['rest'].Value.Trim())) }
    if ($script:CrashRe.IsMatch($line)) { return @(('BUG  CRASH {0}' -f $body)) }
    return @()
}

# ---------------------------------------------------------------------------
# -Run: launch + capture
# ---------------------------------------------------------------------------

$script:Subcommands = @('inspect', 'census', 'lib-exports', 'shader-info', 'translate', 'shaders',
                        'warm', 'preload', 'play', 'run', 'replay', 'upscaler-check',
                        'get-dlss', 'get-fsr', 'get-d3d12', 'get-mfg', 'shader-model')

function Start-DoctorRun {
    $runStart = Get-Date
    $stamp = $runStart.ToString('yyyyMMdd-HHmmss')
    $outDir = Join-Path $DoctorRoot $stamp
    New-Item -ItemType Directory -Path $outDir -Force | Out-Null

    if (-not (Test-Path -LiteralPath $VictoryExe)) {
        throw ("victory.exe not found at {0} (use -VictoryExe)" -f $VictoryExe)
    }

    # ---- launch arguments (stock launcher flow, args passed through) -----
    $launch = New-Object System.Collections.ArrayList
    $ga = @()
    if ($GameArgs) { $ga = @($GameArgs) }
    if ($ga.Count -eq 0) {
        [void]$launch.Add('play')
    } elseif ($script:Subcommands -contains $ga[0].ToLower()) {
        foreach ($a in $ga) { [void]$launch.Add($a) }
    } else {
        [void]$launch.Add('play')
        foreach ($a in $ga) { [void]$launch.Add($a) }
    }
    # `victory play` scrubs every VICTORY_* env var except its KEPT list
    # (play.rs) - VICTORY_PROF does not survive, so it must ride as --set.
    $hasProf = $false
    for ($i = 0; $i -lt $launch.Count; $i++) {
        if ($launch[$i] -eq '--set' -and ($i + 1) -lt $launch.Count -and ([string]$launch[$i + 1]) -like 'VICTORY_PROF=*') {
            $hasProf = $true
        }
    }
    if (-not $hasProf -and $launch.Count -gt 0 -and ([string]$launch[0]).ToLower() -eq 'play') {
        [void]$launch.Add('--set')
        [void]$launch.Add('VICTORY_PROF=1')
    }

    # ---- environment ------------------------------------------------------
    $env:VICTORY_PROF     = '1'
    $env:RUST_BACKTRACE   = '1'
    # play re-points VICTORY_LOG_FILE at its own log under %LOCALAPPDATA%\victory\logs,
    # but set it anyway: harmless, and it covers non-play invocations.
    $env:VICTORY_LOG_FILE = Join-Path $outDir 'victory-run.log'

    # ---- snapshot of the profiler's output before we launch --------------
    $profBefore = @{}
    if (Test-Path -LiteralPath $ProfDir) {
        foreach ($f in @(Get-ChildItem -LiteralPath $ProfDir -Filter 'frame-profile*.csv' -File -ErrorAction SilentlyContinue)) {
            $profBefore[$f.FullName] = $f.LastWriteTimeUtc
        }
    }

    $outLog = Join-Path $outDir 'victory-console.out.log'
    $errLog = Join-Path $outDir 'victory-console.err.log'
    $playLog = Join-Path $outDir 'play-log.txt'
    $debugLog = Join-Path $outDir 'doctor-debug.log'
    $perfCsv = Join-Path $outDir 'perf.csv'
    Set-Content -LiteralPath $perfCsv -Value $script:PerfHeader -Encoding UTF8

    $quoted = @($launch | ForEach-Object {
        if ($_ -match '[\s"]') { '"' + ($_ -replace '"', '\"') + '"' } else { $_ }
    })

    Write-Host ('doctor run dir: {0}' -f $outDir)
    Write-Host ('launching: {0} {1}' -f $VictoryExe, ($quoted -join ' '))
    $proc = Start-Process -FilePath $VictoryExe -ArgumentList $quoted `
        -WorkingDirectory (Split-Path -Parent $VictoryExe) `
        -RedirectStandardOutput $outLog -RedirectStandardError $errLog -PassThru
    Write-Host ('launched pid {0}' -f $proc.Id)

    $script:LinesSinceSample = 0
    $script:Counters = @{ Lines = 0; Samples = 0 }
    $tailPaths = New-Object System.Collections.ArrayList
    foreach ($p in @($outLog, $errLog, (Join-Path $outDir 'victory-run.log'))) {
        [void]$tailPaths.Add($p)
        $script:TailState[$p] = @{ Offset = 0L; Rest = '' }
    }
    $discoveredLog = $null

    $lastSample = Get-Date
    $exitSeen = $null
    try {
        while ($true) {
            foreach ($p in @($tailPaths)) {
                foreach ($raw in (Get-NewLines $p)) {
                    $script:Counters.Lines++
                    $script:LinesSinceSample++
                    $clean = Remove-Ansi $raw
                    if ($clean.Trim().Length) {
                        [System.IO.File]::AppendAllText($playLog, $clean + [Environment]::NewLine)
                    }
                    foreach ($e in (ConvertTo-Entry $clean)) {
                        [System.IO.File]::AppendAllText($debugLog, $e + [Environment]::NewLine)
                        Write-Host $e
                    }
                    # victory prints "Log: <path>" - that file is the real play log
                    if (-not $discoveredLog -and $clean -match '^\s*Log:\s+(?<p>.+?)\s*$') {
                        $cand = $Matches['p'].Trim().Trim('"')
                        if (Test-Path -LiteralPath $cand) {
                            $discoveredLog = $cand
                            [void]$tailPaths.Add($cand)
                            $script:TailState[$cand] = @{ Offset = 0L; Rest = '' }
                            Write-Host ('play log discovered: {0}' -f $cand)
                        }
                    }
                }
            }
            $now = Get-Date
            if (($now - $lastSample).TotalSeconds -ge $SampleSeconds) {
                try {
                    [System.IO.File]::AppendAllText($perfCsv, (Get-PerfRow) + [Environment]::NewLine)
                    $script:Counters.Samples++
                } catch { }
                $lastSample = $now
            }
            if ($proc.HasExited) {
                if (-not $exitSeen) { $exitSeen = Get-Date; Write-Host 'process exited; draining logs...' }
                if ((($now - $exitSeen).TotalSeconds) -gt 15) { break }
            }
            Start-Sleep -Milliseconds $PollMs
        }
    } finally {
        # ---- collect the profiler's windowed captures ---------------------
        $copied = 0
        if (Test-Path -LiteralPath $ProfDir) {
            foreach ($f in @(Get-ChildItem -LiteralPath $ProfDir -Filter 'frame-profile*.csv' -File -ErrorAction SilentlyContinue)) {
                $old = $profBefore[$f.FullName]
                $isNew = (-not $old) -or ($f.LastWriteTimeUtc -gt $old)
                if ($isNew -and $f.Length -gt 0) {
                    Copy-Item -LiteralPath $f.FullName -Destination (Join-Path $outDir $f.Name) -Force -ErrorAction SilentlyContinue
                    $copied++
                }
            }
        }
        # ---- collect play logs victory wrote under %LOCALAPPDATA% ---------
        $playLogDir = Join-Path $outDir 'play-logs'
        if (Test-Path -LiteralPath $VicLogDir) {
            foreach ($f in @(Get-ChildItem -LiteralPath $VicLogDir -File -ErrorAction SilentlyContinue |
                             Where-Object { $_.LastWriteTime -ge $runStart.AddMinutes(-1) })) {
                if (-not (Test-Path -LiteralPath $playLogDir)) { New-Item -ItemType Directory -Path $playLogDir | Out-Null }
                Copy-Item -LiteralPath $f.FullName -Destination (Join-Path $playLogDir $f.Name) -Force -ErrorAction SilentlyContinue
            }
        }
        # ---- manifest -----------------------------------------------------
        $man = New-Object System.Text.StringBuilder
        [void]$man.AppendLine(('captured : {0}' -f (Get-Date -Format 'o')))
        [void]$man.AppendLine(('victory  : {0}' -f $VictoryExe))
        [void]$man.AppendLine(('args     : {0}' -f ($launch -join ' ')))
        [void]$man.AppendLine(('game dir : {0}' -f $GameDir))
        [void]$man.AppendLine(('pid      : {0}' -f $proc.Id))
        [void]$man.AppendLine(('log lines: {0}   perf samples: {1}   profile CSVs copied: {2}' -f `
            $script:Counters.Lines, $script:Counters.Samples, $copied))
        foreach ($kv in (Get-ChildItem env: | Where-Object { $_.Name -like 'VICTORY*' } | Sort-Object Name)) {
            [void]$man.AppendLine(('env      : {0}={1}' -f $kv.Name, $kv.Value))
        }
        [System.IO.File]::WriteAllText((Join-Path $outDir 'manifest.txt'), $man.ToString())
        Write-Host ''
        Write-Host ('run dir: {0}' -f $outDir)
        Write-Host ('frame profile CSVs copied: {0}' -f $copied)
    }

    # ---- analyze this run and print the report path ----------------------
    Write-Host ''
    $report = Invoke-Analyze -Dir $outDir -BaselineDir $Baseline
    Write-Host ('REPORT: {0}' -f $report)
    return $report
}

# ---------------------------------------------------------------------------
# -SelfTest: synthetic WINDOWED data through the real analyzer
# ---------------------------------------------------------------------------

function Invoke-SelfTest {
    Write-Host 'SelfTest: unit checks...'
    # stats sanity
    $s = Get-Stats @(1.0, 2.0, 3.0, 4.0, 5.0)
    if ([double]$s.Median -ne 3.0) { throw ('SelfTest FAILED: median got {0}' -f $s.Mean) }
    if ([double]$s.P95 -ne 5.0)    { throw ('SelfTest FAILED: p95 got {0}' -f $s.P95) }
    $r = Get-Pearson @(1.0, 2.0, 3.0, 4.0) @(2.0, 4.0, 6.0, 8.0)
    if ([Math]::Abs([double]$r - 1.0) -gt 0.0001) { throw ('SelfTest FAILED: pearson got {0}' -f $r) }
    if ((Get-Glossary 'waiting_for_flights') -notlike '*waiting for the GPU*') { throw 'SelfTest FAILED: glossary' }

    Write-Host 'SelfTest: building synthetic WINDOWED frame CSV (10 frames, one slow frame, 2 windows)...'
    $dir = Join-Path $env:TEMP 'frame-doctor-selftest'
    if (Test-Path -LiteralPath $dir) { Remove-Item -LiteralPath $dir -Recurse -Force -ErrorAction SilentlyContinue }
    if (Test-Path -LiteralPath $dir) { $dir = Join-Path $env:TEMP ('frame-doctor-selftest-' + [Guid]::NewGuid().ToString('N').Substring(0, 6)) }
    New-Item -ItemType Directory -Path $dir | Out-Null

    $csvPath = Join-Path $dir 'frame-profile-synthetic.csv'
    $hdr = 'window_id,frame_no,timestamp,frame_ms,write_watch_ask,write_watch_refresh,write_watch_copy,fills,heap_records,sweep,waiting_for_flights,list_steps_refresh,gpu_busy_ms,submissions,draws,dropped,queue_waiting'
    $lines = New-Object System.Collections.ArrayList
    [void]$lines.Add($hdr)
    [void]$lines.Add('# window 1 began at 2026-11-29T05:43:10Z')
    # window 1: frames 1..6; frame 4 is the slow one (187.24 ms)
    [void]$lines.Add('1,1,2026-11-29T05:43:10.000Z,16.42,1.10,0.52,0.80,1.24,0.72,0.55,2.10,1.80,11.30,4,1870,0,2')
    [void]$lines.Add('1,2,2026-11-29T05:43:10.017Z,15.87,1.05,0.48,0.77,1.19,0.70,0.52,1.90,1.72,10.90,4,1872,0,2')
    [void]$lines.Add('1,3,2026-11-29T05:43:10.033Z,17.11,1.22,0.55,0.83,1.31,0.78,0.58,2.40,1.95,12.10,4,1879,0,3')
    [void]$lines.Add('1,4,2026-11-29T05:43:10.220Z,187.24,12.30,1.10,1.50,6.40,4.10,3.20,102.55,28.40,150.20,37,2100,7,41')
    [void]$lines.Add('1,5,2026-11-29T05:43:10.237Z,16.05,1.12,0.50,0.79,1.22,0.74,0.54,2.20,1.85,11.60,4,1875,0,2')
    [void]$lines.Add('1,6,2026-11-29T05:43:10.253Z,15.93,1.08,0.49,0.78,1.20,0.71,0.53,2.05,1.78,11.20,4,1871,0,2')
    [void]$lines.Add('# window 2 began at 2026-11-29T05:43:30Z')
    # window 2: frames 7..10 (20 s later: outside any 3 s slice - a gap)
    [void]$lines.Add('2,7,2026-11-29T05:43:30.000Z,16.30,1.09,0.51,0.79,1.21,0.73,0.54,2.15,1.82,11.45,4,1873,0,2')
    [void]$lines.Add('2,8,2026-11-29T05:43:30.017Z,15.71,1.03,0.47,0.76,1.17,0.69,0.51,1.85,1.70,10.80,4,1869,0,1')
    [void]$lines.Add('2,9,2026-11-29T05:43:30.033Z,16.88,1.18,0.54,0.81,1.28,0.76,0.57,2.35,1.92,11.95,4,1877,0,3')
    [void]$lines.Add('2,10,2026-11-29T05:43:30.050Z,15.99,1.07,0.49,0.78,1.19,0.71,0.53,2.00,1.76,11.15,4,1870,0,2')
    [System.IO.File]::WriteAllLines($csvPath, [string[]]$lines.ToArray())

    # play log: two slow stretches - one covered by window 1, one BETWEEN windows
    $playPath = Join-Path $dir 'play-log.txt'
    $play = @(
        '2026-11-29T05:43:11.000000Z  INFO victory_gpu::frame_times: frame times: 3 frames, median 16.4 ms, p95 17.1, p99 17.1, longest 17.1; 0 over 50 ms, 0 over 100 ms',
        '2026-11-29T05:43:12.000000Z  INFO victory_gpu::frame_times: frame times: 4 frames, median 16.0 ms, p95 187.2, p99 187.2, longest 187.2; 1 over 50 ms, 1 over 100 ms',
        '2026-11-29T05:43:22.000000Z  INFO victory_gpu::frame_times: frame times: 8 frames, median 95.0 ms, p95 240.0, p99 240.0, longest 240.0; 4 over 50 ms, 2 over 100 ms'
    )
    [System.IO.File]::WriteAllLines($playPath, [string[]]$play)

    # perf csv
    $perfPath = Join-Path $dir 'perf.csv'
    [System.IO.File]::WriteAllLines($perfPath, [string[]]@(
        $script:PerfHeader,
        '2026-11-29 05:43:10,42.0,12000,24000,1048576,55.0,70.0,7200,1.0,900,2.0,8000,3.0',
        '2026-11-29 05:43:12,55.0,11000,25000,2097152,88.0,120.0,7400,2.0,910,4.0,8100,5.0'
    ))

    Write-Host 'SelfTest: running the real analyzer over the synthetic run dir...'
    $report = Invoke-Analyze -Dir $dir -BaselineDir $null
    $text = [System.IO.File]::ReadAllText($report)
    Write-Host ('SelfTest: report at {0}' -f $report)

    function Assert-Contains([string]$hay, [string]$needle, [string]$what) {
        if ($hay.IndexOf($needle, [System.StringComparison]::Ordinal) -lt 0) {
            throw ('SelfTest FAILED: report missing {0} ("{1}")' -f $what, $needle)
        }
    }
    Assert-Contains $text 'Glossary' 'the glossary section'
    Assert-Contains $text 'waiting for the GPU to finish earlier work' 'the waiting_for_flights glossary line'
    Assert-Contains $text 'Window timeline' 'the window timeline section'
    Assert-Contains $text '187.24' 'the slow frame value'
    Assert-Contains $text 'GPU-BOUND: reduce GPU load (DLSS quality / lower res)' 'the GPU-BOUND verdict'
    Assert-Contains $text 'BETWEEN capture windows' 'the between-window gap note'
    Assert-Contains $text '240.00' 'the between-window slow stretch'
    Assert-Contains $text 'Per-window bucket medians' 'the per-window bucket matrix'

    # window slicing: window_id column -> 2 windows
    $d1 = Read-FrameCsv $csvPath
    if ($d1.Windows.Count -ne 2) { throw ('SelfTest FAILED: expected 2 windows by window_id, got {0}' -f $d1.Windows.Count) }
    if ($d1.AllRows.Count -ne 10) { throw ('SelfTest FAILED: expected 10 rows, got {0}' -f $d1.AllRows.Count) }
    if ($d1.Buckets.Count -lt 6)  { throw ('SelfTest FAILED: buckets not classified: {0}' -f ($d1.Buckets -join ',')) }
    if ($d1.Counters -notcontains 'submissions') { throw 'SelfTest FAILED: submissions not classified as counter' }

    # fallback slicing: no window_id, no comments -> timestamp gaps > 10 s -> 2 windows
    $gapPath = Join-Path $dir 'frame-profile-gapfallback.csv'
    $gapLines = New-Object System.Collections.ArrayList
    [void]$gapLines.Add('frame_no,timestamp,frame_ms,gpu_busy_ms,waiting_for_flights')
    [void]$gapLines.Add('1,2026-11-29T05:43:10.000Z,16.42,11.30,2.10')
    [void]$gapLines.Add('2,2026-11-29T05:43:10.017Z,15.87,10.90,1.90')
    [void]$gapLines.Add('3,2026-11-29T05:43:30.000Z,16.30,11.45,2.15')
    [void]$gapLines.Add('4,2026-11-29T05:43:30.017Z,15.71,10.80,1.85')
    [System.IO.File]::WriteAllLines($gapPath, [string[]]$gapLines.ToArray())
    $d2 = Read-FrameCsv $gapPath
    if ($d2.Windows.Count -ne 2) { throw ('SelfTest FAILED: gap fallback expected 2 windows, got {0}' -f $d2.Windows.Count) }

    Write-Host ''
    Write-Host 'SelfTest PASSED'
    Write-Host ('synthetic run dir kept at {0}' -f $dir)
}

# ---------------------------------------------------------------------------
# Main dispatch
# ---------------------------------------------------------------------------

function Get-NewestRunDir {
    if (-not (Test-Path -LiteralPath $DoctorRoot)) { return $null }
    $dirs = @(Get-ChildItem -LiteralPath $DoctorRoot -Directory -ErrorAction SilentlyContinue |
              Where-Object { $_.Name -notlike '_*' -and $_.Name -ne 'runs' } |
              Sort-Object Name -Descending)
    foreach ($d in $dirs) {
        $any = @(Get-ChildItem -LiteralPath $d.FullName -File -ErrorAction SilentlyContinue |
                 Where-Object { $_.Extension -match '^\.(csv|log|txt)$' })
        if ($any.Count) { return $d.FullName }
    }
    if ($dirs.Count) { return $dirs[0].FullName }
    return $null
}

$script:SampleSeconds = $SampleSeconds   # for Get-PerfRow's line-rate math

if ($SelfTest) {
    Invoke-SelfTest
    exit 0
}

if ($Run) {
    $report = Start-DoctorRun
    exit 0
}

# -Analyze (explicit or default): analyze a run dir and print the report path
$dir = $RunDir
if (-not $dir) { $dir = Get-NewestRunDir }
if (-not $dir -or -not (Test-Path -LiteralPath $dir)) {
    Write-Host 'frame-doctor.ps1: no doctor run dir to analyze yet.'
    Write-Host ''
    Write-Host '  .\frame-doctor.ps1 -Run          # play, capture, and report'
    Write-Host '  .\frame-doctor.ps1 -Analyze -RunDir <dir>'
    Write-Host '  .\frame-doctor.ps1 -SelfTest     # prove the analyzer on synthetic data'
    exit 2
}
$report = Invoke-Analyze -Dir $dir -BaselineDir $Baseline
Write-Host ('REPORT: {0}' -f $report)
exit 0
