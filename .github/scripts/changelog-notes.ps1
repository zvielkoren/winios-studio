# Build the GitHub Release notes for one version from CHANGELOG.md.
#   ./.github/scripts/changelog-notes.ps1 -Version 1.0.3 -Repo owner/name -Previous v1.0.2 -Out notes.md
#
# Layout (short, human, like a release letter):
#   <the version's CHANGELOG section: summary paragraph + Added/Changed/Fixed>
#   Downloads (installer, MSI, CLI, checksums) + how to update an existing install
#   Full changelog link (when -Previous is given)
#   Regards, The WinIOS Studio developers
# Writes an empty file (and a warning) when the version has no section.
param(
    [Parameter(Mandatory = $true)][string]$Version,
    [string]$Path = 'CHANGELOG.md',
    [string]$Out = 'release-notes.md',
    [string]$Repo = 'zvielkoren/winios-studio',
    [string]$Previous = ''
)

$Version = $Version.TrimStart('v')
$tag = "v$Version"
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
    if (-not $inside) { continue }
    # GitHub release pages turn every newline into a line break, so join the
    # CHANGELOG's soft-wrapped lines back onto their paragraph / list item.
    $trimmed = $line.Trim()
    $startsBlock = $trimmed -eq '' -or $trimmed -match '^(#|[-*] |\d+\. )'
    $prevIdx = $section.Count - 1
    if (-not $startsBlock -and $prevIdx -ge 0 -and $section[$prevIdx].Trim() -ne '') {
        $section[$prevIdx] = $section[$prevIdx].TrimEnd() + ' ' + $trimmed
    } else {
        $section.Add($line)
    }
}
$text = ($section -join "`n").Trim()
if (-not $text) {
    Write-Warning "No CHANGELOG.md section for $Version"
    Set-Content -Path $Out -Value '' -Encoding utf8NoBOM -NoNewline
    return
}

$dl = "https://github.com/$Repo/releases/download/$tag"
$setup = "WinIOS.Studio_${Version}_x64-setup.exe"
$msi = "WinIOS.Studio_${Version}_x64_en-US.msi"
$cli = "winios-cli-$Version-x86_64-pc-windows-msvc.zip"

$notes = @(
    $text
    ''
    '### Downloads'
    ''
    "- **Windows installer (recommended):** [$setup]($dl/$setup)"
    "- **MSI** for managed installs: [$msi]($dl/$msi)"
    "- **CLI only:** [$cli]($dl/$cli)"
    "- **Checksums:** [SHA256SUMS.txt]($dl/SHA256SUMS.txt)"
    ''
    'Already have WinIOS Studio? It offers this update itself (look for the badge in the title bar), or run `winios update`.'
)
if ($Previous -and $Previous -ne $tag) {
    $notes += @('', "**Full changelog**: https://github.com/$Repo/compare/$Previous...$tag")
}
$notes += @('', 'Regards,', 'The WinIOS Studio developers')

$body = $notes -join "`n"
Set-Content -Path $Out -Value $body -Encoding utf8NoBOM -NoNewline
Write-Output "Wrote $($body.Length) characters of notes for $Version to $Out"
