# Rebuild the independent, non-distributable Valkyrie sensor candidate.
[CmdletBinding()]
param(
    [string]$OutputDirectory,
    [string]$PackageCache,
    [switch]$Offline
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 2
if ($env:OS -ne 'Windows_NT' -or ![Environment]::Is64BitProcess) {
    throw 'Use 64-bit Windows PowerShell 5.1 or later, with .NET Framework 4.7.2 or later.'
}
Add-Type -AssemblyName System.IO.Compression.FileSystem
$base = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$src = Join-Path $base 'sensor-bridge'
$target = Join-Path $base 'target'
if (!$OutputDirectory) { $OutputDirectory = Join-Path $target ('sensor-bridge-local-' + [guid]::NewGuid().ToString('N').Substring(0,8)) }
if (![IO.Path]::IsPathRooted($OutputDirectory)) { $OutputDirectory = Join-Path $base $OutputDirectory }
$output = [IO.Path]::GetFullPath($OutputDirectory).TrimEnd('\')
if (!$output.StartsWith($target + '\', [StringComparison]::OrdinalIgnoreCase)) {
    throw 'Local-Review output must be a new directory below the source tree target directory; no dist or release output.'
}
# A junction must not defeat the local candidate output boundary.
$ancestor = $output
while ($ancestor.Length -ge $target.Length) {
    if (Test-Path -LiteralPath $ancestor) {
        if ((Get-Item -LiteralPath $ancestor -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) {
            throw "Local build output cannot traverse a reparse point: $ancestor"
        }
    }
    $ancestor = Split-Path -Parent $ancestor
}
if (Test-Path -LiteralPath $output) { throw "Output exists; choose a new directory: $output" }
if ($PackageCache) { $PackageCache = (Resolve-Path -LiteralPath $PackageCache).Path }
New-Item -ItemType Directory -Path $output | Out-Null
$work = New-Item -ItemType Directory -Path (Join-Path $output 'build')
$name = 'valkyrie-sensor-bridge-0.4.0-preview.4-win-x64-local-review'
$stage = New-Item -ItemType Directory -Path (Join-Path $output $name)
$notice = New-Item -ItemType Directory -Path (Join-Path $stage.FullName 'notices')
$download = New-Item -ItemType Directory -Path (Join-Path $work.FullName 'packages')
$tool = New-Item -ItemType Directory -Path (Join-Path $work.FullName 'tool')
$refs = New-Item -ItemType Directory -Path (Join-Path $work.FullName 'references')
$utf8 = [Text.UTF8Encoding]::new($false)
$lockPath = Join-Path $src 'nuget-lock.json'
$lock = Get-Content -Raw -Encoding UTF8 -LiteralPath $lockPath | ConvertFrom-Json
if ($lock.schema -ne 1 -or $lock.target -ne 'win-x64/net472') { throw 'Unexpected lock format' }
$proof = [ordered]@{
    profile = 'local-review-only'
    publicly_distributable = $false
    target = $lock.target
    compiler_license_and_source = ''
    framework_reference_license = ''
    nuget_lock_sha256 = (Get-FileHash -LiteralPath $lockPath).Hash
    acquired_packages = @()
    compiler = ''
    compiler_file_sha256 = ''
    compiler_flags = @()
    source_files = @()
    inventory = @()
    source_companion_sha256 = ''
}
function Copy-LockedZipEntry($Archive, [string]$Entry, [string]$Destination) {
    $match = @($Archive.Entries | Where-Object FullName -CEQ $Entry)
    if ($match.Count -ne 1) { throw "Missing or ambiguous archive entry: $Entry" }
    $parent = Split-Path -Parent $Destination
    if (!(Test-Path -LiteralPath $parent)) { New-Item -ItemType Directory -Path $parent | Out-Null }
    [IO.Compression.ZipFileExtensions]::ExtractToFile($match[0], $Destination, $false)
}
function PackagePath($Package) {
    $id = $Package.id.ToLowerInvariant()
    $version = $Package.version
    if ($id -notmatch '^[a-z][a-z0-9.-]*$' -or $version -notmatch '^[0-9]+\.[0-9]+\.[0-9]+$' -or
        $Package.archive_sha256 -notmatch '^[A-F0-9]{64}$') { throw 'Invalid package lock entry' }
    $leaf = "$id.$version.nupkg"
    $path = $null
    if ($PackageCache) {
        $candidate = Join-Path $PackageCache $leaf
        if (Test-Path -LiteralPath $candidate -PathType Leaf) { $path = $candidate }
    }
    if (!$path) {
        if ($Offline) { throw "Offline package missing: $leaf" }
        $path = Join-Path $download.FullName $leaf
        $uri = "https://api.nuget.org/v3-flatcontainer/$id/$version/$leaf"
        Write-Host "[bridge] downloading $id $version from NuGet"
        [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
        Invoke-WebRequest -UseBasicParsing -Uri $uri -OutFile $path -TimeoutSec 75
    }
    $sha = (Get-FileHash -LiteralPath $path).Hash
    $lockedSha512 = [BitConverter]::ToString([Convert]::FromBase64String($Package.archive_sha512)).Replace('-','')
    $sha512 = (Get-FileHash -LiteralPath $path -Algorithm SHA512).Hash
    if ($sha -cne $Package.archive_sha256 -or $sha512 -cne $lockedSha512) { throw "NuGet checksum mismatch: $leaf" }
    $script:proof.acquired_packages += $id + '@' + $version
    return $path
}

foreach ($pkg in $lock.packages) {
    $path = PackagePath $pkg
    $zip = [IO.Compression.ZipFile]::OpenRead($path)
    try {
        switch ($pkg.role) {
            'compiler' {
                $prefix = 'tasks/net472/'
                foreach ($entry in $zip.Entries) {
                    if (!$entry.Name -or !$entry.FullName.StartsWith($prefix, [StringComparison]::Ordinal)) { continue }
                    $relative = $entry.FullName.Substring($prefix.Length)
                    if ($relative -notmatch '^[A-Za-z0-9_.-]+(?:/[A-Za-z0-9_.-]+)*$' -or ($relative -split '/') -contains '..') {
                        throw "Invalid compiler-relative entry: $relative"
                    }
                    Copy-LockedZipEntry $zip $entry.FullName (Join-Path $tool.FullName $relative)
                }
                $proof.compiler_license_and_source = "$($pkg.license) $($pkg.repository.url)@$($pkg.repository.commit)"
            }
            'framework-reference' {
                foreach ($ref in @('mscorlib.dll','System.dll','System.Core.dll','System.Management.dll')) {
                    Copy-LockedZipEntry $zip "build/.NETFramework/v4.7.2/$ref" (Join-Path $refs.FullName $ref)
                }
                $proof.framework_reference_license = $pkg.license
            }
            'runtime' {
                $leaf = [IO.Path]::GetFileName($pkg.runtime_asset)
                if ($leaf -notmatch '^[A-Za-z0-9_.-]+\.dll$') { throw "Invalid runtime DLL: $leaf" }
                $dest = Join-Path $stage.FullName $leaf
                Copy-LockedZipEntry $zip $pkg.runtime_asset $dest
                if ((Get-FileHash -LiteralPath $dest).Hash -cne $pkg.runtime_sha256 -or (Get-Item -LiteralPath $dest).Length -ne $pkg.runtime_size) {
                    throw "Runtime DLL mismatch: $leaf"
                }
            }
            'framework-provided' {
                # For net472 the package metadata uses the installed framework assembly.
                if ($zip.GetEntry('lib/net462/System.Management.dll')) { throw 'Unexpected System.Management payload' }
            }
            default { throw "Unexpected package role: $($pkg.role)" }
        }
        if ($pkg.role -in @('runtime','framework-provided') -and $pkg.PSObject.Properties['notice_entries']) {
            foreach ($entry in $pkg.notice_entries) {
                $file = $pkg.id + '-' + [IO.Path]::GetFileName($entry)
                Copy-LockedZipEntry $zip $entry (Join-Path $notice.FullName $file)
            }
        }
    } finally { $zip.Dispose() }
}
$compiler = Join-Path $tool.FullName 'csc.exe'
$program = Join-Path $stage.FullName 'valkyrie-sensor-bridge.exe'
$expectedFiles = @('BridgeHost.cs','SensorCollector.cs','SensorProtocol.cs','BoardSensors.cs','SensorCatalog.cs')
$flags = @('/nologo','/noconfig','/nostdlib+','/target:exe','/platform:x64','/langversion:7.3','/optimize+','/debug-','/deterministic+','/warnaserror+','/utf8output')
$refArgs = @('mscorlib.dll','System.dll','System.Core.dll','System.Management.dll') | ForEach-Object { '/reference:' + (Join-Path $refs.FullName $_) }
$refArgs += '/reference:' + (Join-Path $stage.FullName 'LibreHardwareMonitorLib.dll')
$sourceArgs = @($expectedFiles | ForEach-Object { Join-Path $src $_ })
$proof.source_files = @($expectedFiles + @('BridgeHost.manifest','BridgeHost.exe.config') | ForEach-Object {
    [ordered]@{ path = $_; sha256 = (Get-FileHash -LiteralPath (Join-Path $src $_)).Hash }
})
$proof.compiler = ((& $compiler /version) | Out-String).Trim()
if ($LASTEXITCODE -ne 0 -or !$proof.compiler.StartsWith('4.14.0')) { throw "Unexpected Roslyn version: $($proof.compiler)" }
$proof.compiler_file_sha256 = (Get-FileHash -LiteralPath $compiler).Hash
$proof.compiler_flags = $flags + @('/pathmap:<sensor-bridge>=/_/sensor-bridge','/win32manifest:BridgeHost.manifest')
& $compiler @flags @refArgs ('/out:' + $program) ('/pathmap:' + $src + '=/_/sensor-bridge') ('/win32manifest:' + (Join-Path $src 'BridgeHost.manifest')) @sourceArgs
if ($LASTEXITCODE -ne 0) { throw "Roslyn bridge compilation failed: $LASTEXITCODE" }
Copy-Item -LiteralPath (Join-Path $src 'BridgeHost.exe.config') -Destination ($program + '.config')
Copy-Item -LiteralPath (Join-Path $src 'LOCAL-REVIEW.md') -Destination $stage.FullName
Copy-Item -LiteralPath (Join-Path $src 'PROVENANCE.md') -Destination $stage.FullName
Copy-Item -LiteralPath $lockPath -Destination $stage.FullName
foreach ($item in @(Get-ChildItem -LiteralPath (Join-Path $src 'notices') -File)) {
    Copy-Item -LiteralPath $item.FullName -Destination $notice.FullName
}
[IO.File]::WriteAllText((Join-Path $stage.FullName 'DO-NOT-DISTRIBUTE.txt'),
    "LOCAL REVIEW ONLY. Do not upload this package to any public release. This build does not replace Core or legacy FullLocal." + [Environment]::NewLine, $utf8)
$sourceStage = New-Item -ItemType Directory -Path (Join-Path $work.FullName 'source-companion')
$sourceDir = New-Item -ItemType Directory -Path (Join-Path $sourceStage.FullName 'sensor-bridge')
$sourcePackaging = New-Item -ItemType Directory -Path (Join-Path $sourceStage.FullName 'packaging')
$sourceTests = New-Item -ItemType Directory -Path (Join-Path $sourceStage.FullName 'tests')
foreach ($p in $expectedFiles + @('BridgeHost.exe.config','BridgeHost.manifest','nuget-lock.json','LOCAL-REVIEW.md','PROVENANCE.md','notices','.gitattributes')) {
    Copy-Item -LiteralPath (Join-Path $src $p) -Destination $sourceDir.FullName -Recurse
}
Copy-Item -LiteralPath $PSCommandPath -Destination $sourcePackaging.FullName
Copy-Item -LiteralPath (Join-Path $base 'tests\verify-sensor-bridge.ps1') -Destination $sourceTests.FullName
$sourceZip = Join-Path $output ($name + '-source.zip')
[IO.Compression.ZipFile]::CreateFromDirectory($sourceStage.FullName, $sourceZip, [IO.Compression.CompressionLevel]::Optimal, $false)
$proof.source_companion_sha256 = (Get-FileHash -LiteralPath $sourceZip).Hash
$proof.inventory = @(Get-ChildItem -LiteralPath $stage.FullName -Recurse -File | Sort-Object FullName | ForEach-Object {
    [ordered]@{
        path = $_.FullName.Substring($stage.FullName.Length + 1).Replace('\','/')
        bytes = $_.Length
        sha256 = (Get-FileHash -LiteralPath $_.FullName).Hash
    }
})
$proofFile = Join-Path $output 'BUILD-PROOF.json'
[IO.File]::WriteAllText($proofFile, (($proof | ConvertTo-Json -Depth 8) + [Environment]::NewLine), $utf8)
Copy-Item -LiteralPath $proofFile -Destination $stage.FullName
$binaryZip = Join-Path $output ($name + '.zip')
[IO.Compression.ZipFile]::CreateFromDirectory($stage.FullName, $binaryZip, [IO.Compression.CompressionLevel]::Optimal, $false)
@($binaryZip,$sourceZip,$proofFile) | ForEach-Object {
    '{0}  {1}  {2}' -f (Get-FileHash -LiteralPath $_).Hash,(Split-Path -Leaf $_),(Get-Item -LiteralPath $_).Length
} | Set-Content -LiteralPath (Join-Path $output 'SHA256SUMS.txt') -Encoding ASCII
Write-Host "[bridge] local-only artifacts: $output"
