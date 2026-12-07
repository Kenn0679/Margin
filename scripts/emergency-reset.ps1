#Requires -Version 5.1
<#
.SYNOPSIS
    Emergency desktop reset for Margin M0:
    1. Forcibly stops margin-core and margin-guard.
    2. Restarts Windows Explorer and ensures it comes back within 5 seconds.
#>

Set-StrictMode -Version Latest
$ErrorActionPreference = "Continue"

Write-Host "Stopping margin-core and margin-guard..."
Stop-Process -Name "margin-core", "margin-guard" -Force -ErrorAction SilentlyContinue

Write-Host "Restarting Windows Explorer..."
Stop-Process -Name "explorer" -Force -ErrorAction SilentlyContinue

$deadline = (Get-Date).AddSeconds(5)
$restarted = $false
while ((Get-Date) -lt $deadline) {
    Start-Sleep -Milliseconds 250
    if (Get-Process -Name "explorer" -ErrorAction SilentlyContinue) {
        $restarted = $true
        break
    }
}

if (-not $restarted) {
    Write-Host "Explorer did not auto-restart within 5s; starting explorer.exe manually..."
    Start-Process "explorer.exe"
} else {
    Write-Host "Explorer restarted automatically."
}

Write-Host "Emergency reset complete."
