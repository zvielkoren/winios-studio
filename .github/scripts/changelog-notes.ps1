# Extract the CHANGELOG.md section for one version into a notes file.
#   ./.github/scripts/changelog-notes.ps1 -Version 1.0.3 -Out notes.md
# Writes an empty file (and a warning) when the version has no section.
param(
    [Parameter(Mandatory = $true)][string]$Version,
    [string]$Path = 'CHANGELOG.md',
    [string]$Out = 'release-notes.md'
)

$Version = $Version.TrimStart('v')
$lines = if (Test-Path $Path) { Get-Content $Path -Encoding utf8 } else { @() }
$heading = '^## \[' + [regex]::Escape($Version) + '\]'
$section = New-Object System.Collections.Generic.List[string]
$inside = $false
foreach ($line in $lines) {
    if ($line -match '^## \[') {
        if ($inside) { break }
        $inside = $line -match $heading
        continue
    }
    if ($inside) { $section.Add($line) }
}
$text = ($section -join "`n").Trim()
if (-not $text) { Write-Warning "No CHANGELOG.md section for $Version" }
Set-Content -Path $Out -Value $text -Encoding utf8NoBOM -NoNewline
Write-Output "Wrote $($text.Length) characters of notes for $Version to $Out"
