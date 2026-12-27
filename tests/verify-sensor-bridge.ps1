# Safe local artifact verification. Never invokes the bridge's hardware path.
[CmdletBinding()]
param(
    [Parameter(Mandatory=$true)][string]$PackageZip,
    [Parameter(Mandatory=$true)][string]$SourceZip,
    [string]$FullLocalCli,
    [string]$CoreCli
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 2
Add-Type -AssemblyName System.IO.Compression.FileSystem
$PackageZip = (Resolve-Path -LiteralPath $PackageZip).Path
$SourceZip = (Resolve-Path -LiteralPath $SourceZip).Path
$base = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$work = Join-Path $base ('target\bridge-smoke-' + [guid]::NewGuid().ToString('N').Substring(0,8))
$unpacked = Join-Path $work 'unpacked local bridge'
New-Item -ItemType Directory -Path $unpacked | Out-Null
$utf8 = [Text.UTF8Encoding]::new($false, $true)
$zip = [IO.Compression.ZipFile]::OpenRead($PackageZip)
try {
    $entries = @{}
    foreach ($entry in $zip.Entries) {
        $relative = $entry.FullName.Replace('\','/')
        if ($relative -notmatch '^[A-Za-z0-9_.-]+(?:/[A-Za-z0-9_.-]+)*$' -or ($relative -split '/') -contains '..' -or $entries.ContainsKey($relative)) {
            throw "Unexpected ZIP path: $relative"
        }
        $entries[$relative] = $entry
    }
    $proofStream = $entries['BUILD-PROOF.json'].Open()
    $reader = [IO.StreamReader]::new($proofStream,$utf8)
    try { $proof = $reader.ReadToEnd() | ConvertFrom-Json }
    finally { $reader.Dispose() }
    if ($proof.profile -ne 'local-review-only' -or $proof.publicly_distributable -ne $false -or $proof.target -ne 'win-x64/net472' -or $proof.inventory.Count + 1 -ne $entries.Count -or
        $proof.source_companion_sha256 -cne (Get-FileHash -LiteralPath $SourceZip).Hash) { throw 'Incorrect profile, manifest count, or source companion' }
    $nativePaths = @('valkyrie-sensor-bridge.exe')
    $lock = Get-Content -Raw -Encoding UTF8 -LiteralPath (Join-Path $base 'sensor-bridge\nuget-lock.json') | ConvertFrom-Json
    $noticeNames = @(Get-ChildItem -File -LiteralPath (Join-Path $base 'sensor-bridge\notices') | ForEach-Object {'notices/' + $_.Name})
    $allow = @('BUILD-PROOF.json','valkyrie-sensor-bridge.exe','valkyrie-sensor-bridge.exe.config',
        'nuget-lock.json','DO-NOT-DISTRIBUTE.txt','LOCAL-REVIEW.md','PROVENANCE.md') + $noticeNames
    foreach ($pkg in $lock.packages | Where-Object {$_.role -in @('runtime','framework-provided')}) {
        if ($pkg.role -eq 'runtime') {
            $asset = [IO.Path]::GetFileName($pkg.runtime_asset)
            $allow += $asset
            $nativePaths += $asset
            $runtime = @($proof.inventory | Where-Object path -CEQ $asset)
            if ($runtime.Count -ne 1 -or $runtime[0].sha256 -cne $pkg.runtime_sha256 -or $runtime[0].bytes -ne $pkg.runtime_size) {
                throw "Package manifest disagrees with the dependency lock: $asset"
            }
        }
        if ($pkg.PSObject.Properties['notice_entries']) {
            $allow += @($pkg.notice_entries | ForEach-Object { 'notices/' + $pkg.id + '-' + [IO.Path]::GetFileName($_) })
        }
    }
    if (@(Compare-Object -ReferenceObject @($entries.Keys) -DifferenceObject $allow).Count) {
        throw 'Unexpected or missing payload in the independent bridge candidate'
    }
    foreach ($row in $proof.inventory) {
        if (-not $entries.ContainsKey($row.path) -or $entries[$row.path].Length -ne $row.bytes) { throw "Incorrect size $($row.path)" }
        $file = $entries[$row.path].Open()
        $sha = [Security.Cryptography.SHA256]::Create()
        try { $actual = [BitConverter]::ToString($sha.ComputeHash($file)).Replace('-','') }
        finally { $file.Dispose(); $sha.Dispose() }
        if ($actual -cne $row.sha256) { throw "Incorrect content $($row.path)" }
    }
    $lockHash = (Get-FileHash -LiteralPath (Join-Path $base 'sensor-bridge\nuget-lock.json')).Hash
    $source = [IO.Compression.ZipFile]::OpenRead($SourceZip)
    try {
        $projectFiles = @('BridgeHost.cs','SensorProtocol.cs','SensorCollector.cs','BoardSensors.cs','SensorCatalog.cs','BridgeHost.manifest','BridgeHost.exe.config')
        if (@(Compare-Object $projectFiles @($proof.source_files.path)).Count) { throw 'Source proof is incomplete' }
        foreach ($row in $proof.source_files) {
            $srcEntry = @($source.Entries | Where-Object { $_.FullName.Replace('\','/') -ceq ('sensor-bridge/' + $row.path) })
            if ($srcEntry.Count -ne 1) { throw "Source companion missing $($row.path)" }
            $data = $srcEntry[0].Open()
            $sourceHasher = [Security.Cryptography.SHA256]::Create()
            try { $sourceHash = [BitConverter]::ToString($sourceHasher.ComputeHash($data)).Replace('-','') }
            finally { $data.Dispose(); $sourceHasher.Dispose() }
            if ($sourceHash -cne $row.sha256) { throw "Source mismatch $($row.path)" }
        }
    } finally { $source.Dispose() }
    if ($proof.nuget_lock_sha256 -cne $lockHash -or
        @($proof.inventory | Where-Object path -CEQ 'nuget-lock.json')[0].sha256 -cne $lockHash) { throw 'Unrecognised dependency lock' }
    foreach ($path in $allow) {
        $dest = Join-Path $unpacked $path
        $parent = Split-Path -Parent $dest
        if (!(Test-Path -LiteralPath $parent)) { New-Item -ItemType Directory -Path $parent | Out-Null }
        [IO.Compression.ZipFileExtensions]::ExtractToFile($entries[$path],$dest,$false)
    }
} finally { $zip.Dispose() }
Write-Host "PASS archive allowlist, source companion, local-only proof and $($nativePaths.Count - 1) locked runtime DLLs"
$exe = Join-Path $unpacked 'valkyrie-sensor-bridge.exe'
$pe = [IO.File]::ReadAllBytes($exe)
$header = [BitConverter]::ToInt32($pe,60)
if ([BitConverter]::ToUInt32($pe,$header) -ne 0x4550 -or [BitConverter]::ToUInt16($pe,$header+4) -ne 0x8664) { throw 'Not a Windows x64 PE' }
$lhm = [Reflection.Assembly]::ReflectionOnlyLoadFrom((Join-Path $unpacked 'LibreHardwareMonitorLib.dll'))
$pawn = @($lhm.GetManifestResourceNames() | Where-Object {$_ -like '*PawnIo*'})
if ($pawn.Count -ne 12) { throw "Embedded PawnIO inventory changed: $($pawn.Count)" }
Write-Host 'PASS Windows x64 and 12 embedded upstream PawnIO resources; no separate installer'
$help = @(& $exe --help)
if ($LASTEXITCODE -ne 0 -or !($help -match 'V360 HUD Studio sensor bridge 0\.5\.0 \(LHM 0\.9\.6, x64; VALKYRIE-MANAGED-1\)')) { throw 'Unexpected bridge identification' }
# The no-argument entry point must not start any hardware activity or write files.
$outLog = Join-Path $work 'default-out.txt'
$errLog = Join-Path $work 'default-err.txt'
$default = Start-Process -FilePath $exe -WorkingDirectory $unpacked -RedirectStandardOutput $outLog -RedirectStandardError $errLog -WindowStyle Hidden -PassThru
$null = $default.Handle # retain process handle so Windows PowerShell exposes ExitCode after a timed wait
if (!$default.WaitForExit(5000)) {
    Stop-Process -Id $default.Id -ErrorAction SilentlyContinue # only the fixture process we just created
    throw 'Default invocation did not exit'
}
if ($default.ExitCode -ne 64 -or !(Select-String -Quiet -LiteralPath $errLog -SimpleMatch 'No hardware collection started') -or
    (Test-Path -LiteralPath (Join-Path $unpacked 'telemetry.json'))) { throw 'Unexpected hardware-free default behaviour' }
Write-Host 'PASS default entry point refuses hardware collection'
$board = @(& $exe --contract-board-fixture)
if ($LASTEXITCODE -ne 0 -or !($board -match 'PASS managed board subtree')) { throw 'Board fixture failed' }
Write-Host $board
$catalogFile = Join-Path $work 'contract-sensors.json'
& $exe --contract-catalog-fixture $catalogFile
if ($LASTEXITCODE -ne 0) { throw 'Expanded catalog fixture failed' }
$rapid = (Get-Content -LiteralPath $catalogFile -Encoding UTF8 -Raw | ConvertFrom-Json)
if ($rapid.version -ne 1 -or !$rapid.partial -or @($rapid.sensors).Count -ne 5) { throw 'Expanded catalog fixture size or version mismatch' }
$voltage = $rapid.sensors | Where-Object { $_.name -eq 'Vcore' }
$zero = $rapid.sensors | Where-Object { $_.name -eq 'FANIN2' }
if ($voltage.id -cnotmatch '^[a-f0-9]{64}$' -or $voltage.hardware -notmatch ([string][char]0x4e3b) -or
    $voltage.kind -ne 'Voltage' -or $voltage.value -ne 1.125 -or
    $zero.value -ne 0 -or ($rapid.sensors | Where-Object { $_.name -eq 'Failed update' }).value -ne $null -or
    ($rapid.sensors | Where-Object { $_.name -eq 'Nonfinite' }).value -ne $null -or
    @($rapid.sensors | Where-Object { $_.name -like 'Duplicate*' }).Count -ne 0) { throw 'Expanded sensor values, stable IDs or Unicode were not preserved' }
Write-Host 'PASS expanded catalogue (version 1, UTF-8, stable IDs, valid zero, unavailable values, ambiguous duplicates)'
$bad = Join-Path $work 'bad-args.txt'
$prev = $ErrorActionPreference
try {
    $ErrorActionPreference = 'Continue'
    & $exe (Join-Path $work 'legacy-output.json') 1 2> $bad
    if ($LASTEXITCODE -ne 64 -or (Test-Path -LiteralPath (Join-Path $work 'legacy-output.json'))) {
        throw 'The historical automatic-launch arguments were accepted'
    }
} finally { $ErrorActionPreference = $prev }
Write-Host 'PASS legacy positional arguments cannot start the independent candidate'
# Exercise the real exe and same serializer/atomic writer without invoking SensorCollector.
$fixture = Join-Path $work 'fixture with spaces\telemetry.json'
& $exe --contract-fixture full $fixture
if ($LASTEXITCODE -ne 0) { throw 'Full fixture write failed' }
$bytes = [IO.File]::ReadAllBytes($fixture)
if ($bytes.Length -eq 0 -or $bytes[0] -ne 0x7B -or $bytes[$bytes.Length-1] -ne 0x7D) { throw 'Fixture is not complete UTF-8 without BOM' }
$full = $utf8.GetString($bytes) | ConvertFrom-Json
$expected = @(
    'timestamp_ms','cpu_temp','cpu_load','cpu_name','gpu_temp','gpu_load','gpu_fan_rpm',
    'gpu_name','cpu_fan_rpm','sys_fan_rpm','pump_rpm','mb_temp','cpu_power','gpu_power',
    'gpu_mem_used_mb','gpu_mem_total_mb','mem_used_mb','mem_total_mb','mem_percent'
)
$expectedCpuName = 'Fixture "CPU" \ ' + [char]10 + ' ' + [char]1 + ' ' + [char]0x6E29
if (@(Compare-Object -ReferenceObject $expected -DifferenceObject @($full.PSObject.Properties.Name)).Count -or
    $full.cpu_name -cne $expectedCpuName -or $full.cpu_temp -ne 42.25 -or $full.gpu_temp -ne 51.75 -or
    $full.mem_percent -ne 25 -or $null -ne $full.sys_fan_rpm -or $null -ne $full.mb_temp -or
    [Math]::Abs([DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() - [long]$full.timestamp_ms) -gt 10000) {
    throw 'Bad full fixture values, JSON keys, Unicode/escape handling, or freshness'
}
if ($FullLocalCli -or $CoreCli) {
    $prevFile = $env:VALKYRIE_TELEMETRY
    $prevManage = $env:VALKYRIE_MANAGE_BRIDGE
    $oldPreference = $ErrorActionPreference
    try {
        $env:VALKYRIE_TELEMETRY = $fixture
        $env:VALKYRIE_MANAGE_BRIDGE = '0'
        $ErrorActionPreference = 'Continue'
        if ($FullLocalCli) {
            $cli = (Resolve-Path -LiteralPath $FullLocalCli).Path
            & $cli --check-full-local
            if ($LASTEXITCODE -ne 0) { throw 'FullLocal preview comparison was given the wrong flavour' }
            $log = @(& $cli preview 2>&1 | ForEach-Object {$_.ToString()})
            if ($LASTEXITCODE -ne 0 -or !($log -match 'state: online=true cpu_temp=Some\(42\.25\) gpu_temp=Some\(51\.75\) mem=Some\(25\.0\)')) {
                throw ("FullLocal CLI did not read the bridge fixture as live: " + ($log -join '; '))
            }
            Write-Host 'PASS actual FullLocal CLI preview reads the fixture without starting any bridge'
        }
        if ($CoreCli) {
            $cli = (Resolve-Path -LiteralPath $CoreCli).Path
            & $cli --check-core-no-bridge
            if ($LASTEXITCODE -ne 0) { throw 'Core preview comparison was given the wrong flavour' }
            $log = @(& $cli preview 2>&1 | ForEach-Object {$_.ToString()})
            if ($LASTEXITCODE -ne 0 -or !($log -match 'state: online=false cpu_temp=None gpu_temp=None mem=None')) {
                throw 'Core preview incorrectly read the independent bridge fixture'
            }
            Write-Host 'PASS actual Core CLI preview ignores the same fixture'
        }
    } finally {
        $ErrorActionPreference = $oldPreference
        $env:VALKYRIE_TELEMETRY = $prevFile
        $env:VALKYRIE_MANAGE_BRIDGE = $prevManage
    }
}
& $exe --contract-fixture empty $fixture
if ($LASTEXITCODE -ne 0) { throw 'Atomic replacement failed' }
$empty = [IO.File]::ReadAllText($fixture,$utf8) | ConvertFrom-Json
foreach ($key in $expected) {
    if (!$empty.PSObject.Properties[$key]) { throw "Missing fixture key: $key" }
    if ($key -eq 'timestamp_ms') { continue }
    if ($key.EndsWith('_name')) {
        if ($empty.$key -cne '') { throw "Unexpected value in empty fixture $key" }
    } elseif ($null -ne $empty.$key) { throw "Unexpected value in empty fixture $key" }
}
if (@(Get-ChildItem -LiteralPath (Split-Path -Parent $fixture) -Filter '*.tmp').Count) { throw 'Atomic writer left orphan temp files' }
Write-Host 'PASS JSON contracts for all 19 fields, Unicode/nulls/freshness, and atomic file replacement'
Write-Host "[bridge-smoke] Evidence: $work"
