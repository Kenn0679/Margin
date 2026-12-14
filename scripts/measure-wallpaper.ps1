#Requires -Version 5.1
<#
.SYNOPSIS
    Benchmarks Margin resource usage (RAM, Commit, CPU %, GPU %, Dedicated/Shared VRAM, Threads,
    Handles) comparing Static wallpaper vs Live wallpaper (ink_shader or video).

.DESCRIPTION
    Hot-switches [wallpaper] in $env:USERPROFILE\.margin\config.toml (restoring the exact original
    file in a finally block), waits for warmup, samples every 1 second for -Duration seconds, and
    prints a side-by-side comparison table with deltas.

    Use -NoSwitch to measure the current state only without modifying config.toml.

.EXAMPLE
    .\scripts\measure-wallpaper.ps1
    Compares static vs ink_shader (topographic) for 15s each.

.EXAMPLE
    .\scripts\measure-wallpaper.ps1 -LiveMode video -VideoPath "C:\Videos\loop.mp4" -Duration 20
    Compares static vs local video wallpaper for 20s each.

.EXAMPLE
    .\scripts\measure-wallpaper.ps1 -NoSwitch -Duration 10
    Measures the current Margin session without changing config.toml.
#>

param(
    [ValidateRange(3, 600)]
    [int]$Duration = 15,

    [ValidateRange(1, 60)]
    [int]$Warmup = 4,

    [ValidateSet("ink_shader", "video")]
    [string]$LiveMode = "ink_shader",

    [ValidateSet("topographic", "ink_embers", "audio_waves")]
    [string]$Preset = "topographic",

    [string]$VideoPath = "",

    [ValidateRange(0, 240)]
    [int]$FpsCap = 0,

    [switch]$NoSwitch,

    [string]$OutJson = ""
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$ConfigPath = Join-Path $env:USERPROFILE ".margin\config.toml"

function Get-MarginProcesses {
    $allProcs = Get-CimInstance Win32_Process | Select-Object ProcessId, ParentProcessId, Name
    $byParent = @{}
    foreach ($p in $allProcs) {
        $ppid = [int]$p.ParentProcessId
        if (-not $byParent.ContainsKey($ppid)) {
            $byParent[$ppid] = New-Object System.Collections.Generic.List[object]
        }
        $byParent[$ppid].Add($p)
    }

    $roots = @($allProcs | Where-Object { $_.Name -ieq "margin-core.exe" })
    $guards = @($allProcs | Where-Object { $_.Name -ieq "margin-guard.exe" })

    $visited = New-Object System.Collections.Generic.HashSet[int]
    $coreTree = New-Object System.Collections.Generic.List[object]
    $queue = New-Object System.Collections.Generic.Queue[object]

    foreach ($r in $roots) {
        if ($visited.Add([int]$r.ProcessId)) {
            $queue.Enqueue($r)
        }
    }
    while ($queue.Count -gt 0) {
        $curr = $queue.Dequeue()
        $coreTree.Add($curr)
        $cid = [int]$curr.ProcessId
        if ($byParent.ContainsKey($cid)) {
            foreach ($child in $byParent[$cid]) {
                if ($visited.Add([int]$child.ProcessId)) {
                    $queue.Enqueue($child)
                }
            }
        }
    }

    $allTracked = New-Object System.Collections.Generic.List[object]
    foreach ($p in $coreTree) { $allTracked.Add($p) }
    foreach ($g in $guards) {
        if ($visited.Add([int]$g.ProcessId)) {
            $allTracked.Add($g)
        }
    }

    return [PSCustomObject]@{
        CorePids   = @($coreTree | ForEach-Object { [int]$_.ProcessId })
        AllPids    = @($allTracked | ForEach-Object { [int]$_.ProcessId })
        CoreCount  = $coreTree.Count
        TotalCount = $allTracked.Count
    }
}

function Get-TreeCpuSeconds([int[]]$Pids) {
    $map = @{}
    foreach ($id in $Pids) {
        try {
            $proc = Get-Process -Id $id -ErrorAction Stop
            $map[$id] = $proc.TotalProcessorTime.TotalSeconds
        } catch {}
    }
    return $map
}

function Get-GpuSnapshot([int[]]$Pids) {
    $gpu3d = 0.0
    $gpuDecode = 0.0
    $gpuTotal = 0.0
    $vramDedMb = 0.0
    $vramSharedMb = 0.0
    $hasGpu = $false
    $hasVram = $false

    if ($Pids.Count -eq 0) {
        return [PSCustomObject]@{
            HasGpu       = $false
            GpuTotalPct  = 0.0
            Gpu3dPct     = 0.0
            GpuDecodePct = 0.0
            HasVram      = $false
            VramDedMb    = 0.0
            VramSharedMb = 0.0
        }
    }

    $pidRegex = ($Pids | ForEach-Object { "pid_${_}_" }) -join "|"

    try {
        $eng = Get-Counter "\GPU Engine(*)\Utilization Percentage" -ErrorAction Stop
        foreach ($s in $eng.CounterSamples) {
            if ($s.InstanceName -match $pidRegex) {
                $hasGpu = $true
                $val = [double]$s.CookedValue
                $gpuTotal += $val
                if ($s.InstanceName -match "engtype_3D") {
                    $gpu3d += $val
                } elseif ($s.InstanceName -match "engtype_VideoDecode") {
                    $gpuDecode += $val
                }
            }
        }
    } catch {}

    try {
        $mem = Get-Counter "\GPU Process Memory(*)\Dedicated Usage", "\GPU Process Memory(*)\Shared Usage" -ErrorAction Stop
        foreach ($s in $mem.CounterSamples) {
            if ($s.InstanceName -match $pidRegex) {
                $hasVram = $true
                if ($s.Path -like "*\dedicated usage") {
                    $vramDedMb += ([double]$s.CookedValue / 1MB)
                } elseif ($s.Path -like "*\shared usage") {
                    $vramSharedMb += ([double]$s.CookedValue / 1MB)
                }
            }
        }
    } catch {}

    return [PSCustomObject]@{
        HasGpu       = $hasGpu
        GpuTotalPct  = $gpuTotal
        Gpu3dPct     = $gpu3d
        GpuDecodePct = $gpuDecode
        HasVram      = $hasVram
        VramDedMb    = $vramDedMb
        VramSharedMb = $vramSharedMb
    }
}

function Measure-Phase([string]$Label, [int]$Seconds) {
    $procs = Get-MarginProcesses
    if ($procs.CorePids.Count -eq 0) {
        throw "margin-core.exe is not running. Start Margin first."
    }

    $logicalCpus = [Math]::Max(1, [int]$env:NUMBER_OF_PROCESSORS)
    $wsSamples = New-Object System.Collections.Generic.List[double]
    $privSamples = New-Object System.Collections.Generic.List[double]
    $gpuTotalSamples = New-Object System.Collections.Generic.List[double]
    $gpu3dSamples = New-Object System.Collections.Generic.List[double]
    $gpuDecSamples = New-Object System.Collections.Generic.List[double]
    $vramDedSamples = New-Object System.Collections.Generic.List[double]
    $vramSharedSamples = New-Object System.Collections.Generic.List[double]
    $threadsLast = 0
    $handlesLast = 0
    $sawGpu = $false
    $sawVram = $false

    Write-Host ("[{0}] Sampling for {1}s (PIDs: {2})..." -f $Label, $Seconds, ($procs.AllPids -join ", "))

    $t0 = Get-Date
    $cpuStart = Get-TreeCpuSeconds -Pids $procs.CorePids

    for ($i = 0; $i -lt $Seconds; $i++) {
        $stepStart = Get-Date
        $cur = Get-MarginProcesses
        $perfRows = Get-CimInstance Win32_PerfFormattedData_PerfProc_Process |
            Select-Object IDProcess, WorkingSetPrivate, PrivateBytes
        $perfByPid = @{}
        foreach ($row in $perfRows) { $perfByPid[[int]$row.IDProcess] = $row }

        $wsBytes = 0.0
        $privBytes = 0.0
        foreach ($id in $cur.AllPids) {
            $perf = $perfByPid[$id]
            if ($null -ne $perf) {
                $wsBytes += [double]$perf.WorkingSetPrivate
                $privBytes += [double]$perf.PrivateBytes
            }
        }
        $wsSamples.Add($wsBytes / 1MB)
        $privSamples.Add($privBytes / 1MB)

        $gpu = Get-GpuSnapshot -Pids $cur.CorePids
        if ($gpu.HasGpu) {
            $sawGpu = $true
            $gpuTotalSamples.Add($gpu.GpuTotalPct)
            $gpu3dSamples.Add($gpu.Gpu3dPct)
            $gpuDecSamples.Add($gpu.GpuDecodePct)
        }
        if ($gpu.HasVram) {
            $sawVram = $true
            $vramDedSamples.Add($gpu.VramDedMb)
            $vramSharedSamples.Add($gpu.VramSharedMb)
        }

        if ($i -eq ($Seconds - 1)) {
            $tCount = 0
            $hCount = 0
            foreach ($id in $cur.CorePids) {
                try {
                    $gp = Get-Process -Id $id -ErrorAction Stop
                    $tCount += $gp.Threads.Count
                    $hCount += $gp.HandleCount
                } catch {}
            }
            $threadsLast = $tCount
            $handlesLast = $hCount
        }

        $spentMs = ((Get-Date) - $stepStart).TotalMilliseconds
        $sleepMs = [int][Math]::Max(0, 1000 - $spentMs)
        if ($sleepMs -gt 0 -and $i -lt ($Seconds - 1)) {
            Start-Sleep -Milliseconds $sleepMs
        }
    }

    $t1 = Get-Date
    $curEnd = Get-MarginProcesses
    $cpuEnd = Get-TreeCpuSeconds -Pids $curEnd.CorePids
    $elapsedSec = ($t1 - $t0).TotalSeconds
    $deltaCpuSec = 0.0
    foreach ($id in $cpuEnd.Keys) {
        $startVal = if ($cpuStart.ContainsKey($id)) { $cpuStart[$id] } else { 0.0 }
        $diff = $cpuEnd[$id] - $startVal
        if ($diff -gt 0) { $deltaCpuSec += $diff }
    }
    $cpuPct = if ($elapsedSec -gt 0) { ($deltaCpuSec / ($elapsedSec * $logicalCpus)) * 100.0 } else { 0.0 }

    $avg = {
        param($list)
        if ($list.Count -eq 0) { return $null }
        return ($list | Measure-Object -Average).Average
    }
    $max = {
        param($list)
        if ($list.Count -eq 0) { return $null }
        return ($list | Measure-Object -Maximum).Maximum
    }

    return [PSCustomObject]@{
        Label            = $Label
        SampleSeconds    = [Math]::Round($elapsedSec, 2)
        CorePids         = $curEnd.CorePids
        CpuPct           = [Math]::Round($cpuPct, 2)
        PrivateWsAvgMb   = [Math]::Round((& $avg $wsSamples), 2)
        PrivateWsPeakMb  = [Math]::Round((& $max $wsSamples), 2)
        PrivateBytesAvgMb = [Math]::Round((& $avg $privSamples), 2)
        GpuTotalAvgPct   = if ($sawGpu) { [Math]::Round((& $avg $gpuTotalSamples), 2) } else { $null }
        Gpu3dAvgPct      = if ($sawGpu) { [Math]::Round((& $avg $gpu3dSamples), 2) } else { $null }
        GpuDecodeAvgPct  = if ($sawGpu) { [Math]::Round((& $avg $gpuDecSamples), 2) } else { $null }
        VramDedAvgMb     = if ($sawVram) { [Math]::Round((& $avg $vramDedSamples), 2) } else { $null }
        VramSharedAvgMb  = if ($sawVram) { [Math]::Round((& $avg $vramSharedSamples), 2) } else { $null }
        Threads          = $threadsLast
        Handles          = $handlesLast
    }
}

function Set-WallpaperConfig {
    param(
        [string]$RawToml,
        [string]$Mode,
        [string]$ShaderPreset,
        [string]$Video,
        [int]$Cap
    )
    $lines = [System.Collections.Generic.List[string]]::new()
    foreach ($line in ($RawToml -split "`r?`n")) {
        $lines.Add($line)
    }

    $sectionStart = -1
    $sectionEnd = $lines.Count
    for ($i = 0; $i -lt $lines.Count; $i++) {
        if ($lines[$i] -match '^\s*\[wallpaper\]\s*(#.*)?$') {
            $sectionStart = $i
            for ($j = $i + 1; $j -lt $lines.Count; $j++) {
                if ($lines[$j] -match '^\s*\[.+\]\s*(#.*)?$') {
                    $sectionEnd = $j
                    break
                }
            }
            break
        }
    }

    $updates = [ordered]@{ mode = "`"$Mode`"" }
    if ($Mode -eq "ink_shader" -and $ShaderPreset) {
        $updates["shader_preset"] = "`"$ShaderPreset`""
    }
    if ($Mode -eq "video" -and $Video) {
        $escaped = $Video.Replace("\", "\\").Replace('"', '\"')
        $updates["video_path"] = "`"$escaped`""
    }
    if ($Cap -gt 0) {
        $updates["fps_cap"] = "$Cap"
    }

    if ($sectionStart -eq -1) {
        $lines.Add("")
        $lines.Add("[wallpaper]")
        foreach ($k in $updates.Keys) {
            $lines.Add("$k = $($updates[$k])")
        }
        return ($lines -join "`r`n")
    }

    $found = @{}
    for ($i = $sectionStart + 1; $i -lt $sectionEnd; $i++) {
        foreach ($k in $updates.Keys) {
            if ($lines[$i] -match "^\s*$k\s*=") {
                $lines[$i] = "$k = $($updates[$k])"
                $found[$k] = $true
            }
        }
    }

    $insertAt = $sectionStart + 1
    foreach ($k in $updates.Keys) {
        if (-not $found.ContainsKey($k)) {
            $lines.Insert($insertAt, "$k = $($updates[$k])")
            $insertAt++
        }
    }

    return ($lines -join "`r`n")
}

function Format-Val($val, [string]$Unit) {
    if ($null -eq $val) { return "n/a" }
    return ("{0:N2} {1}" -f $val, $Unit).Trim()
}

function Format-Delta($a, $b, [string]$Unit) {
    if ($null -eq $a -or $null -eq $b) { return "n/a" }
    $d = [double]$b - [double]$a
    $sign = if ($d -ge 0) { "+" } else { "" }
    return ("{0}{1:N2} {2}" -f $sign, $d, $Unit).Trim()
}

Write-Host "=== Margin Wallpaper Usage Benchmark ($(Get-Date -Format 'yyyy-MM-dd HH:mm:ss')) ==="
Write-Host ""

if ($NoSwitch) {
    $res = Measure-Phase -Label "Current" -Seconds $Duration
    Write-Host ""
    $rows = @(
        [PSCustomObject]@{ Metric = "CPU %"; Value = Format-Val $res.CpuPct "%" }
        [PSCustomObject]@{ Metric = "Private Working Set (avg)"; Value = Format-Val $res.PrivateWsAvgMb "MB" }
        [PSCustomObject]@{ Metric = "Private Working Set (peak)"; Value = Format-Val $res.PrivateWsPeakMb "MB" }
        [PSCustomObject]@{ Metric = "Private Bytes / Commit (avg)"; Value = Format-Val $res.PrivateBytesAvgMb "MB" }
        [PSCustomObject]@{ Metric = "GPU Total % (avg)"; Value = Format-Val $res.GpuTotalAvgPct "%" }
        [PSCustomObject]@{ Metric = "GPU 3D % (avg)"; Value = Format-Val $res.Gpu3dAvgPct "%" }
        [PSCustomObject]@{ Metric = "GPU Video Decode % (avg)"; Value = Format-Val $res.GpuDecodeAvgPct "%" }
        [PSCustomObject]@{ Metric = "GPU Dedicated VRAM (avg)"; Value = Format-Val $res.VramDedAvgMb "MB" }
        [PSCustomObject]@{ Metric = "GPU Shared Memory (avg)"; Value = Format-Val $res.VramSharedAvgMb "MB" }
        [PSCustomObject]@{ Metric = "Threads / Handles"; Value = "$($res.Threads) / $($res.Handles)" }
    )
    $rows | Format-Table -AutoSize
    if ($OutJson) {
        $res | ConvertTo-Json -Depth 4 | Set-Content -Path $OutJson -Encoding UTF8
        Write-Host "Saved JSON report to $OutJson"
    }
    exit 0
}

if (-not (Test-Path -LiteralPath $ConfigPath)) {
    throw "Config file not found at $ConfigPath"
}

$originalBytes = [System.IO.File]::ReadAllBytes($ConfigPath)
$originalText = [System.Text.Encoding]::UTF8.GetString($originalBytes)

if ($LiveMode -eq "video" -and -not $VideoPath) {
    if ($originalText -notmatch '(?m)^\s*video_path\s*=\s*"[^"]+"') {
        throw "LiveMode=video requires -VideoPath or a non-empty video_path in $ConfigPath"
    }
}

$staticResult = $null
$liveResult = $null
$liveLabel = if ($LiveMode -eq "ink_shader") { "Live (ink_shader:$Preset)" } else { "Live (video)" }

try {
    # Phase 1: Static
    $staticToml = Set-WallpaperConfig -RawToml $originalText -Mode "static" -ShaderPreset "" -Video "" -Cap 0
    [System.IO.File]::WriteAllText($ConfigPath, $staticToml, (New-Object System.Text.UTF8Encoding($false)))
    Write-Host "[Static] Switched config to mode = `"static`". Waiting ${Warmup}s to settle..."
    Start-Sleep -Seconds $Warmup
    $staticResult = Measure-Phase -Label "Static" -Seconds $Duration

    # Phase 2: Live
    $liveToml = Set-WallpaperConfig -RawToml $originalText -Mode $LiveMode -ShaderPreset $Preset -Video $VideoPath -Cap $FpsCap
    [System.IO.File]::WriteAllText($ConfigPath, $liveToml, (New-Object System.Text.UTF8Encoding($false)))
    Write-Host "[$liveLabel] Switched config to mode = `"$LiveMode`". Waiting ${Warmup}s to settle..."
    Start-Sleep -Seconds $Warmup
    $liveResult = Measure-Phase -Label $liveLabel -Seconds $Duration
} finally {
    [System.IO.File]::WriteAllBytes($ConfigPath, $originalBytes)
    Write-Host ""
    Write-Host "Restored original $ConfigPath"
}

Write-Host ""
$comparison = @(
    [PSCustomObject]@{ Metric = "CPU %"; Static = Format-Val $staticResult.CpuPct "%"; Live = Format-Val $liveResult.CpuPct "%"; Delta = Format-Delta $staticResult.CpuPct $liveResult.CpuPct "%" }
    [PSCustomObject]@{ Metric = "Private WS (avg)"; Static = Format-Val $staticResult.PrivateWsAvgMb "MB"; Live = Format-Val $liveResult.PrivateWsAvgMb "MB"; Delta = Format-Delta $staticResult.PrivateWsAvgMb $liveResult.PrivateWsAvgMb "MB" }
    [PSCustomObject]@{ Metric = "Private WS (peak)"; Static = Format-Val $staticResult.PrivateWsPeakMb "MB"; Live = Format-Val $liveResult.PrivateWsPeakMb "MB"; Delta = Format-Delta $staticResult.PrivateWsPeakMb $liveResult.PrivateWsPeakMb "MB" }
    [PSCustomObject]@{ Metric = "Private Bytes (avg)"; Static = Format-Val $staticResult.PrivateBytesAvgMb "MB"; Live = Format-Val $liveResult.PrivateBytesAvgMb "MB"; Delta = Format-Delta $staticResult.PrivateBytesAvgMb $liveResult.PrivateBytesAvgMb "MB" }
    [PSCustomObject]@{ Metric = "GPU Total % (avg)"; Static = Format-Val $staticResult.GpuTotalAvgPct "%"; Live = Format-Val $liveResult.GpuTotalAvgPct "%"; Delta = Format-Delta $staticResult.GpuTotalAvgPct $liveResult.GpuTotalAvgPct "%" }
    [PSCustomObject]@{ Metric = "GPU 3D % (avg)"; Static = Format-Val $staticResult.Gpu3dAvgPct "%"; Live = Format-Val $liveResult.Gpu3dAvgPct "%"; Delta = Format-Delta $staticResult.Gpu3dAvgPct $liveResult.Gpu3dAvgPct "%" }
    [PSCustomObject]@{ Metric = "GPU VideoDecode %"; Static = Format-Val $staticResult.GpuDecodeAvgPct "%"; Live = Format-Val $liveResult.GpuDecodeAvgPct "%"; Delta = Format-Delta $staticResult.GpuDecodeAvgPct $liveResult.GpuDecodeAvgPct "%" }
    [PSCustomObject]@{ Metric = "Dedicated VRAM (avg)"; Static = Format-Val $staticResult.VramDedAvgMb "MB"; Live = Format-Val $liveResult.VramDedAvgMb "MB"; Delta = Format-Delta $staticResult.VramDedAvgMb $liveResult.VramDedAvgMb "MB" }
    [PSCustomObject]@{ Metric = "Shared GPU Mem (avg)"; Static = Format-Val $staticResult.VramSharedAvgMb "MB"; Live = Format-Val $liveResult.VramSharedAvgMb "MB"; Delta = Format-Delta $staticResult.VramSharedAvgMb $liveResult.VramSharedAvgMb "MB" }
    [PSCustomObject]@{ Metric = "Threads / Handles"; Static = "$($staticResult.Threads) / $($staticResult.Handles)"; Live = "$($liveResult.Threads) / $($liveResult.Handles)"; Delta = "$($liveResult.Threads - $staticResult.Threads) / $($liveResult.Handles - $staticResult.Handles)" }
)

$comparison | Format-Table -AutoSize

if ($OutJson) {
    $report = [PSCustomObject]@{
        Timestamp = (Get-Date).ToString("o")
        LiveMode  = $LiveMode
        Preset    = if ($LiveMode -eq "ink_shader") { $Preset } else { $null }
        Static    = $staticResult
        Live      = $liveResult
    }
    $report | ConvertTo-Json -Depth 5 | Set-Content -Path $OutJson -Encoding UTF8
    Write-Host "Saved JSON report to $OutJson"
}
