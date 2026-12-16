Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSScriptRoot 'PackageEvidence.psm1')
Import-Module (Join-Path $PSScriptRoot 'BuildTools.psm1')
Import-Module (Join-Path $PSScriptRoot 'InstalledSmoke.psm1')

$installed = Join-Path $PSScriptRoot 'Test-Installed.ps1'
$fixture = Join-Path ([IO.Path]::GetTempPath()) "freely-candidate-binding-$([guid]::NewGuid())"

function New-Candidate {
    param([string]$Directory, [string]$Payload, [string]$Architecture = 'x64')

    $name = "Freely-1.1.1-windows-$Architecture"
    [void][IO.Directory]::CreateDirectory($Directory)
    $msi = Join-Path $Directory "$name.msi"
    [IO.File]::WriteAllText($msi, $Payload)
    $msiHash = (Get-FileHash -LiteralPath $msi -Algorithm SHA256).Hash.ToLowerInvariant()
    [IO.File]::WriteAllText("$msi.sha256", "$msiHash  $name.msi`n")
    $inventory = Join-Path $Directory "$name-components.json"
    [IO.File]::WriteAllText($inventory, (@{
        schemaVersion = 1
        architecture = $Architecture
        package = "$name.msi"
        files = @(@{ path = 'freely-desktop.exe'; sha256 = $msiHash })
    } | ConvertTo-Json -Depth 3))
    @{
        Directory = $Directory
        Architecture = $Architecture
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

function Test-NativeBuildInputs {
    param([string]$Directory)

    $x64 = (New-Item -ItemType Directory -Path (Join-Path $Directory 'x64') -Force).FullName
    $arm = (New-Item -ItemType Directory -Path (Join-Path $Directory 'arm64') -Force).FullName
    Assert-PreflightError @{ SdkBin = $Directory; Architecture = 'arm64' } `
        "The pinned Windows SDK is missing fxc.exe for GPUI shaders in $Directory." 'Get-FreelyShaderCompiler'
    if (Get-FreelyShaderCompiler $Directory 'x64' -Optional) { throw 'Expected debug setup without FXC.' }
    $compiler = (New-Item -ItemType File -Path (Join-Path $x64 'fxc.exe')).FullName
    foreach ($arch in 'x64', 'arm64') {
        if ((Get-FreelyShaderCompiler $Directory $arch) -cne $compiler) { throw 'Expected x64 FXC fallback.' }
    }
    $native = (New-Item -ItemType File -Path (Join-Path $arm 'fxc.exe')).FullName
    if ((Get-FreelyShaderCompiler $Directory 'arm64') -cne $native) { throw 'Expected native ARM64 FXC.' }

    $shader = Join-Path $arm 'shaders_bytes.rs'
    [IO.File]::WriteAllText($shader, 'fixture')
    [IO.File]::WriteAllText((Join-Path $x64 'shaders_bytes.rs'), '')
    $events = @(
        @{ reason = 'compiler-message'; message = @{ rendered = 'compiler diagnostic fixture' } }
        @{ reason = 'build-script-executed'; package_id = 'registry#gpui@0.2.2'; out_dir = $x64 }
        @{ reason = 'build-script-executed'; package_id = 'registry#gpui@0.2.2'; out_dir = $arm }
        @{ reason = 'build-script-executed'; package_id = 'registry#whisper-rs-sys@0.15.0'; out_dir = $arm }
        @{ reason = 'compiler-artifact'; target = @{ name = 'other'; kind = @('bin') }; executable = 'other.exe' }
        @{ reason = 'compiler-artifact'; target = @{ name = 'freely-desktop'; kind = @('bin') }; executable = 'app.exe' }
    )
    $messages = @($events | ForEach-Object { $_ | ConvertTo-Json -Compress -Depth 4 } | Read-FreelyBuildMessages 6>&1)
    if ($messages.Count -ne 2 -or [string]$messages[0] -cne 'compiler diagnostic fixture') {
        throw 'The release build must preserve the Cargo compiler diagnostic.'
    }
    $outputs = $messages[1]
    if ($outputs.Shaders.Count -ne 1 -or $outputs.Shaders[0] -cne $shader -or
        $outputs.Whisper.Count -ne 1 -or $outputs.Whisper[0] -cne $arm -or
        $outputs.Executables.Count -ne 1 -or $outputs.Executables[0] -cne 'app.exe') {
        throw 'Cargo artifact selection included unrelated or empty generated outputs.'
    }
}

function Test-RenderEvidence {
    param([string]$Directory)

    $report = Join-Path $Directory 'render.json'
    $sample = @{
        schemaVersion = 1; architecture = 'arm64'; rendered = $true; repainted = $true
        onnxRuntimeLoaded = $true; firstFrameReadback = 'composedDesktop'; repaintReadback = 'windowReadback'
    }
    [IO.File]::WriteAllText($report, ($sample | ConvertTo-Json))
    Assert-FreelyRenderReport -Report $report -Architecture arm64
    $invalid = @{ schemaVersion = $true; architecture = 'x64'; repainted = $false; onnxRuntimeLoaded = $false
        firstFrameReadback = 'unknown'; repaintReadback = @() }
    foreach ($entry in $invalid.GetEnumerator()) {
        $broken = $sample.Clone()
        $broken[$entry.Key] = $entry.Value
        [IO.File]::WriteAllText($report, ($broken | ConvertTo-Json))
        Assert-PreflightError @{ Report = $report; Architecture = 'arm64' } `
            "Installed Freely did not verify native rendering and ONNX Runtime. See $report." 'Assert-FreelyRenderReport'
    }
}

function Write-FixtureProvenance {
    param($Path, $Record)

    [IO.File]::WriteAllText($Path, ($Record | ConvertTo-Json -Depth 4))
    (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

function Test-ReceiptAndProvenance {
    param($Fixture)

    $name = "Freely-1.1.1-windows-$($Fixture.Architecture)"
    $files = @{ Directory = $Fixture.Directory; Architecture = $Fixture.Architecture.ToUpperInvariant() }
    $candidate = Read-FreelyPackage @files -ExpectedMsiSha256 $Fixture.MsiHash `
        -ExpectedComponentInventorySha256 $Fixture.InventoryHash
    if ($candidate.sha256 -cne $Fixture.MsiHash -or $candidate.componentsSha256 -ine $Fixture.InventoryHash -or
        $candidate.executableSha256 -cne $Fixture.MsiHash -or $candidate.hasAuthenticode) {
        throw 'The unsigned fixture did not preserve the pinned component hashes.'
    }
    $receipt = "$($candidate.path).sha256"
    [IO.File]::WriteAllText($receipt, "$($candidate.sha256)  wrong.msi`n")
    Assert-PreflightError $files "MSI SHA-256 did not match $receipt" 'Read-FreelyPackage'

    # A hosted replay only has the provenance, MSI and inventory. Its external digest
    # must independently bind these three files and the intended native architecture.
    Remove-Item -LiteralPath $receipt
    $record = @{
        sourceTree = '1' * 40
        sourceRevision = '2' * 40
        target = if ($Fixture.Architecture -eq 'arm64') { 'aarch64-pc-windows-msvc' } else { 'x86_64-pc-windows-msvc' }
        installer = @{ filename = "$name.msi"; sha256 = $candidate.sha256 }
        inventory = @{ filename = "$name-components.json"; sha256 = $candidate.componentsSha256 }
    }
    $path = Join-Path $Fixture.Directory "$name-provenance.json"
    $files.ExpectedSourceTree = $record.sourceTree
    $files.ExpectedProvenanceSha256 = Write-FixtureProvenance $path $record
    $pinned = Read-FreelyPackage @files
    if ($pinned.provenance.sourceRevision -cne $record.sourceRevision -or $pinned.sha256 -cne $candidate.sha256) {
        throw 'The provenance did not identify the original candidate.'
    }
    $wrongSource = 'Package provenance did not bind the requested source tree and native Windows target.'
    $record.installer.sha256 = @()
    $files.ExpectedProvenanceSha256 = Write-FixtureProvenance $path $record
    Assert-PreflightError $files $wrongSource 'Read-FreelyPackage'
    $record.installer.sha256 = $candidate.sha256
    $record.sourceTree = $true
    $files.ExpectedProvenanceSha256 = Write-FixtureProvenance $path $record
    Assert-PreflightError $files $wrongSource 'Read-FreelyPackage'
    $record.sourceTree = $files.ExpectedSourceTree
    $record.target = if ($Fixture.Architecture -eq 'arm64') { 'x86_64-pc-windows-msvc' } else { 'aarch64-pc-windows-msvc' }
    $changedHash = Write-FixtureProvenance $path $record
    Assert-PreflightError $files 'Package provenance SHA-256 did not match the independently supplied digest.' 'Read-FreelyPackage'
    $files.ExpectedProvenanceSha256 = $changedHash
    Assert-PreflightError $files $wrongSource 'Read-FreelyPackage'
}

try {
    Test-NativeBuildInputs (Join-Path $fixture 'sdk')
    Test-RenderEvidence $fixture
    $accepted = New-Candidate (Join-Path $fixture 'accepted') 'accepted candidate fixture'
    $alternate = New-Candidate (Join-Path $fixture 'alternate') 'alternate candidate fixture'
    foreach ($arch in 'x64', 'arm64') {
        Test-ReceiptAndProvenance (New-Candidate (Join-Path $fixture "package-$arch") 'package fixture' $arch)
    }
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
    $upgrade.PreviousVersion = '1.0.0'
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
    foreach ($schema in 'true', '1.0', '"1"') {
        [IO.File]::WriteAllText($alternate.Inventory, "{`"schemaVersion`":$schema}")
        Assert-PreflightError @{ Architecture = 'x64'; Directory = $alternate.Directory } $wrongSchema 'Read-FreelyPackage'
    }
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
