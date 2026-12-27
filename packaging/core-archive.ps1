# Exact file inventory and manifest verification for portable archives.
$CoreAssets = @(
    'assets/background.png',
    'assets/templates/default.jsonc',
    'assets/templates/tide.jsonc',
    'assets/templates/linen.jsonc',
    'assets/templates/orbit.jsonc',
    'assets/templates/grid.jsonc',
    'assets/templates/aurora.jsonc',
    'assets/templates/gauges.jsonc',
    'assets/fonts/open/JetBrainsMono-AUTHORS.txt',
    'assets/fonts/open/JetBrainsMono-Bold.ttf',
    'assets/fonts/open/JetBrainsMono-OFL.txt',
    'assets/fonts/open/SOURCES.md',
    'assets/fonts/open/SmileySans-OFL.txt',
    'assets/fonts/open/SmileySans-Oblique.ttf',
    'assets/fonts/open/SourceHanSans-OFL.txt',
    'assets/fonts/open/SourceHanSansSC-Bold.otf'
)
$CoreNativeNotices = @('HIDAPI-BSD.txt','WEBVIEW2-LOADER-LICENSE.txt','FONTDUE-NOTICES.txt')
$PortableProtocolNotices = @(
    'Fakinvisibility-b360gt-driver-94ae7f2a7101.txt',
    'hogancv-valkyrie-240-lcd-f6c6ec5d657e.txt',
    'itsmylife44-LcdFusion-866cd828b864.txt',
    'REFERENCES.json',
    'ZGMFX01A-MythCool-Lite-342f8a330a5e.txt'
)

function Get-ArchiveEntrySha256($Entry) {
    $stream = $Entry.Open()
    try { return (Get-FileHash -InputStream $stream -Algorithm SHA256).Hash }
    finally { $stream.Dispose() }
}

function Get-ZipEntryText($Entry) {
    $reader = [IO.StreamReader]::new($Entry.Open(), [Text.UTF8Encoding]::new($false,$true))
    try { return $reader.ReadToEnd() }
    finally { $reader.Dispose() }
}

function Assert-ExactArchive([string]$ZipPath, [string[]]$Expected) {
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = [IO.Compression.ZipFile]::OpenRead((Resolve-Path -LiteralPath $ZipPath).Path)
    try {
        $seen = @{}
        foreach ($entry in $zip.Entries) {
            $name = $entry.FullName.Replace('\','/')
            if ($name -cnotin $Expected -or $seen.ContainsKey($name)) {
                throw "Unexpected or duplicate product archive entry: $name"
            }
            $seen[$name] = $entry
        }
        $missing = @($Expected | Where-Object { !$seen.ContainsKey($_) })
        if ($missing.Count) { throw "Missing product archive entries: $($missing -join ', ')" }
        $payload = @{}
        foreach ($line in (Get-ZipEntryText $seen['MANIFEST.tsv']) -split '\r?\n') {
            if (!$line) { continue }
            $fields = $line -split '\t'
            if ($fields.Count -ne 3 -or $fields[2] -cnotmatch '^[A-F0-9]{64}$') { throw 'Invalid product manifest row' }
            $name = $fields[0].Replace('\','/')
            if ($name -ceq 'MANIFEST.tsv' -or $name -cnotin $Expected -or $payload.ContainsKey($name)) {
                throw "Unexpected or duplicate product manifest entry: $name"
            }
            if ([string]$seen[$name].Length -cne $fields[1] -or (Get-ArchiveEntrySha256 $seen[$name]) -cne $fields[2]) {
                throw "Product payload hash or size mismatch: $name"
            }
            $payload[$name] = $true
        }
        if ($payload.Count -ne $seen.Count - 1) { throw 'Product manifest is incomplete' }
    } finally { $zip.Dispose() }
}

function Assert-CoreArchive([string]$ZipPath) {
    # Used only to verify that the new sensor product cannot masquerade as Core.
    $expected = @('valkyrie-hud.exe','valkyrie-hud-editor.exe','README-portable.txt','MANIFEST.tsv','licenses/THIRD-PARTY.md') + $CoreAssets
    $expected += @($CoreNativeNotices | ForEach-Object { 'licenses/' + $_ })
    Assert-ExactArchive $ZipPath $expected
}

function Assert-SensorReviewArchive([string]$ZipPath, [string]$Repo) {
    $expected = @('valkyrie-hud.exe','valkyrie-hud-editor.exe','LICENSE','LICENSING-SCOPE.md','README-portable.txt',
        'MANIFEST.tsv','licenses/THIRD-PARTY.md','licenses/protocol/PROTOCOL-ORIGINS.md') + $CoreAssets
    $expected += @($CoreNativeNotices | ForEach-Object { 'licenses/' + $_ })
    $expected += @($PortableProtocolNotices | ForEach-Object { 'licenses/protocol/' + $_ })
    $bridge = @('BUILD-PROOF.json','valkyrie-sensor-bridge.exe','valkyrie-sensor-bridge.exe.config',
        'nuget-lock.json','DO-NOT-DISTRIBUTE.txt','LOCAL-REVIEW.md','PROVENANCE.md')
    $bridge += @(Get-ChildItem -LiteralPath (Join-Path $Repo 'sensor-bridge/notices') -File | ForEach-Object { 'notices/' + $_.Name })
    $lock = Get-Content -Raw -Encoding UTF8 -LiteralPath (Join-Path $Repo 'sensor-bridge/nuget-lock.json') | ConvertFrom-Json
    foreach ($item in $lock.packages | Where-Object { $_.role -in @('runtime','framework-provided') }) {
        if ($item.role -eq 'runtime') { $bridge += [IO.Path]::GetFileName($item.runtime_asset) }
        if ($item.PSObject.Properties['notice_entries']) {
            $bridge += @($item.notice_entries | ForEach-Object { 'notices/' + $item.id + '-' + [IO.Path]::GetFileName($_) })
        }
    }
    $expected += @($bridge | ForEach-Object { 'runtime/sensor-review/' + $_ })
    Assert-ExactArchive $ZipPath $expected
}
