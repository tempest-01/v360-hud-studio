# Package an exact new Windows build and its source materials, without uploading.
[CmdletBinding()]
param(
    [Parameter(Mandatory=$true)][string]$PackageZip,
    [Parameter(Mandatory=$true)][string]$BridgeSourceZip,
    [Parameter(Mandatory=$true)][string]$PriorCompanion,
    [string]$OutputDirectory = ''
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 2
. (Join-Path $PSScriptRoot 'local-review-output.ps1')
$repo = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$product = (Resolve-Path -LiteralPath $PackageZip).Path
$bridge = (Resolve-Path -LiteralPath $BridgeSourceZip).Path
$prior = (Resolve-Path -LiteralPath $PriorCompanion).Path
$destination = Resolve-LocalReviewOutput $repo $OutputDirectory
if (Test-Path -LiteralPath $destination) { throw 'Review output already exists; choose a fresh directory.' }

$neutral = Join-Path $repo 'tools/generate-neutral-assets.py'
$audit = Join-Path $PSScriptRoot 'audit-external-media.py'
& (Join-Path $PSScriptRoot 'release-audit.ps1') -PackageZip $product -SourceZip $bridge | Out-Null
Push-Location -LiteralPath $repo
try {
    & python $neutral --check
    if ($LASTEXITCODE -ne 0) { throw 'Refusing to export a source tree that is not the neutral asset variant.' }
} finally { Pop-Location }

$versionLine = Get-Content -Raw -LiteralPath (Join-Path $repo 'Cargo.toml')
if ($versionLine -notmatch '(?m)^version = "([0-9]+\.[0-9]+\.[0-9]+)"') { throw 'Cannot read product version.' }
$prefix = 'V360-HUD-Studio-' + $Matches[1]
New-Item -ItemType Directory -Path $destination | Out-Null
$windows = Join-Path $destination ($prefix + '-Windows-x64-Portable-Review.zip')
$source = Join-Path $destination ($prefix + '-Source-MITNC-1.1.zip')
$companion = Join-Path $destination ($prefix + '-Third-Party-Sources-and-Notices.zip')
Copy-Item -LiteralPath $product -Destination $windows
& python $audit build-source --root $repo --output $source
if ($LASTEXITCODE -ne 0) { throw 'Clean source archive check failed.' }
& python $audit rebuild-companion --prior $prior --product $windows --bridge-sources $bridge --output $companion
if ($LASTEXITCODE -ne 0) { throw 'Third-party source/notice companion assembly failed.' }
$report = @(& python $audit audit --source $source --product $windows --companion $companion)
if ($LASTEXITCODE -ne 0) { throw 'Final source/product/companion audit failed.' }
$evidence = $report -join [char]10
[IO.File]::WriteAllText((Join-Path $destination 'ARCHIVE-AUDIT.json'), ($evidence + [char]10), [Text.UTF8Encoding]::new($false))
$checksums = @($windows,$source,$companion) | ForEach-Object {
    '{0}  {1}' -f (Get-FileHash -LiteralPath $_).Hash,(Split-Path -Leaf $_)
}
[IO.File]::WriteAllText((Join-Path $destination 'CHECKSUMS.txt'), (($checksums -join [char]10)+[char]10), [Text.UTF8Encoding]::new($false))
Write-Host $evidence
Write-Host "Review files staged only: $destination"

