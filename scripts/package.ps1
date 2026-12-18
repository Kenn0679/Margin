#Requires -Version 5.1
<#
.SYNOPSIS
    Tests and packages the portable ZIP and Inno Setup installer into dist\.
.PARAMETER Version
    Skips the question. Written into both Cargo.toml files.
.PARAMETER Publish
    Also commits the version, pushes the current branch and uploads the signed packages to GitHub
    as a DRAFT release (needs `gh auth login`). Nothing is public until you press Publish there.
.PARAMETER TestSkip
    libtest name filters to skip (substring match). CI uses it for tests that need a GPU or an interactive desktop.
.PARAMETER SigningThumbprint
    Thumbprint of the code-signing certificate in Cert:\CurrentUser\My.
    Required for -Publish. Local packages can be built without a certificate.
#>
param(
    [string]$Version,
    [switch]$Publish,
    [string[]]$TestSkip = @(),
    [string]$SigningThumbprint = $env:MARGIN_SIGNING_THUMBPRINT
)

$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
Set-Location $root

if ($Publish -and -not $SigningThumbprint) {
    throw 'Publishing requires a trusted code-signing certificate. Set MARGIN_SIGNING_THUMBPRINT or pass -SigningThumbprint.'
}

$iscc = @(
    (Get-Command ISCC.exe -ErrorAction SilentlyContinue).Source
    "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe"
    "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe"
) | Where-Object { $_ -and (Test-Path -LiteralPath $_ -PathType Leaf) } | Select-Object -First 1
if (-not $iscc) { throw 'Inno Setup 6 is required to build the installer.' }

$signTool = $null
$signArgs = @()
if ($SigningThumbprint) {
    $SigningThumbprint = $SigningThumbprint -replace '\s', ''
    if ($SigningThumbprint -notmatch '^[0-9a-fA-F]{40}$') { throw 'Expected a 40-character certificate thumbprint.' }
    $certificate = Get-ChildItem Cert:\CurrentUser\My -CodeSigningCert |
        Where-Object Thumbprint -EQ $SigningThumbprint
    $now = Get-Date
    if (-not $certificate -or -not $certificate.HasPrivateKey -or
        $certificate.NotBefore -gt $now -or $certificate.NotAfter -lt $now) {
        throw 'No current code-signing certificate with this thumbprint and private key in Cert:\CurrentUser\My.'
    }
    $signTool = (Get-Command signtool.exe -ErrorAction SilentlyContinue).Source
    if (-not $signTool) {
        $sdk = "${env:ProgramFiles(x86)}\Windows Kits\10\bin"
        $signTool = Get-ChildItem $sdk -Directory -ErrorAction SilentlyContinue |
            Where-Object Name -Match '^10\.\d+\.\d+\.\d+$' |
            Sort-Object { [version]$_.Name } -Descending |
            ForEach-Object { Join-Path $_.FullName 'x64\signtool.exe' } |
            Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1
    }
    if (-not $signTool) { throw 'SignTool from the Windows SDK is required for signing.' }
    $signArgs = 'sign', '/sha1', $SigningThumbprint, '/fd', 'SHA256',
        '/tr', 'http://timestamp.digicert.com', '/td', 'SHA256'
}

function Assert-Signature([string]$path) {
    & $signTool verify /pa /all /tw $path
    if ($LASTEXITCODE -ne 0) { throw "Signature verification failed: $path" }
    $signature = Get-AuthenticodeSignature -LiteralPath $path
    if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Thumbprint -ne $SigningThumbprint -or
        -not $signature.TimeStamperCertificate) {
        throw "Expected a trusted, timestamped signature from the selected certificate: $path"
    }
}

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
$skipArgs = @($TestSkip | ForEach-Object { '--skip'; $_ })
cargo test --release --workspace --target-dir $target -- @skipArgs
if ($LASTEXITCODE -ne 0) { throw 'Tests failed; nothing packaged.' }
cargo build --release --workspace --target-dir $target
if ($LASTEXITCODE -ne 0) { throw 'Build failed; nothing packaged.' }

$dist = Join-Path $root 'dist'
$stage = Join-Path $dist $name
$zip = Join-Path $dist "$name.zip"
$installer = Join-Path $dist "$name-setup.exe"
if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
New-Item -ItemType Directory -Force (Join-Path $stage 'scripts') | Out-Null
Copy-Item "$target\release\margin-core.exe", "$target\release\margin-guard.exe", LICENSE, README.md, THIRD_PARTY_NOTICES.md $stage
Copy-Item scripts\emergency-reset.ps1 (Join-Path $stage 'scripts')
if ($signTool) {
    foreach ($binary in 'margin-core.exe', 'margin-guard.exe') {
        $path = Join-Path $stage $binary
        & $signTool @signArgs $path
        if ($LASTEXITCODE -ne 0) { throw "Signing failed: $binary" }
        Assert-Signature $path
    }
}
$installerArgs = '/Qp', "/DAppVersion=$Version", "/DStage=$stage", "/DOutDir=$dist", "/DOutName=$name-setup"
if ($signTool) {
    # Inno substitutes $q and $f with quoted paths. Use its signing hook for Setup and Uninstall.
    $installerArgs += '/DUseAuthenticode'
    $installerArgs += ('-sMarginAuthenticode=$q{0}$q {1} $f' -f ($signTool.Replace('$', '$$')), ($signArgs -join ' '))
}
& $iscc @installerArgs installer.iss
if ($LASTEXITCODE -ne 0) { throw 'Installer build failed.' }
if ($signTool) { Assert-Signature $installer }
Compress-Archive -Path "$stage\*" -DestinationPath $zip -Force
Remove-Item $stage -Recurse -Force
foreach ($asset in $zip, $installer) {
    $hash = (Get-FileHash -LiteralPath $asset -Algorithm SHA256).Hash
    Set-Content -LiteralPath "$asset.sha256" -Value "$hash  $(Split-Path $asset -Leaf)" -Encoding ascii
    Write-Host "Packaged $asset"
}

if ($Publish) {
    $files = @($manifests) + 'Cargo.lock'
    if (git status --porcelain -- $files) {
        git commit -m "chore: release $tag" -- $files
        if ($LASTEXITCODE -ne 0) { throw 'Could not commit the version change.' }
    }
    git push origin HEAD
    if ($LASTEXITCODE -ne 0) { throw 'Push failed; nothing uploaded.' }
    gh release create $tag $zip "$zip.sha256" $installer "$installer.sha256" --draft --title "Margin $tag" --generate-notes --target (git rev-parse HEAD)
    if ($LASTEXITCODE -ne 0) { throw 'Upload to GitHub failed.' }
    Write-Host 'Draft release created. Review and publish it on GitHub.'
}
