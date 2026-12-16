[CmdletBinding(DefaultParameterSetName = 'CleanInstall')]
param(
    [Parameter(Mandatory)][ValidateSet('x64', 'arm64')][string]$Architecture,
    [ValidatePattern('^\d+\.\d+\.\d+$')][string]$Version = '1.1.1',
    [string]$PackageDirectory,
    [ValidatePattern('^[0-9a-fA-F]{64}$')][string]$ExpectedMsiSha256,
    [ValidatePattern('^[0-9a-fA-F]{64}$')][string]$ExpectedComponentInventorySha256,
    [Parameter(ParameterSetName = 'CleanInstall')]
    [Parameter(Mandatory, ParameterSetName = 'Upgrade')]
    [ValidatePattern('^[0-9a-fA-F]{40}$')][string]$ExpectedSigningCertificateThumbprint,
    [switch]$VerifyHostedPanel,
    [ValidateSet('Startup', 'ManualHide')][string]$ResidentPanelCheck,
    [Parameter(ParameterSetName = 'CleanInstall')][switch]$CaptureHostedSetup,
    [Parameter(ParameterSetName = 'CleanInstall')][string]$HostedWelcomeProbe,
    [Parameter(ParameterSetName = 'CleanInstall')][switch]$VerifyHostedOwnedMeeting,
    [Parameter(ParameterSetName = 'CleanInstall')][string]$HostedLiveTextSizeProbe,
    [Parameter(ParameterSetName = 'CleanInstall')][scriptblock]$HostedCheckpoint,
    [Parameter(Mandatory, ParameterSetName = 'Upgrade')][string]$PreviousMsi,
    [Parameter(Mandatory, ParameterSetName = 'Upgrade')]
    [ValidatePattern('^\d+\.\d+\.\d+$')][string]$PreviousVersion,
    [Parameter(Mandatory, ParameterSetName = 'Upgrade')]
    [ValidatePattern('^[0-9a-fA-F]{64}$')][string]$PreviousMsiSha256,
    [Parameter(Mandatory, ParameterSetName = 'Upgrade')]
    [ValidatePattern('^[0-9a-fA-F]{64}$')][string]$PreviousExeSha256,
    [Parameter(Mandatory, ParameterSetName = 'Upgrade')]
    [ValidatePattern('^[0-9a-fA-F]{40}$')][string]$PreviousSigningCertificateThumbprint,
    [Parameter(Mandatory, ParameterSetName = 'Upgrade')]
    [ValidatePattern('^[A-Za-z0-9-]+$')][string]$UpgradeQaComputerName,
    [Parameter(Mandatory, ParameterSetName = 'Upgrade')]
    [ValidatePattern('^S-1-5-21-(?:[0-9]+-){3}[0-9]+$')][string]$UpgradeQaAccountSid
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$Architecture = $Architecture.ToLowerInvariant()
Import-Module (Join-Path $PSScriptRoot 'Payload.psm1')
Import-Module (Join-Path $PSScriptRoot 'PackageEvidence.psm1')
Import-Module (Join-Path $PSScriptRoot 'InstalledSmoke.psm1')

if (($ExpectedSigningCertificateThumbprint -or $ExpectedMsiSha256 -or $ExpectedComponentInventorySha256) -and
    (!$ExpectedMsiSha256 -or !$ExpectedComponentInventorySha256)) {
    throw 'Signed install and upgrade checks require both candidate SHA-256 values from the trusted release record.'
}

$setupCaptureReport = $null
$welcomeReport = $null
$ownedMeetingReport = $null
if ($VerifyHostedOwnedMeeting -and !$HostedWelcomeProbe) {
    throw 'The hosted owned-meeting check requires the installed window probe.'
}
if ($HostedCheckpoint -and !$VerifyHostedOwnedMeeting) {
    throw 'Hosted checkpoints require the installed owned-meeting check.'
}
if ($HostedLiveTextSizeProbe -and (!$VerifyHostedOwnedMeeting -or $Architecture -cne 'arm64' -or
    $env:FREELY_HOSTED_TEXT_SIZE_LIVE -cne '1' -or $env:GITHUB_EVENT_NAME -cne 'workflow_dispatch' -or
    !$ExpectedMsiSha256 -or !$ExpectedComponentInventorySha256)) {
    throw 'Live Text size proof requires the explicitly dispatched, bound hosted ARM64 installed check.'
}
if ($CaptureHostedSetup -or $HostedWelcomeProbe) {
    if (!$VerifyHostedPanel -or $ResidentPanelCheck -cne 'Startup' -or
        $env:GITHUB_ACTIONS -cne 'true' -or $env:RUNNER_ENVIRONMENT -cne 'github-hosted') {
        throw 'First-run evidence requires explicit hosted Windows panel and resident Startup checks.'
    }
    $localAppData = [Environment]::GetFolderPath([Environment+SpecialFolder]::LocalApplicationData)
    if (!$localAppData) { throw 'The hosted Windows profile has no Local AppData known folder.' }
    $setupProfileRoot = Join-Path $localAppData 'Freely'
    $setupProfileExisted = Test-Path -LiteralPath $setupProfileRoot
}

function Invoke-Installer {
    param([string]$Operation, [string]$Package, [string]$Log)

    if ($HostedCheckpoint) {
        Invoke-FreelyHostedMsi -Operation $Operation -Target $Package -Log $Log
        return
    }
    $installer = Join-Path $env:SystemRoot 'System32/msiexec.exe'
    $arguments = "$Operation ""$Package"" /qn /norestart /L*V ""$Log"""
    $process = Start-Process -FilePath $installer -ArgumentList $arguments -Wait -PassThru
    try {
        if ($process.ExitCode -ne 0) {
            throw "msiexec $Operation exited with $($process.ExitCode). See $Log."
        }
    }
    finally { $process.Dispose() }
}

function Assert-DisplayShareShortcuts {
    param([string]$Executable)

    $programs = [Environment]::GetFolderPath([Environment+SpecialFolder]::CommonPrograms)
    $shortcuts = [ordered]@{
        'Freely End Display Sharing' = '--end-display-share'
        'Freely Show' = '--show'
    }
    $shell = New-Object -ComObject WScript.Shell
    try {
        foreach ($name in $shortcuts.Keys) {
            $path = Join-Path $programs "$name.lnk"
            if (!(Test-Path -LiteralPath $path -PathType Leaf)) {
                throw "Missing installed Start menu shortcut: $name"
            }
            $link = $shell.CreateShortcut($path)
            try {
                $target = [Environment]::ExpandEnvironmentVariables($link.TargetPath)
                if ($target -ne $Executable -or $link.Arguments -cne $shortcuts[$name]) {
                    throw "Installed Start menu shortcut has the wrong target or argument: $name"
                }
            }
            finally {
                [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($link)
            }
        }
    }
    finally {
        [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($shell)
    }
}

if (!$PackageDirectory) {
    $PackageDirectory = Join-Path $PSScriptRoot '../../dist'
}
$directory = (Resolve-Path -LiteralPath $PackageDirectory).Path
$candidate = Read-FreelyPackage -Directory $directory -Version $Version -Architecture $Architecture `
    -ExpectedMsiSha256 $ExpectedMsiSha256 -ExpectedComponentInventorySha256 $ExpectedComponentInventorySha256
$package = $candidate.path
$expectedSigner = @{}
if ($ExpectedSigningCertificateThumbprint) {
    Import-Module (Join-Path $PSScriptRoot 'Authenticode.psm1')
    $expectedSigner = @{ ExpectedThumbprint = $ExpectedSigningCertificateThumbprint }
    $msiSignature = Get-FreelyAuthenticodeEvidence @expectedSigner -Path $package
}
$installedPath = Join-Path $env:ProgramFiles 'Freely'
if (Test-Path -LiteralPath $installedPath) {
    throw "Remove the existing installation from this test machine before running this smoke check: $installedPath"
}
$app = Join-Path $installedPath 'freely-desktop.exe'
$upgrade = $null
if ($PSCmdlet.ParameterSetName -eq 'Upgrade') {
    . (Join-Path $PSScriptRoot 'InstalledUpgrade.ps1')
    $candidateExeSha256 = $candidate.executableSha256
    $upgrade = New-FreelyUpgradeRun -ComputerName $UpgradeQaComputerName -Sid $UpgradeQaAccountSid `
        -Architecture $Architecture -Version $Version -CandidateMsi $package -PreviousMsi $PreviousMsi `
        -PreviousVersion $PreviousVersion -PreviousMsiSha256 $PreviousMsiSha256 -PreviousExeSha256 $PreviousExeSha256 `
        -PreviousSigner $PreviousSigningCertificateThumbprint
}
$evidence = (New-Item -ItemType Directory -Force -Path (Join-Path $directory 'install-smoke')).FullName
if ($upgrade) {
    $evidence = (New-Item -ItemType Directory -Path (Join-Path $evidence "upgrade-$([guid]::NewGuid())")).FullName
}
$report = Join-Path $evidence "freely-$Architecture-launch-$([guid]::NewGuid()).json"

if (!$upgrade) {
    if ($HostedCheckpoint) { & $HostedCheckpoint 'msiInstall' 'unknown' }
    Invoke-Installer -Operation /i -Package $package -Log (Join-Path $evidence 'install.log')
}
$installSmokeFailure = $null
try {
    if ($upgrade) {
        Invoke-Installer -Operation /i -Package $upgrade.previousMsi -Log (Join-Path $evidence 'install-prior.log')
        Assert-FreelyUpgradeRegistration $upgrade.before.productCode
        $fixtures = New-FreelyUpgradeFixtures $upgrade $app $candidateExeSha256
        Invoke-Installer -Operation /i -Package $package -Log (Join-Path $evidence 'upgrade.log')
        Assert-FreelyUpgradeRegistration $upgrade.after.productCode
        Assert-FreelyUpgradeFixtures $fixtures
    }
    if ($HostedCheckpoint) { & $HostedCheckpoint 'payloadInventory' }
    Assert-FreelyPayload -Directory $installedPath -Architecture $Architecture -ExpectedFiles $candidate.components
    if ($HostedCheckpoint) { & $HostedCheckpoint 'shortcuts' }
    Assert-DisplayShareShortcuts -Executable $app
    if ($ExpectedSigningCertificateThumbprint) {
        $exeSignature = Get-FreelyAuthenticodeEvidence @expectedSigner -Path $app
    }
    $originalPath = $env:PATH
    $ortOverride = $env:ORT_DYLIB_PATH
    $launches = @(@{
        Flag = '--smoke-test'; Report = $report
        Stdout = 'stdout.log'; Stderr = 'stderr.log'; Deadline = 30000
    })
    if ($VerifyHostedPanel) {
        $hostedReport = Join-Path $evidence "freely-$Architecture-hosted-panel-$([guid]::NewGuid()).json"
        $launches += @{
            Flag = '--hosted-panel-smoke-test'; Report = $hostedReport
            Stdout = 'hosted-panel.stdout.log'; Stderr = 'hosted-panel.stderr.log'; Deadline = 45000
        }
    }
    try {
        $env:PATH = "$(Join-Path $env:SystemRoot 'System32');$env:SystemRoot"
        $env:ORT_DYLIB_PATH = $null
        foreach ($launch in $launches) {
            if ($HostedCheckpoint) { & $HostedCheckpoint $launch.Flag }
            Invoke-FreelyInstalledRenderCheck -Executable $app -Directory $evidence -Launch $launch `
                -Architecture $Architecture -Hosted:([bool]$HostedCheckpoint)
        }
        if ($ResidentPanelCheck) {
            . (Join-Path $PSScriptRoot 'ResidentPanelSmoke.ps1')
            $setupArguments = @{}
            if ($CaptureHostedSetup) {
                $setupCaptureReport = Join-Path $evidence "freely-$Architecture-setup-$([guid]::NewGuid()).json"
                if ($setupProfileExisted) {
                    try {
                        Write-FreelyResidentEvidence $setupCaptureReport @{
                            schemaVersion = 1; method = 'printWindowClient'; status = 'skipped'; reason = 'profilePresent'
                        }
                    }
                    catch {
                        Write-Warning 'Could not save the hosted Freely setup screenshot skip receipt.'
                    }
                }
                else {
                    $setupArguments = @{ SetupCaptureReport = $setupCaptureReport; SetupProfileRoot = $setupProfileRoot }
                }
            }
            if ($HostedWelcomeProbe) {
                $welcomeReport = Join-Path $evidence "freely-$Architecture-welcome-$([guid]::NewGuid()).json"
                $setupArguments.WelcomeProbe = $HostedWelcomeProbe
                $setupArguments.WelcomeReport = $welcomeReport
                $setupArguments.SetupProfileRoot = $setupProfileRoot
                $setupArguments.SetupProfileExisted = $setupProfileExisted
            }
            $residentReport = Join-Path $evidence "freely-$Architecture-resident-panel-$([guid]::NewGuid()).json"
            if ($HostedCheckpoint) { & $HostedCheckpoint 'residentStartup' }
            Invoke-FreelyResidentSmoke -Executable $app -Directory $evidence -Report $residentReport -Mode $ResidentPanelCheck -Checkpoint $HostedCheckpoint @setupArguments
        }
        if ($VerifyHostedOwnedMeeting) {
            . (Join-Path $PSScriptRoot 'HostedOwnedMeetingSmoke.ps1')
            $ownedMeetingReport = Join-Path $evidence "freely-$Architecture-owned-meeting-$([guid]::NewGuid()).json"
            if ($HostedCheckpoint) { & $HostedCheckpoint 'ownedPreflight' }
            Invoke-FreelyHostedOwnedMeetingSmoke -Executable $app -ExeSha256 $candidate.executableSha256 `
                -Directory $evidence -Probe $HostedWelcomeProbe -ProfileRoot $setupProfileRoot `
                -ProfileExisted $setupProfileExisted -Report $ownedMeetingReport -Checkpoint $HostedCheckpoint `
                -LiveTextSizeProbe $HostedLiveTextSizeProbe
        }
    }
    finally {
        $env:PATH = $originalPath
        $env:ORT_DYLIB_PATH = $ortOverride
    }

    if ($HostedCheckpoint) { & $HostedCheckpoint 'operatingSystem' }
    $osTimeout = if ($HostedCheckpoint) { @{ OperationTimeoutSec = 10 } } else { @{} }
    $os = Get-CimInstance Win32_OperatingSystem @osTimeout
    $receipt = [ordered]@{
        package = [IO.Path]::GetFileName($package)
        sha256 = $candidate.sha256
        inventorySha256 = $candidate.componentsSha256
        os = $os.Caption
        osVersion = $os.Version
        architecture = $Architecture
        launchReport = Split-Path -Leaf $report
        displayShareShortcutsVerified = $true
    }
    if ($VerifyHostedPanel) {
        $receipt.hostedPanelReport = Split-Path -Leaf $hostedReport
        Write-Host "Installed Freely private host proof: $hostedReport"
    }
    if ($ResidentPanelCheck) {
        $receipt.residentPanelCheck = $ResidentPanelCheck
        $receipt.residentPanelReport = Split-Path -Leaf $residentReport
        Write-Host "Installed Freely resident panel proof: $residentReport"
    }
    if ($setupCaptureReport -and (Test-Path -LiteralPath $setupCaptureReport -PathType Leaf)) {
        $receipt.hostedSetupCaptureReport = Split-Path -Leaf $setupCaptureReport
    }
    if ($welcomeReport) {
        $receipt.hostedWelcomeReport = Split-Path -Leaf $welcomeReport
    }
    if ($ownedMeetingReport) {
        $receipt.hostedOwnedMeetingReport = Split-Path -Leaf $ownedMeetingReport
        Write-Host "Installed Freely owned meeting proof: $ownedMeetingReport"
    }
    if ($ExpectedSigningCertificateThumbprint) {
        $receipt.authenticode = @{ executable = $exeSignature; installer = $msiSignature }
    }
    if ($upgrade) {
        Assert-FreelyUpgradeFixtures $fixtures
        Invoke-Installer -Operation /x -Package $upgrade.after.productCode -Log (Join-Path $evidence 'ordinary-uninstall.log')
        Assert-FreelyUpgradeRegistration
        if (Test-Path -LiteralPath $installedPath) { throw 'Ordinary uninstall left the Freely installation directory.' }
        Assert-FreelyUpgradeFixtures $fixtures
        Invoke-Installer -Operation /i -Package $package -Log (Join-Path $evidence 'reinstall.log')
        Assert-FreelyUpgradeRegistration $upgrade.after.productCode
        Clear-FreelyUpgradeFixtures $upgrade $fixtures $app $candidateExeSha256 $evidence
        Invoke-Installer -Operation /x -Package $upgrade.after.productCode -Log (Join-Path $evidence 'final-uninstall.log')
        Assert-FreelyUpgradeRegistration
        if (Test-Path -LiteralPath $installedPath) { throw 'Final uninstall left the Freely installation directory.' }
        Assert-FreelyUpgradeFixtures $fixtures -AfterExplicitCleanup
        $receipt.upgrade = [ordered]@{
            prior = $upgrade.before
            priorMsiSha256 = $upgrade.previousMsiSha256
            priorExeSha256 = $upgrade.previousExeSha256
            priorMsiAuthenticode = $upgrade.previousSigner
            candidate = $upgrade.after
            settingsSha256 = $fixtures.settingsHash
            syntheticTranscriptSha256 = $fixtures.exportHash
            legacyFixtureSha256 = $fixtures.legacyHash
            retainedAfterUpgradeUninstallAndReinstall = $true
            reinstalledSettingsUiConfirmedByOperator = $true
            explicitCleanupRemovedSettingsAndRetainedFixtures = $true
        }
    }
    $receipt | ConvertTo-Json -Depth 4 | Set-Content -Encoding utf8 (Join-Path $evidence 'run.json')
    Write-Host "Installed Freely startup proof: $report"
}
catch {
    $installSmokeFailure = $_
    throw
}
finally {
    if ($upgrade) {
        try {
            $products = @(Get-FreelyUpgradeRegistrations)
            foreach ($product in @($upgrade.after.productCode, $upgrade.before.productCode)) {
                if ($products -contains $product) {
                    Invoke-Installer -Operation /x -Package $product -Log (Join-Path $evidence "uninstall-$product.log")
                }
            }
            Assert-FreelyUpgradeRegistration
        }
        catch {
            if (!$installSmokeFailure) { throw }
            Write-Warning "Upgrade test MSI cleanup also failed. $($_.Exception.Message)"
        }
    }
    else {
        try {
            try { if ($HostedCheckpoint) { & $HostedCheckpoint 'msiUninstall' 'unknown' } }
            finally {
                # A failed checkpoint must not strand a successful installation.
                Invoke-Installer -Operation /x -Package $package -Log (Join-Path $evidence 'uninstall.log')
            }
            if ($HostedCheckpoint) { & $HostedCheckpoint 'msiUninstalled' 'removed' }
        }
        catch {
            if (!$installSmokeFailure) { throw }
            Write-Warning "Install smoke MSI cleanup also failed. $($_.Exception.Message)"
        }
    }
}
