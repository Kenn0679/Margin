#Requires -Version 5.1
<#
.SYNOPSIS
    Measures Margin (margin-core, margin-guard, and all descendant processes such as msedgewebview2.exe):
    - Per-process Private Working Set and Private Bytes, plus totals in MB
    - DPI-aware monitor bounds and work areas (Screen.AllScreens)
    - CPU % of the core process tree averaged over -Cpu seconds (default 10)
    - Soak mode (-Soak <minutes>): samples total Private WS every 5 minutes and prints growth 30->end
    Read-only, no admin required.
#>

param(
    [ValidateRange(1, 3600)]
    [int]$Cpu = 10,

    [ValidateRange(5, 600)]
    [int]$Soak
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

if ($PSBoundParameters.ContainsKey("Soak") -and $PSBoundParameters.ContainsKey("Cpu")) {
    throw "Cannot combine -Soak and -Cpu."
}

# Enable Per-Monitor V2 DPI awareness so Screen.AllScreens reports true physical pixels
Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;

public static class MarginDpiHelper {
    [DllImport("user32.dll")]
    public static extern IntPtr SetProcessDpiAwarenessContext(IntPtr dpiContext);

    public static void EnablePerMonitorV2() {
        // DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 = (DPI_AWARENESS_CONTEXT)-4
        SetProcessDpiAwarenessContext(new IntPtr(-4));
    }
}
"@ -ErrorAction SilentlyContinue

try {
    [MarginDpiHelper]::EnablePerMonitorV2()
} catch {
    Write-Warning "Could not set Per-Monitor V2 DPI awareness: $_"
}

Add-Type -AssemblyName System.Windows.Forms

function Get-CoreProcessTree {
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
        CoreTree   = $coreTree
        Guards     = $guards
        AllTracked = $allTracked
    }
}

function Get-TotalPrivateWsMb {
    $tree = Get-CoreProcessTree
    if ($tree.AllTracked.Count -eq 0) {
        return $null
    }
    $perfRows = Get-CimInstance Win32_PerfFormattedData_PerfProc_Process |
        Select-Object IDProcess, WorkingSetPrivate
    $perfByPid = @{}
    foreach ($row in $perfRows) {
        $perfByPid[[int]$row.IDProcess] = $row
    }
    $totalBytes = [double]0
    foreach ($p in $tree.AllTracked) {
        $perf = $perfByPid[[int]$p.ProcessId]
        if ($null -ne $perf) {
            $totalBytes += [double]$perf.WorkingSetPrivate
        }
    }
    return ($totalBytes / 1MB)
}

if ($PSBoundParameters.ContainsKey("Soak")) {
    Write-Host "=== Margin Soak Measurement ($Soak min, started $(Get-Date -Format 'yyyy-MM-ddTHH:mm:ss.fff')) ==="
    Write-Host ""
    Write-Host "minute | total MB"
    Write-Host "-------|---------"

    $samples = @{}
    $elapsedMin = 0
    while ($true) {
        $mb = Get-TotalPrivateWsMb
        if ($null -eq $mb) {
            Write-Host ("{0,6} | (not running)" -f $elapsedMin)
        } else {
            $samples[$elapsedMin] = $mb
            Write-Host ("{0,6} | {1:N2}" -f $elapsedMin, $mb)
        }

        if ($elapsedMin -ge $Soak) {
            break
        }
        $stepMin = [Math]::Min(5, $Soak - $elapsedMin)
        Start-Sleep -Seconds ($stepMin * 60)
        $elapsedMin += $stepMin
    }

    Write-Host ""
    $endKey = $elapsedMin
    $arrow = [char]0x2192
    if ($samples.ContainsKey(30) -and $samples.ContainsKey($endKey)) {
        $growth = $samples[$endKey] - $samples[30]
        Write-Host ("growth 30{0}end: {1:N2} MB" -f $arrow, $growth)
    } else {
        Write-Host ("growth 30{0}end: n/a (missing sample at minute 30 or end)" -f $arrow)
    }
    exit 0
}

Write-Host "=== Margin M0 Measurement ($(Get-Date -Format 'yyyy-MM-ddTHH:mm:ss.fff')) ==="
Write-Host ""

