Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Read-FreelyProvenance {
    param($Directory, $Name, $Architecture, $ExpectedSourceTree, $ExpectedProvenanceSha256)

    $bytes = [IO.File]::ReadAllBytes((Join-Path $Directory "$Name-provenance.json"))
    $hash = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($bytes)).ToLowerInvariant()
    if ($hash -cne $ExpectedProvenanceSha256) {
        throw 'Package provenance SHA-256 did not match the independently supplied digest.'
    }
    $target = if ($Architecture -eq 'arm64') { 'aarch64-pc-windows-msvc' } else { 'x86_64-pc-windows-msvc' }
    $record = [Text.Encoding]::UTF8.GetString($bytes).TrimStart([char]0xfeff) | ConvertFrom-Json -AsHashtable -NoEnumerate
    # PowerShell comparison operators filter arrays and coerce booleans. Check
    # JSON types before treating anything as an expected hash or target.
    if ($record -isnot [Collections.IDictionary] -or
        $record.sourceTree -isnot [string] -or $record.sourceTree -cne $ExpectedSourceTree -or
        $record.sourceRevision -isnot [string] -or $record.sourceRevision -cnotmatch '^[0-9a-f]{40}$' -or
        $record.target -isnot [string] -or $record.target -cne $target -or
        $record.installer.filename -isnot [string] -or $record.installer.filename -cne "$Name.msi" -or
        $record.inventory.filename -isnot [string] -or $record.inventory.filename -cne "$Name-components.json" -or
        $record.installer.sha256 -isnot [string] -or $record.installer.sha256 -cnotmatch '^[0-9a-f]{64}$' -or
        $record.inventory.sha256 -isnot [string] -or $record.inventory.sha256 -cnotmatch '^[0-9a-f]{64}$') {
        throw 'Package provenance did not bind the requested source tree and native Windows target.'
    }
    $record
}

# Read one candidate before installation or launch. Replay jobs retain read handles on
# their three inputs and use separately pinned provenance instead of a checksum sidecar.
# Callers still verify Authenticode and the installed files for their particular QA run.
function Read-FreelyPackage {
    [CmdletBinding(DefaultParameterSetName = 'Receipt')]
    param(
        [Parameter(Mandatory)][string]$Directory,
        [Parameter(Mandatory)][ValidateSet('x64', 'arm64')][string]$Architecture,
        [ValidatePattern('^\d+\.\d+\.\d+$')][string]$Version = '1.1.0',
        [Parameter(ParameterSetName = 'Receipt')][string]$ExpectedMsiSha256,
        [Parameter(ParameterSetName = 'Receipt')][string]$ExpectedComponentInventorySha256,
        [Parameter(Mandatory, ParameterSetName = 'Provenance')]
        [ValidatePattern('^[0-9a-f]{40}$')][string]$ExpectedSourceTree,
        [Parameter(Mandatory, ParameterSetName = 'Provenance')]
        [ValidatePattern('^[0-9a-f]{64}$')][string]$ExpectedProvenanceSha256
    )

    $Architecture = $Architecture.ToLowerInvariant()
    $name = "Freely-$Version-windows-$Architecture"
    $provenance = $null
    if ($PSCmdlet.ParameterSetName -eq 'Provenance') {
        $provenance = Read-FreelyProvenance $Directory $name $Architecture $ExpectedSourceTree $ExpectedProvenanceSha256
        $ExpectedMsiSha256 = $provenance.installer.sha256
        $ExpectedComponentInventorySha256 = $provenance.inventory.sha256
    }
    elseif ([bool]$ExpectedMsiSha256 -ne [bool]$ExpectedComponentInventorySha256) {
        throw 'Supply both the MSI and component inventory hashes.'
    }

    $msi = Join-Path $Directory "$name.msi"
    $msiHash = (Get-FileHash -LiteralPath $msi -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($ExpectedMsiSha256 -and $msiHash -ine $ExpectedMsiSha256) {
        throw 'MSI SHA-256 does not match the signed candidate record.'
    }
    if (!$provenance) {
        $receipt = [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes("$msi.sha256"))
        if ($receipt -cne "$msiHash  $name.msi`n") { throw "MSI SHA-256 did not match $msi.sha256" }
    }

    $bytes = [IO.File]::ReadAllBytes((Join-Path $Directory "$name-components.json"))
    $hash = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($bytes)).ToLowerInvariant()
    if ($ExpectedComponentInventorySha256 -and $hash -ine $ExpectedComponentInventorySha256) {
        throw 'Component inventory SHA-256 does not match the signed candidate record.'
    }
    $inventory = [Text.Encoding]::UTF8.GetString($bytes).TrimStart([char]0xfeff) | ConvertFrom-Json -AsHashtable -NoEnumerate
    if ($inventory -isnot [Collections.IDictionary]) { throw 'Expected a component inventory object.' }
    $schema = $inventory['schemaVersion']
    if (($schema -isnot [int] -and $schema -isnot [long]) -or $schema -ne 1 -or
        $inventory.architecture -isnot [string] -or $inventory.architecture -cne $Architecture -or
        $inventory.package -isnot [string] -or $inventory.package -cne "$name.msi" -or
        $inventory.files -isnot [array]) {
        throw 'Component inventory does not apply to this MSI'
    }
    $paths = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    $exeHash = $null
    foreach ($file in $inventory.files) {
        if ($file.path -isnot [string] -or !$file.path -or !$paths.Add($file.path) -or
            $file.sha256 -isnot [string] -or $file.sha256 -cnotmatch '^[0-9a-f]{64}$') {
            throw 'Each package component requires a unique file path and SHA-256.'
        }
        if ($file.path -ceq 'freely-desktop.exe') { $exeHash = $file.sha256 }
    }
    if (!$exeHash) { throw 'The component inventory must pin the installed executable hash.' }

    [PSCustomObject]@{
        path = $msi
        sha256 = $msiHash
        componentsSha256 = $hash
        components = $inventory.files
        executableSha256 = $exeHash
        hasAuthenticode = $inventory.Contains('authenticode')
        provenance = $provenance
    }
}

Export-ModuleMember -Function Read-FreelyPackage
