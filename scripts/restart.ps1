#Requires -Version 5.1
# Closes the running Margin, builds the release, and opens it again.
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$exe = Join-Path $root 'target\release\margin-core.exe'

# WM_CLOSE to Margin's hidden dispatcher window: a normal quit, so the taskbar and work area are restored.
Add-Type -Namespace Margin -Name Win32 -MemberDefinition @'
[DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern System.IntPtr FindWindow(string cls, string title);
[DllImport("user32.dll")] public static extern bool PostMessage(System.IntPtr hwnd, uint msg, System.IntPtr w, System.IntPtr l);
'@
$window = [Margin.Win32]::FindWindow('MarginMainDispatcher', 'Margin')
if ($window -ne [IntPtr]::Zero) {
    [void][Margin.Win32]::PostMessage($window, 0x10, [IntPtr]::Zero, [IntPtr]::Zero)
}
Wait-Process -Name margin-core, margin-guard -Timeout 15 -ErrorAction SilentlyContinue
if (Get-Process margin-core, margin-guard -ErrorAction SilentlyContinue) {
    throw 'Margin is still running. Quit it from the tray icon, then run this again.'
}

Push-Location $root
try {
    cargo build --release --workspace
    $built = $LASTEXITCODE -eq 0
} finally {
    Pop-Location
}

# After a failed build the previous exe is reopened, so you are not left without Margin.
if (Test-Path $exe) { Start-Process $exe -WorkingDirectory (Split-Path $exe) }
if (-not $built) { throw 'Build failed; reopened the previous build if there was one.' }
Write-Host 'Margin restarted.'