# 1. Monitors (DPI-aware)
Write-Host "--- Monitors (DPI-aware physical pixels) ---"
$screens = [System.Windows.Forms.Screen]::AllScreens
foreach ($s in $screens) {
    $b = $s.Bounds
    $w = $s.WorkingArea
    $prim = if ($s.Primary) { "PRIMARY" } else { "secondary" }
    Write-Host ("  {0} [{1}] Bounds=({2},{3},{4},{5}) {6}x{7} | WorkArea=({8},{9},{10},{11}) {12}x{13}" -f `
        $s.DeviceName, $prim,
        $b.Left, $b.Top, $b.Right, $b.Bottom, $b.Width, $b.Height,
        $w.Left, $w.Top, $w.Right, $w.Bottom, $w.Width, $w.Height)
}
Write-Host ""

# 2. Process memory (Private Working Set & Private Bytes)
$tree = Get-CoreProcessTree
if ($tree.AllTracked.Count -eq 0) {
    Write-Host "--- Processes ---"
    Write-Host "  No margin-core.exe or margin-guard.exe processes found."
    exit 0
}

$perfRows = Get-CimInstance Win32_PerfFormattedData_PerfProc_Process |
    Select-Object IDProcess, Name, WorkingSetPrivate, PrivateBytes
$perfByPid = @{}
foreach ($row in $perfRows) {
    $perfByPid[[int]$row.IDProcess] = $row
}

Write-Host "--- Processes (margin-core tree + margin-guard) ---"
$totalWsPrivate = [double]0
$totalPrivateBytes = [double]0

$table = foreach ($p in ($tree.AllTracked | Sort-Object Name, ProcessId)) {
    $pidInt = [int]$p.ProcessId
    $perf = $perfByPid[$pidInt]
    $wsPriv = if ($null -ne $perf) { [double]$perf.WorkingSetPrivate } else { 0.0 }
    $privBytes = if ($null -ne $perf) { [double]$perf.PrivateBytes } else { 0.0 }

    $totalWsPrivate += $wsPriv
    $totalPrivateBytes += $privBytes

    [PSCustomObject]@{
        Name              = $p.Name
        PID               = $pidInt
        PrivateWorkingSet = "{0:N2} MB" -f ($wsPriv / 1MB)
        PrivateBytes      = "{0:N2} MB" -f ($privBytes / 1MB)
    }
}

$table | Format-Table -AutoSize
Write-Host ("TOTAL Private Working Set : {0:N2} MB" -f ($totalWsPrivate / 1MB))
Write-Host ("TOTAL Private Bytes       : {0:N2} MB" -f ($totalPrivateBytes / 1MB))
Write-Host ""

# 3. CPU % of the core tree averaged over $Cpu seconds
$corePids = @($tree.CoreTree | ForEach-Object { [int]$_.ProcessId })
if ($corePids.Count -eq 0) {
    Write-Host ("--- CPU ({0}s average) ---" -f $Cpu)
    Write-Host "  margin-core.exe is not running; skipping CPU sample."
    exit 0
}

Write-Host ("--- CPU % of margin-core tree (averaging over {0} seconds) ---" -f $Cpu)
$logicalCpus = [int]$env:NUMBER_OF_PROCESSORS
if ($logicalCpus -le 0) { $logicalCpus = 1 }

function Get-TreeCpuSeconds([int[]]$Pids) {
    $map = @{}
    foreach ($id in $Pids) {
        try {
            $proc = Get-Process -Id $id -ErrorAction Stop
            $map[$id] = $proc.TotalProcessorTime.TotalSeconds
        } catch {
            # Process may have exited between enumeration and sample
        }
    }
    return $map
}

$t0 = Get-Date
$cpuStart = Get-TreeCpuSeconds -Pids $corePids
Start-Sleep -Seconds $Cpu
$t1 = Get-Date

# Re-discover tree in case children spawned during the 10s window
$treeEnd = Get-CoreProcessTree
$corePidsEnd = @($treeEnd.CoreTree | ForEach-Object { [int]$_.ProcessId })
$cpuEnd = Get-TreeCpuSeconds -Pids $corePidsEnd

$elapsedSec = ($t1 - $t0).TotalSeconds
$deltaCpuSec = 0.0
foreach ($id in $cpuEnd.Keys) {
    $startVal = if ($cpuStart.ContainsKey($id)) { $cpuStart[$id] } else { 0.0 }
    $diff = $cpuEnd[$id] - $startVal
    if ($diff -gt 0) {
        $deltaCpuSec += $diff
    }
}

$cpuPct = if ($elapsedSec -gt 0) {
    ($deltaCpuSec / ($elapsedSec * $logicalCpus)) * 100.0
} else {
    0.0
}

Write-Host ("  Core tree processes : {0}" -f $corePidsEnd.Count)
Write-Host ("  Sample window       : {0:N2} s ({1} logical CPUs)" -f $elapsedSec, $logicalCpus)
Write-Host ("  Total CPU time      : {0:N3} s" -f $deltaCpuSec)
Write-Host ("  Average CPU %       : {0:N2}%" -f $cpuPct)
