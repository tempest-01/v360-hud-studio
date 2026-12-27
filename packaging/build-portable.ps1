# Produce one native-first Windows x64 portable product for local review.
# There is no media downloader, FFmpeg bundle input or alternate release flavor.
[CmdletBinding()]
param(
    [string]$OutputDirectory = '',
    [string]$CargoTargetDirectory = '',
    [switch]$SensorReview,
    [string]$BridgePackageCache = ''
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'core-archive.ps1')
. (Join-Path $PSScriptRoot 'local-review-output.ps1')
$repo = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
Set-Location $repo
$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"

$cargoToml = Get-Content -Raw -LiteralPath (Join-Path $repo 'Cargo.toml')
if ($cargoToml -notmatch '(?m)^version = "([^"]+)"') { throw 'cannot read package version' }
$version = $Matches[1]
$name = "valkyrie-hud-$version-sensor-review-local"
$OutputDirectory = Resolve-LocalReviewOutput $repo $OutputDirectory
if (!$CargoTargetDirectory) { $CargoTargetDirectory = Join-Path $OutputDirectory 'cargo-target' }
$CargoTargetDirectory = Resolve-LocalReviewOutput $repo $CargoTargetDirectory
$stage = Join-Path $OutputDirectory $name
$zip = Join-Path $OutputDirectory "$name.zip"
$sensorSources = Join-Path $OutputDirectory ($name + '-sensor-sources.zip')
$bridgeWork = Join-Path $OutputDirectory 'independent-sensor-build'
foreach ($target in @($stage,$zip,$sensorSources,$bridgeWork)) {
    if (Test-Path -LiteralPath $target) { throw "Package output exists; choose a fresh directory: $target" }
}
$features = 'portable,sensor-review'
Write-Host "[package] building Windows x64 SensorReview for $version"
$previousTarget = $env:CARGO_TARGET_DIR
try {
    $env:CARGO_TARGET_DIR = $CargoTargetDirectory
    & cmd.exe /c "build.cmd build --release --locked --target x86_64-pc-windows-msvc --features $features"
    if ($LASTEXITCODE -ne 0) { throw "root release build failed: $LASTEXITCODE" }
    & cmd.exe /c "build.cmd build --release --locked --target x86_64-pc-windows-msvc --features $features --manifest-path editor\Cargo.toml"
    if ($LASTEXITCODE -ne 0) { throw "editor release build failed: $LASTEXITCODE" }
} finally { $env:CARGO_TARGET_DIR = $previousTarget }
$cargoRelease = Join-Path $CargoTargetDirectory 'x86_64-pc-windows-msvc\release'

$bridgeArgs = @{ OutputDirectory = $bridgeWork }
if ($BridgePackageCache) { $bridgeArgs.PackageCache = $BridgePackageCache; $bridgeArgs.Offline = $true }
& (Join-Path $PSScriptRoot 'build-sensor-bridge.ps1') @bridgeArgs
$helperName = 'valkyrie-sensor-bridge-0.4.0-preview.4-win-x64-local-review'
$helperArchive = Join-Path $bridgeWork ($helperName + '.zip')
$helperSource = Join-Path $bridgeWork ($helperName + '-source.zip')
# The independently elevated bridge must match the digests compiled into the editor.
foreach ($line in [IO.File]::ReadAllLines((Join-Path $repo 'sensor-bridge/elevation-allowlist.tsv'))) {
    $pin = $line.Split([char]9)
    if ($pin.Count -ne 2 -or $pin[1] -notmatch '^[A-Za-z0-9_.-]+$' -or (Get-FileHash -LiteralPath (Join-Path (Join-Path $bridgeWork $helperName) $pin[1])).Hash -ne $pin[0]) { throw 'Bridge differs from elevation allowlist' }
}
& (Join-Path $repo 'tests/verify-sensor-bridge.ps1') -PackageZip $helperArchive -SourceZip $helperSource

New-Item -ItemType Directory -Path $stage,(Join-Path $stage 'licenses/protocol'),(Join-Path $stage 'runtime') | Out-Null
foreach ($binary in @('valkyrie-hud.exe','valkyrie-hud-editor.exe')) {
    Copy-Item -LiteralPath (Join-Path $cargoRelease $binary) -Destination (Join-Path $stage $binary)
}
Copy-Item -LiteralPath (Join-Path $bridgeWork $helperName) -Destination (Join-Path $stage 'runtime/sensor-review') -Recurse
foreach ($relative in $CoreAssets + @('LICENSE','LICENSING-SCOPE.md')) {
    $destination = Join-Path $stage $relative
    New-Item -ItemType Directory -Path (Split-Path -Parent $destination) -Force | Out-Null
    Copy-Item -LiteralPath (Join-Path $repo $relative) -Destination $destination
}
Copy-Item -LiteralPath (Join-Path $repo 'licenses/SENSOR-REVIEW-THIRD-PARTY.md') -Destination (Join-Path $stage 'licenses/THIRD-PARTY.md')
foreach ($notice in $CoreNativeNotices) {
    Copy-Item -LiteralPath (Join-Path $repo ('licenses/' + $notice)) -Destination (Join-Path $stage ('licenses/' + $notice))
}
foreach ($notice in $PortableProtocolNotices) {
    Copy-Item -LiteralPath (Join-Path $repo ('licenses/protocol/' + $notice)) -Destination (Join-Path $stage ('licenses/protocol/' + $notice))
}
Copy-Item -LiteralPath (Join-Path $repo 'docs/PROTOCOL-ORIGINS.md') -Destination (Join-Path $stage 'licenses/protocol/PROTOCOL-ORIGINS.md')

foreach ($binary in @('valkyrie-hud.exe','valkyrie-hud-editor.exe')) {
    foreach ($query in @('--check-package','--check-sensor-review-local')) {
        $probe = Start-Process -FilePath (Join-Path $stage $binary) -ArgumentList $query -WindowStyle Hidden -Wait -PassThru
        if ($probe.ExitCode -ne 0) { throw "Portable check failed: $binary $query ($($probe.ExitCode))" }
    }
}

$readmeTemplate = [IO.File]::ReadAllText((Join-Path $PSScriptRoot 'README-portable.txt'), [Text.Encoding]::UTF8)
[IO.File]::WriteAllText((Join-Path $stage 'README-portable.txt'), $readmeTemplate.Replace('{VERSION}', $version), [Text.UTF8Encoding]::new($false))
$rows = Get-ChildItem -LiteralPath $stage -Recurse -File | Sort-Object FullName | ForEach-Object {
    $relative = $_.FullName.Substring($stage.Length + 1).Replace('\','/')
    '{0}{1}{2}{1}{3}' -f $relative,[char]9,$_.Length,(Get-FileHash -LiteralPath $_.FullName).Hash
}
[IO.File]::WriteAllText((Join-Path $stage 'MANIFEST.tsv'), ($rows -join [char]10) + [char]10, [Text.UTF8Encoding]::new($false))

Add-Type -AssemblyName System.IO.Compression.FileSystem
[IO.Compression.ZipFile]::CreateFromDirectory($stage,$zip,[IO.Compression.CompressionLevel]::Optimal,$false)
Copy-Item -LiteralPath $helperSource -Destination $sensorSources
& (Join-Path $PSScriptRoot 'release-audit.ps1') -PackageZip $zip -SourceZip $sensorSources | Out-Null
Write-Host "[package] single runnable ZIP: $zip"
Write-Host "[package] matching bridge build source for companion assembly (not a runnable product): $sensorSources"

