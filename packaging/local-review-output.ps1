# Private build outputs only. This is not the release mechanism.
function Resolve-LocalReviewOutput([string]$Repo, [string]$Destination) {
    $target = [IO.Path]::GetFullPath((Join-Path $Repo 'target')).TrimEnd('\')
    if (!$Destination) {
        $Destination = Join-Path $target ('portable-review-' + [guid]::NewGuid().ToString('N').Substring(0,8))
    }
    if (![IO.Path]::IsPathRooted($Destination)) { $Destination = Join-Path $Repo $Destination }
    $absolute = [IO.Path]::GetFullPath($Destination).TrimEnd('\')
    if (!$absolute.StartsWith($target + '\', [StringComparison]::OrdinalIgnoreCase)) {
        throw 'Portable output is local review only. Choose a new directory below repository target; dist or release directories are blocked.'
    }
    $component = $absolute
    while ($component.Length -ge $target.Length) {
        if ((Test-Path -LiteralPath $component) -and
            ((Get-Item -LiteralPath $component -Force).Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            throw "Local review output cannot traverse a reparse point: $component"
        }
        $component = Split-Path -Parent $component
    }
    return $absolute
}
