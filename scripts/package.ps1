#Requires -Version 5.1
<#
.SYNOPSIS
    Asks for the version, then tests, builds and zips a release into dist\. The running Margin is left alone.
.PARAMETER Version
    Skips the question. Written into both Cargo.toml files.
.PARAMETER Publish
    Also commits the version, pushes the current branch and uploads the zip to GitHub
    as a DRAFT release (needs `gh auth login`). Nothing is public until you press Publish there.
#>
param([string]$Version, [switch]$Publish)

$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
Set-Location $root

$manifests = 'src-tauri\Cargo.toml', 'src-guard\Cargo.toml'
$current = (Select-String -Path $manifests[0] -Pattern '^version = "(.+)"').Matches[0].Groups[1].Value
if (-not $Version) { $Version = Read-Host "What version is this release? (Enter keeps $current)" }
if (-not $Version) { $Version = $current }
$Version = $Version.Trim() -replace '^v', ''
if ($Version -notmatch '^\d+\.\d+\.\d+$') { throw "'$Version' is not a version like 0.2.0." }
$tag = "v$Version"
$name = "Margin-$tag-win64"

# The version files are committed by -Publish itself, so they do not count as dirty.
$dirty = git status --porcelain --untracked-files=no | Where-Object { $_ -notmatch 'Cargo\.(toml|lock)$' }
if ($dirty) { Write-Warning "Uncommitted changes will be in this build:`n$($dirty -join "`n")" }
if ($Publish) {
    if ($dirty) { throw 'Commit or stash first: a published build must match a commit.' }
    if (git ls-remote --tags origin "refs/tags/$tag") { throw "$tag already exists on GitHub. Choose a newer version." }
}

$versionLine = [regex]'(?m)^version = "[^"]+"'
foreach ($manifest in $manifests) {
    $path = Join-Path $root $manifest
    $text = [IO.File]::ReadAllText($path)
    [IO.File]::WriteAllText($path, $versionLine.Replace($text, "version = `"$Version`"", 1))
}

# Its own target folder, so a running Margin does not lock the output.
$target = Join-Path $root 'target\package'
cargo test --release --workspace --target-dir $target
if ($LASTEXITCODE -ne 0) { throw 'Tests failed; nothing packaged.' }
cargo build --release --workspace --target-dir $target
if ($LASTEXITCODE -ne 0) { throw 'Build failed; nothing packaged.' }

$dist = Join-Path $root 'dist'
$stage = Join-Path $dist $name
$zip = Join-Path $dist "$name.zip"
if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
New-Item -ItemType Directory -Force (Join-Path $stage 'scripts') | Out-Null
Copy-Item "$target\release\margin-core.exe", "$target\release\margin-guard.exe", LICENSE, README.md, THIRD_PARTY_NOTICES.md $stage
Copy-Item scripts\emergency-reset.ps1 (Join-Path $stage 'scripts')
Compress-Archive -Path "$stage\*" -DestinationPath $zip -Force
Remove-Item $stage -Recurse -Force
$hash = (Get-FileHash $zip -Algorithm SHA256).Hash
Set-Content "$zip.sha256" "$hash  $name.zip" -Encoding ascii
Write-Host "Packaged $zip"

if ($Publish) {
    $files = @($manifests) + 'Cargo.lock'
    if (git status --porcelain -- $files) {
        git commit -m "chore: release $tag" -- $files
        if ($LASTEXITCODE -ne 0) { throw 'Could not commit the version change.' }
    }
    git push origin HEAD
    if ($LASTEXITCODE -ne 0) { throw 'Push failed; nothing uploaded.' }
    gh release create $tag $zip "$zip.sha256" --draft --title "Margin $tag" --generate-notes --target (git rev-parse HEAD)
    if ($LASTEXITCODE -ne 0) { throw 'Upload to GitHub failed.' }
    Write-Host 'Draft release created. Review and publish it on GitHub.'
}
