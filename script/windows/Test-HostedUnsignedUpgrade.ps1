[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateSet('x64', 'arm64')][string]$Architecture,
    [Parameter(Mandatory)][string]$PackageDirectory,
    [Parameter(Mandatory)][string]$ReleaseExecutable
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if (!$IsWindows -or $env:GITHUB_ACTIONS -cne 'true' -or $env:RUNNER_ENVIRONMENT -cne 'github-hosted' -or
    [Runtime.InteropServices.RuntimeInformation]::OSArchitecture -ine $Architecture -or
    [Runtime.InteropServices.RuntimeInformation]::ProcessArchitecture -ine $Architecture) {
    throw 'The unsigned installer upgrade requires a matching native GitHub-hosted Windows runner.'
}
Import-Module (Join-Path $PSScriptRoot 'Payload.psm1')
. (Join-Path $PSScriptRoot 'InstalledUpgrade.ps1')

function Get-HostedUpgradeProfileRoot {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    try {
        $sid = $identity.User.Value
        $principal = [Security.Principal.WindowsPrincipal]::new($identity)
        if ($sid -notmatch '^S-1-5-21-(?:[0-9]+-){3}[0-9]+$' -or
            !$identity.Name.StartsWith("$([Environment]::MachineName)\", [StringComparison]::OrdinalIgnoreCase) -or
            !$principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
            throw 'Hosted installer QA requires the runner local administrator profile.'
        }
    }
    finally { $identity.Dispose() }
    $profile = @(Get-CimInstance Win32_UserProfile -Filter "SID='$sid'")
    $localData = [Environment]::GetFolderPath([Environment+SpecialFolder]::LocalApplicationData)
    if ($profile.Count -ne 1 -or $profile[0].Special -or !$profile[0].Loaded -or
        !$localData -or $localData -ine (Join-Path $profile[0].LocalPath 'AppData/Local')) {
        throw 'The Local AppData known folder is outside the loaded hosted profile.'
    }
    Assert-FreelyFixturePath $localData
    Join-Path $localData 'Freely'
}

function Get-HostedUnsignedPackage {
    param([string]$Directory, [string]$Version, [string]$ExpectedExeHash)

    $name = "Freely-$Version-windows-$Architecture"
    $msi = Join-Path $Directory "$name.msi"
    $hash = Get-FreelyFixtureHash $msi
    $checksumPath = "$msi.sha256"
    $inventoryPath = Join-Path $Directory "$name-components.json"
    Assert-FreelyFixturePath $checksumPath
    $inventoryHash = Get-FreelyFixtureHash $inventoryPath
    $inventory = Get-Content -LiteralPath $inventoryPath -Raw | ConvertFrom-Json -AsHashtable
    $payloadExe = @($inventory.files | Where-Object { $_.path -ceq 'freely-desktop.exe' })
    if ((Get-Content -LiteralPath $checksumPath -Raw).Trim() -cne "$hash  $name.msi" -or
        $inventory.schemaVersion -ne 1 -or $inventory.package -cne "$name.msi" -or
        $inventory.architecture -ine $Architecture -or $inventory.Contains('authenticode') -or
        (Get-AuthenticodeSignature -LiteralPath $msi).Status -ne 'NotSigned' -or
        $payloadExe.Count -ne 1 -or $payloadExe[0].sha256 -cne $ExpectedExeHash) {
        throw "The unsigned MSI, checksum and component inventory are inconsistent for $name."
    }
    @{
        path = $msi; sha256 = $hash; executableSha256 = $ExpectedExeHash
        componentsSha256 = $inventoryHash; components = $inventory.files
    }
}

function Invoke-HostedUpgradeMsi {
    param([ValidateSet('/i', '/x')][string]$Operation, [string]$Target, [string]$Log)

    $start = [Diagnostics.ProcessStartInfo]::new((Join-Path ([Environment]::SystemDirectory) 'msiexec.exe'))
    $start.UseShellExecute = $false
    foreach ($argument in @($Operation, $Target, '/qn', '/norestart', '/L*V', $Log)) {
        $start.ArgumentList.Add($argument)
    }
    $process = [Diagnostics.Process]::Start($start)
    try {
        if (!$process.WaitForExit(90000)) {
            if (!$process.HasExited) { $process.Kill(); [void]$process.WaitForExit(2000) }
            throw "Hosted msiexec $Operation timed out. See $Log."
        }
        if ($process.ExitCode -ne 0) {
            throw "Hosted msiexec $Operation exited with $($process.ExitCode). See $Log."
        }
    }
    finally { $process.Dispose() }
}

function Assert-HostedInstalledPayload {
    param([string]$Directory, $Package)

    Assert-FreelyFixturePath $Directory
    Assert-FreelyPayload -Directory $Directory -Architecture $Architecture
    $actual = @(Get-FreelyPayloadInventory -Directory $Directory)
    if (Compare-Object -ReferenceObject $Package.components -DifferenceObject $actual -Property path, sha256 -CaseSensitive) {
        throw 'The installed Freely payload differs from the exact tested package inventory.'
    }
}

function Assert-HostedUpgradeFresh {
    param([string]$Installed, [string]$ProfileRoot)

    if ((Get-Item -LiteralPath $Installed, $ProfileRoot -Force -ErrorAction SilentlyContinue) -or
        (Get-Process -Name freely-desktop -ErrorAction SilentlyContinue)) {
        throw 'Hosted upgrade QA requires an initially empty Freely installation and profile.'
    }
    Assert-FreelyUpgradeRegistration
}

$repository = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../..'))
$gitRevision = git -C $repository rev-parse HEAD
if ($LASTEXITCODE -ne 0 -or $gitRevision -cne $env:GITHUB_SHA -or $gitRevision -cnotmatch '^[0-9a-f]{40}$') {
    throw 'The checkout does not match the runner source revision.'
}
$gitTree = git -C $repository rev-parse 'HEAD^{tree}'
if ($LASTEXITCODE -ne 0 -or $gitTree -cnotmatch '^[0-9a-f]{40}$') { throw 'The checkout tree is unavailable.' }
$installed = Join-Path ([Environment]::GetFolderPath([Environment+SpecialFolder]::ProgramFiles)) 'Freely'
$profileRoot = Get-HostedUpgradeProfileRoot
Assert-HostedUpgradeFresh $installed $profileRoot
Assert-FreelyFixturePath $env:RUNNER_TEMP
$evidence = (New-Item -ItemType Directory -Path (Join-Path $env:RUNNER_TEMP 'freely-hosted-unsigned-upgrade')).FullName
$scratch = $null
$ownedFiles = [Collections.Generic.List[object]]::new()
$ownedDirectories = [Collections.Generic.List[string]]::new()
$ownedProducts = @()
$failure = $null
$receipt = [ordered]@{
    schemaVersion = 1; scope = 'unsignedHostedMsiUpgrade'; status = 'failed'; stage = 'prepare'
    previousPayload = 'syntheticNativeExecutable'; applicationStarted = $false
    architecture = $Architecture; gitRevision = $gitRevision; gitTree = $gitTree
}
try {
    $os = Get-CimInstance Win32_OperatingSystem
    $receipt.os = $os.Caption
    $receipt.osVersion = $os.Version
    $receipt.osProductType = $os.ProductType
    $receipt.wixAuthoringSha256 = Get-FreelyFixtureHash (Join-Path $PSScriptRoot 'Freely.wxs')
    $receipt.packagerSha256 = Get-FreelyFixtureHash (Join-Path $PSScriptRoot 'Package.ps1')
    $candidateDirectory = (Resolve-Path -LiteralPath $PackageDirectory).Path
    $candidate = Get-HostedUnsignedPackage $candidateDirectory '1.0.0' (Get-FreelyFixtureHash $ReleaseExecutable)
    $scratch = (New-Item -ItemType Directory -Path (Join-Path $evidence 'previous-build')).FullName
    $priorRelease = (New-Item -ItemType Directory -Path (Join-Path $scratch 'release')).FullName
    $priorOutput = Join-Path $scratch 'package'
    $priorSource = Join-Path $priorRelease 'fixture.c'
    $priorExe = Join-Path $priorRelease 'freely-desktop.exe'
    [IO.File]::WriteAllText($priorSource, 'int main(void) { return 84; }', [Text.Encoding]::ASCII)
    Push-Location -LiteralPath $priorRelease
    try {
        & cl.exe /nologo /W4 /WX /O1 /MT /Fe:freely-desktop.exe fixture.c
        if ($LASTEXITCODE -ne 0) { throw "The native prior fixture build exited $LASTEXITCODE." }
    }
    finally { Pop-Location }
    $priorExeHash = Get-FreelyFixtureHash $priorExe
    if ($priorExeHash -ceq $candidate.executableSha256) { throw 'The previous fixture must be byte-distinct.' }
    & (Join-Path $PSScriptRoot 'Package.ps1') -Architecture $Architecture -Version '0.9.0' `
        -ReleaseDirectory $priorRelease -OutputDirectory $priorOutput
    $previous = Get-HostedUnsignedPackage $priorOutput '0.9.0' $priorExeHash

    $installer = New-Object -ComObject WindowsInstaller.Installer
    try {
        $before = Get-FreelyMsiIdentity $installer $previous.path $Architecture
        $after = Get-FreelyMsiIdentity $installer $candidate.path $Architecture
    }
    finally { [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($installer) }
    if ($before.version -cne '0.9.0' -or $after.version -cne '1.0.0' -or $before.productCode -eq $after.productCode) {
        throw 'The prior and candidate MSIs must have the expected versions and distinct ProductCodes.'
    }
    $receipt.previous = @{ identity = $before; sha256 = $previous.sha256
        executableSha256 = $previous.executableSha256; componentsSha256 = $previous.componentsSha256 }
    $receipt.candidate = @{ identity = $after; sha256 = $candidate.sha256
        executableSha256 = $candidate.executableSha256; componentsSha256 = $candidate.componentsSha256 }
    Assert-HostedUpgradeFresh $installed $profileRoot
    $ownedProducts = @($after.productCode, $before.productCode)

    $receipt.stage = 'installPrior'
    if ((Get-FreelyFixtureHash $previous.path) -cne $previous.sha256) {
        throw 'The prior MSI bytes changed after validation.'
    }
    Invoke-HostedUpgradeMsi /i $previous.path (Join-Path $evidence 'install-prior.log')
    Assert-FreelyUpgradeRegistration $before.productCode
    Assert-HostedInstalledPayload $installed $previous
    if ((Get-HostedUpgradeProfileRoot) -ine $profileRoot -or
        (Get-Item -LiteralPath $profileRoot -Force -ErrorAction SilentlyContinue)) {
        throw 'The hosted profile changed before seeding the prior test files.'
    }
    $receipt.stage = 'seedProfile'
    $desktop = Join-Path $profileRoot 'Desktop'
    foreach ($path in @($profileRoot, $desktop)) {
        $directory = New-Item -ItemType Directory -Path $path
        $ownedDirectories.Add($directory.FullName)
    }
    $settingsFixture = Join-Path $repository 'crates/freely-storage/tests/fixtures/windows-upgrade-v1.json'
    $settingsText = [IO.File]::ReadAllText($settingsFixture, [Text.Encoding]::UTF8).Replace("`r`n", "`n")
    $files = @(
        @{ path = (Join-Path $desktop 'settings.json'); text = $settingsText },
        @{ path = (Join-Path $desktop 'freely-upgrade-synthetic-transcript.md'); text = "# Synthetic transcript`nQA-only fixture.`n" },
        @{ path = (Join-Path $profileRoot 'preferences.json'); text = '{"qaFixture":"keep the legacy preferences"}' }
    )
    foreach ($file in $files) {
        $ownedFiles.Add(@{ path = $file.path; sha256 = (New-FreelyFixtureFile $file.path $file.text) })
    }
    $fixtures = @{
        settingsPath = $ownedFiles[0].path; settingsHash = $ownedFiles[0].sha256
        exportPath = $ownedFiles[1].path; exportHash = $ownedFiles[1].sha256
        legacyPath = $ownedFiles[2].path; legacyHash = $ownedFiles[2].sha256
    }
    $receipt.profile = @{ settingsSha256 = $fixtures.settingsHash
        syntheticTranscriptSha256 = $fixtures.exportHash; legacyFixtureSha256 = $fixtures.legacyHash }

    $receipt.stage = 'majorUpgrade'
    if ((Get-FreelyFixtureHash $candidate.path) -cne $candidate.sha256) {
        throw 'The candidate MSI bytes changed after validation.'
    }
    Invoke-HostedUpgradeMsi /i $candidate.path (Join-Path $evidence 'major-upgrade.log')
    Assert-FreelyUpgradeRegistration $after.productCode
    Assert-HostedInstalledPayload $installed $candidate
    Assert-FreelyUpgradeFixtures $fixtures
    $receipt.retainedAfterUpgrade = $true

    $receipt.stage = 'uninstall'
    Invoke-HostedUpgradeMsi /x $after.productCode (Join-Path $evidence 'uninstall-candidate.log')
    Assert-FreelyUpgradeRegistration
    if (Test-Path -LiteralPath $installed) { throw 'Uninstall left the installed Freely path.' }
    Assert-FreelyUpgradeFixtures $fixtures
    $receipt.retainedAfterUninstall = $true
}
catch { $failure = $_ }
finally {
    try {
        $registered = @(Get-FreelyUpgradeRegistrations)
        foreach ($code in $ownedProducts) {
            if ($registered -contains $code) {
                Invoke-HostedUpgradeMsi /x $code (Join-Path $evidence "cleanup-$code.log")
            }
        }
        Assert-FreelyUpgradeRegistration
        if (Test-Path -LiteralPath $installed) { throw 'Hosted installer cleanup left the Freely installation path.' }
    }
    catch {
        if (!$failure) { $failure = $_ }
        Write-Warning "Hosted installer cleanup failed. $($_.Exception.Message)"
    }
    try {
        if ((Get-HostedUpgradeProfileRoot) -ine $profileRoot) { throw 'The hosted fixture profile changed.' }
        foreach ($file in $ownedFiles) {
            if ((Get-FreelyFixtureHash $file.path) -cne $file.sha256) { throw 'A fixture changed before cleanup.' }
            [IO.File]::Delete($file.path)
        }
        $ownedDirectories.Reverse()
        foreach ($path in $ownedDirectories) {
            Assert-FreelyFixturePath $path
            [IO.Directory]::Delete($path, $false)
        }
        if ($scratch) { Remove-Item -LiteralPath $scratch -Recurse -Force }
        if (Get-Item -LiteralPath $profileRoot -Force -ErrorAction SilentlyContinue) {
            throw 'The hosted fixture did not restore the empty Freely profile.'
        }
    }
    catch {
        if (!$failure) { $failure = $_ }
        Write-Warning "Hosted profile fixture cleanup failed. $($_.Exception.Message)"
    }
    if (!$failure) {
        $receipt.stage = 'finished'
        $receipt.status = 'passed'
        $receipt.emptyInstallationAndProfileRestored = $true
    }
    else { $receipt.errorType = $failure.Exception.GetBaseException().GetType().Name }
    $receipt | ConvertTo-Json -Depth 6 | Set-Content -Encoding utf8 (Join-Path $evidence 'upgrade.json')
}
if ($failure) { throw $failure }
