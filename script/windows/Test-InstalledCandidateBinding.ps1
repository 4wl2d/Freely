Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$installed = Join-Path $PSScriptRoot 'Test-Installed.ps1'
$name = 'Freely-1.0.0-windows-x64'
$fixture = Join-Path ([IO.Path]::GetTempPath()) "freely-candidate-binding-$([guid]::NewGuid())"

function New-Candidate {
    param([string]$Directory, [string]$Payload)

    [void][IO.Directory]::CreateDirectory($Directory)
    $msi = Join-Path $Directory "$name.msi"
    [IO.File]::WriteAllText($msi, $Payload)
    $msiHash = (Get-FileHash -LiteralPath $msi -Algorithm SHA256).Hash.ToLowerInvariant()
    [IO.File]::WriteAllText("$msi.sha256", "$msiHash  $name.msi" + [Environment]::NewLine)
    $inventory = Join-Path $Directory "$name-components.json"
    [IO.File]::WriteAllText($inventory, (@{
        schemaVersion = 1
        architecture = 'x64'
        package = "$name.msi"
        files = @(@{ path = 'freely-desktop.exe'; sha256 = $msiHash })
    } | ConvertTo-Json -Depth 3))
    @{
        Directory = $Directory
        MsiHash = $msiHash
        Inventory = $inventory
        InventoryHash = (Get-FileHash -LiteralPath $inventory -Algorithm SHA256).Hash
    }
}

function Assert-PreflightError {
    param([hashtable]$Arguments, [string]$Expected, [string]$Script = $installed)

    try {
        & $Script @Arguments
    }
    catch {
        if ($_.Exception.Message -ceq $Expected) { return }
        throw
    }
    throw "Expected preflight error: $Expected"
}

try {
    $accepted = New-Candidate (Join-Path $fixture 'accepted') 'accepted candidate fixture'
    $alternate = New-Candidate (Join-Path $fixture 'alternate') 'alternate candidate fixture'
    $signer = '1' * 40
    $signed = @{
        Architecture = 'x64'
        PackageDirectory = $alternate.Directory
        ExpectedSigningCertificateThumbprint = $signer
    }
    $missingHashes = 'Signed install and upgrade checks require both candidate SHA-256 values from the trusted release record.'
    Assert-PreflightError $signed $missingHashes

    $signed.ExpectedMsiSha256 = $accepted.MsiHash
    Assert-PreflightError $signed $missingHashes
    $signed.ExpectedComponentInventorySha256 = $accepted.InventoryHash
    $wrongMsi = 'MSI SHA-256 does not match the signed candidate record.'
    Assert-PreflightError $signed $wrongMsi

    $upgrade = $signed.Clone()
    $upgrade.PreviousMsi = Join-Path $fixture 'unused-prior.msi'
    $upgrade.PreviousVersion = '0.9.0'
    $upgrade.PreviousMsiSha256 = '2' * 64
    $upgrade.PreviousExeSha256 = '3' * 64
    $upgrade.PreviousSigningCertificateThumbprint = $signer
    $upgrade.UpgradeQaComputerName = 'FreelyFixture'
    $upgrade.UpgradeQaAccountSid = 'S-1-5-21-11-22-33-1001'
    Assert-PreflightError $upgrade $wrongMsi

    $signed.ExpectedMsiSha256 = $alternate.MsiHash
    Assert-PreflightError $signed 'Component inventory SHA-256 does not match the signed candidate record.'

    # Stop at schema validation after verifying both digests, with no installer or signer.
    [IO.File]::WriteAllText($alternate.Inventory, '{"schemaVersion":2}')
    $signed.ExpectedComponentInventorySha256 = (Get-FileHash -LiteralPath $alternate.Inventory -Algorithm SHA256).Hash
    $wrongSchema = 'Component inventory does not apply to this MSI'
    Assert-PreflightError $signed $wrongSchema
    Assert-PreflightError @{ Architecture = 'x64'; PackageDirectory = $alternate.Directory } $wrongSchema
    $soakScript = Join-Path $PSScriptRoot 'Test-InstalledSpeechSoak.ps1'
    $soak = @{
        Architecture = 'x64'
        PackageDirectory = $alternate.Directory
        ExpectedSourceTree = '1' * 40
        ExpectedProvenanceSha256 = '2' * 64
        ExpectedSigningCertificateThumbprint = $signer
        CorpusDirectory = $fixture
        ModelRoot = $fixture
        EvidenceDirectory = $fixture
        HostedAmiFixture = $true
    }
    $wrongLane = 'The public AMI fixture requires the unsigned hosted component lane.'
    Assert-PreflightError $soak $wrongLane $soakScript
    $soak.HostedComponent = $true
    Assert-PreflightError $soak $wrongLane $soakScript
    Write-Host 'All installed candidate binding checks passed.'
}
finally {
    Remove-Item -LiteralPath $fixture -Recurse -Force
}
