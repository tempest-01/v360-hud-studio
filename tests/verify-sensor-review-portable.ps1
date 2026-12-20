# Real packaged binaries, fake telemetry only. Never requests --run-managed-sensors or starts streaming.
param(
    [Parameter(Mandatory=$true)][string]$PackageZip,
    [Parameter(Mandatory=$true)][string]$SourceZip
)
$ErrorActionPreference = 'Stop'
. (Join-Path (Split-Path -Parent $PSScriptRoot) 'packaging\core-archive.ps1')
$zip = (Resolve-Path -LiteralPath $PackageZip).Path
$SourceZip = (Resolve-Path -LiteralPath $SourceZip).Path
$base = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..\target')).Path
$work = Join-Path $base ('sensor-runtime-smoke-' + [guid]::NewGuid().ToString('N'))
$unpacked = Join-Path $work 'portable sensor review'
$declined = $false
Assert-SensorReviewArchive $zip (Split-Path -Parent $PSScriptRoot)
try { Assert-CoreArchive $zip } catch { $declined = $true }
if (!$declined) { throw 'A sensor package passed the Core allowlist' }
Expand-Archive -LiteralPath $zip -DestinationPath $unpacked
if ((Test-Path -LiteralPath (Join-Path $unpacked 'runtime\lhm')) -or (Test-Path -LiteralPath (Join-Path $unpacked 'data'))) {
    throw 'Unexpected legacy bridge directory or user/session state in the package'
}
$bridgeDir = Join-Path $unpacked 'runtime\sensor-review'
$bridge = Join-Path $bridgeDir 'valkyrie-sensor-bridge.exe'
$proof = Get-Content -Raw -LiteralPath (Join-Path $bridgeDir 'BUILD-PROOF.json') | ConvertFrom-Json
if ($proof.publicly_distributable -ne $false -or $proof.source_companion_sha256 -ne (Get-FileHash -LiteralPath $SourceZip).Hash) {
    throw 'Source companion or private status does not match packaged helper'
}
foreach ($binary in @('valkyrie-hud.exe','valkyrie-hud-editor.exe')) {
    foreach ($query in @('--check-sensor-review-local','--check-core-no-bridge','--check-full-local')) {
        $r = Start-Process -FilePath (Join-Path $unpacked $binary) -ArgumentList $query -WindowStyle Hidden -Wait -PassThru
        if (($r.ExitCode -eq 0) -ne ($query -eq '--check-sensor-review-local')) {
            throw "Incorrect flavour acknowledgement: $binary $query"
        }
    }
}
if ((& $bridge --managed-protocol) -cne 'VALKYRIE-MANAGED-1' -or $LASTEXITCODE -ne 0) { throw 'Unexpected packaged bridge protocol' }
Write-Host 'PASS exact sensor-review profile; no old bridge or saved session; Core allowlist rejects archive'
$sample = Join-Path $unpacked 'data\sensor-session-123-1\telemetry.json'
$marker = [IO.Path]::ChangeExtension($sample, 'active')
$catalog = [IO.Path]::ChangeExtension($sample, 'sensors-v1.json')
$cli = Join-Path $unpacked 'valkyrie-hud.exe'
$envNames = @('VALKYRIE_TELEMETRY','VALKYRIE_SENSOR_SESSION','VALKYRIE_MANAGE_BRIDGE')
$previous = @{}
foreach ($k in $envNames) { $previous[$k] = [Environment]::GetEnvironmentVariable($k,'Process') }
function Preview-Line([bool]$wantSensor) {
    $ErrorActionPreference = 'Continue'
    $tail = @(& $cli preview 2>&1 | ForEach-Object { $_.ToString() })
    $needle = if ($wantSensor) { 'state: online=true cpu_temp=Some\(42\.25\)' } else { 'state: online=false cpu_temp=None gpu_temp=None mem=None' }
    if ($LASTEXITCODE -ne 0 -or !($tail -match $needle)) { throw ('Unexpected preview: ' + ($tail -join ' ')) }
}
$p = $null
try {
    $env:VALKYRIE_SENSOR_SESSION = $null
    $env:VALKYRIE_MANAGE_BRIDGE = '1'
    $external = Join-Path $unpacked 'data\telemetry.json'
    & $bridge --contract-fixture full $external
    if ($LASTEXITCODE -ne 0) { throw 'Unable to construct external fixture' }
    $env:VALKYRIE_TELEMETRY = $external
    Preview-Line $false
    New-Item -ItemType Directory -Path (Split-Path -Parent $sample) | Out-Null
    Set-Content -LiteralPath $marker -Value enabled -Encoding ASCII
    $i = New-Object System.Diagnostics.ProcessStartInfo
    $i.FileName = $bridge
    $i.Arguments = '--managed-fixture full "' + $sample + '"'
    $i.UseShellExecute = $false
    $i.CreateNoWindow = $true
    $i.RedirectStandardInput = $true
    $p = [Diagnostics.Process]::Start($i)
    $end = [DateTime]::UtcNow.AddSeconds(5)
    while (!(Test-Path -LiteralPath $sample) -and [DateTime]::UtcNow -lt $end -and !$p.HasExited) { Start-Sleep -Milliseconds 40 }
    if (!(Test-Path -LiteralPath $sample) -or !(Test-Path -LiteralPath $catalog)) {
        throw 'Managed fixture did not produce both snapshot files'
    }
    $env:VALKYRIE_SENSOR_SESSION = $sample
    Preview-Line $true
    $p.StandardInput.Close()
    if (!$p.WaitForExit(3000) -or $p.ExitCode -ne 0 -or (Test-Path -LiteralPath $sample) -or
        (Test-Path -LiteralPath $catalog)) {
        throw 'Owned helper did not close normally through parent stdin EOF'
    }
    Preview-Line $false
    & $bridge --contract-fixture full $sample
    $data = Get-Content -Raw -Encoding UTF8 -LiteralPath $sample | ConvertFrom-Json
    $data.timestamp_ms = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() - 10000
    [IO.File]::WriteAllText($sample, ($data | ConvertTo-Json -Compress), [Text.UTF8Encoding]::new($false))
    Preview-Line $false
    Set-Content -LiteralPath $sample -Value '{"cpu_temp":99}' -Encoding ASCII
    Preview-Line $false
    Remove-Item -LiteralPath $marker
    & $bridge --contract-fixture full $sample
    Preview-Line $false
    Write-Host 'PASS real helper fixture / fresh 19 keys / stale, malformed and stopped read N/A / stdin EOF reaps and clears both files'

    # Actual portable renderer: matching companion changes a real dynamic binding, while
    # a different cycle must render the *same* fallback image as no companion.
    $utf8 = [Text.UTF8Encoding]::new($false)
    $catalogTemplate = Join-Path $work 'catalog-fixture.json'
    & $bridge --contract-catalog-fixture $catalogTemplate
    if ($LASTEXITCODE -ne 0) { throw 'Unable to construct expanded fixture' }
    $expanded = Get-Content -Raw -Encoding UTF8 -LiteralPath $catalogTemplate | ConvertFrom-Json
    $vcore = $expanded.sensors | Where-Object { $_.name -eq 'Vcore' }
    $layout = Join-Path $work 'dynamic.jsonc'
    $binding = 'lhm.' + $vcore.id
    $text = '{"version":1,"nodes":[{"id":"voltage","type":"text","text":"","data":"' + $binding +
        '","fallback":"N/A","x":180,"y":200,"size":26,"color":"#FFFFFF","precision":3}]}'
    [IO.File]::WriteAllText($layout, $text, $utf8)
    Set-Content -LiteralPath $marker -Value enabled -Encoding ASCII
    function Render-Dynamic([int]$delta, [bool]$withCatalog) {
        & $bridge --contract-fixture full $sample
        if ($LASTEXITCODE -ne 0) { throw 'Could not write current compact fixture' }
        $compact = Get-Content -Raw -Encoding UTF8 -LiteralPath $sample | ConvertFrom-Json
        if ($withCatalog) {
            $expanded.timestamp_ms = $compact.timestamp_ms + $delta
            [IO.File]::WriteAllText($catalog, ($expanded | ConvertTo-Json -Depth 8 -Compress), $utf8)
        }
        $ErrorActionPreference = 'Continue'
        $report = @(& $cli preview --config $layout 2>&1 | ForEach-Object { $_.ToString() })
        if ($LASTEXITCODE -ne 0 -or !($report -match 'state: online=true') -or
            !($report -match [Regex]::Escape("HUD config active: $layout"))) {
            throw ('The actual renderer failed to read the fixture: ' + ($report -join ' '))
        }
        (Get-FileHash -LiteralPath (Join-Path $unpacked 'data\hud-preview.png')).Hash
    }
    $without = Render-Dynamic 0 $false
    $differentCycle = Render-Dynamic -50 $true
    $matching = Render-Dynamic 0 $true
    if ($without -cne $differentCycle -or $without -ceq $matching) {
        throw "Actual preview did not distinguish current, unmatched and absent catalogue: $matching vs $differentCycle/$without"
    }
    Write-Host 'PASS real portable preview: matching bound voltage changes pixels; absent or wrong cycle draws N/A'
} finally {
    if ($p -and !$p.HasExited) { $p.Kill(); $p.WaitForExit() }
    if ($p) { $p.Dispose() }
    foreach ($k in $envNames) { [Environment]::SetEnvironmentVariable($k,$previous[$k],'Process') }
}
Write-Host "Evidence: $work"
