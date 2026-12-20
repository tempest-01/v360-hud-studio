# Audit the local product and, when supplied, its exact independent-bridge build source.
# No binary is executed and the public release gate is never cleared here.
[CmdletBinding()]
param(
    [Parameter(Mandatory=$true)][string]$PackageZip,
    [string]$SourceZip,
    [switch]$CheckPublicRelease
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 2
. (Join-Path $PSScriptRoot 'core-archive.ps1')
$repo = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$package = (Resolve-Path -LiteralPath $PackageZip).Path
Assert-SensorReviewArchive $package $repo
$zip = [IO.Compression.ZipFile]::OpenRead($package)
try {
    $entries = @{}
    foreach ($entry in $zip.Entries) { $entries[$entry.FullName.Replace('\','/')] = $entry }
    $noticePaths = @('LICENSE','LICENSING-SCOPE.md')
    $noticePaths += @($CoreNativeNotices | ForEach-Object { 'licenses/' + $_ })
    $noticePaths += @($PortableProtocolNotices | ForEach-Object { 'licenses/protocol/' + $_ })
    foreach ($relative in $noticePaths) {
        if ((Get-ArchiveEntrySha256 $entries[$relative]) -cne (Get-FileHash -LiteralPath (Join-Path $repo $relative)).Hash) {
            throw "Packaged license or attribution mismatch: $relative"
        }
    }
    $bridgeBase = 'runtime/sensor-review/'
    $lockPath = Join-Path $repo 'sensor-bridge/nuget-lock.json'
    if ((Get-ArchiveEntrySha256 $entries[$bridgeBase + 'nuget-lock.json']) -cne (Get-FileHash -LiteralPath $lockPath).Hash) {
        throw 'Bridge lock in product does not match the source dependency lock'
    }
    $lock = Get-Content -Raw -Encoding UTF8 -LiteralPath $lockPath | ConvertFrom-Json
    foreach ($dependency in $lock.packages | Where-Object role -eq 'runtime') {
        $leaf = [IO.Path]::GetFileName($dependency.runtime_asset)
        $entry = $entries[$bridgeBase + $leaf]
        if ($entry.Length -ne $dependency.runtime_size -or (Get-ArchiveEntrySha256 $entry) -cne $dependency.runtime_sha256) {
            throw "Unexpected bytes for pinned bridge runtime: $leaf"
        }
    }
    $proof = Get-ZipEntryText $entries['runtime/sensor-review/BUILD-PROOF.json'] | ConvertFrom-Json
    if ($proof.publicly_distributable -ne $false -or $proof.profile -cne 'local-review-only') { throw 'Local bridge approval boundary is absent' }
    if ($SourceZip -and (Get-FileHash -LiteralPath $SourceZip).Hash -cne $proof.source_companion_sha256) {
        throw 'Independent bridge build source is not the exact source recorded by the packaged bridge'
    }
} finally { $zip.Dispose() }

[ordered]@{
    candidate = [IO.Path]::GetFileName($package)
    candidate_sha256 = (Get-FileHash -LiteralPath $package).Hash
    inventory_and_manifest_verified = $true
    ffmpeg_bundled = $false
    native_licenses_protocol_and_bridge_lock_verified = $true
    bridge_source_match_checked = [bool]$SourceZip
    public_release_ready = $false
    blockers = @(
        'Windows/V360 real-device acceptance is deferred.',
        'Review final third-party and codec/distribution conditions by region and channel.',
        'Use audit-external-media.py on the exact source, product and matching notice/source archives; an integrity check is not permission to publish.'
    )
} | ConvertTo-Json -Depth 4
if ($CheckPublicRelease) { throw 'Public release remains on HOLD; archive integrity and codec playback do not grant distribution rights.' }

