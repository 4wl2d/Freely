[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateSet('x64', 'arm64')][string]$Architecture,
    [ValidatePattern('^\d+\.\d+\.\d+$')][string]$Version = '1.0.0',
    [Parameter(Mandatory)][string]$PackageDirectory,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-fA-F]{64}$')][string]$ExpectedMsiSha256,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-fA-F]{64}$')][string]$ExpectedComponentInventorySha256,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-fA-F]{40}$')][string]$ExpectedSigningCertificateThumbprint,
    [Parameter(Mandatory)][string]$EvidenceDirectory
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSScriptRoot 'Payload.psm1')
Import-Module (Join-Path $PSScriptRoot 'Authenticode.psm1')
. (Join-Path $PSScriptRoot 'ResidentPanelSmoke.ps1')

$os = Get-CimInstance Win32_OperatingSystem
if ($os.ProductType -ne 1 -or [int]$os.BuildNumber -lt 26200 -or
    [Runtime.InteropServices.RuntimeInformation]::OSArchitecture -ine $Architecture -or
    [Runtime.InteropServices.RuntimeInformation]::ProcessArchitecture -ine $Architecture) {
    throw 'Use matching native PowerShell on a Windows 11 25H2 or newer client.'
}
$session = [Diagnostics.Process]::GetCurrentProcess().SessionId
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
try {
    $adminClaimTypes = @(
        [Security.Claims.ClaimTypes]::GroupSid
        [Security.Claims.ClaimTypes]::DenyOnlySid
    )
    $adminGroup = @($identity.Claims | Where-Object {
        $_.Type -in $adminClaimTypes -and $_.Value -ceq 'S-1-5-32-544'
    })
    if ($session -eq 0 -or $identity.IsSystem -or $adminGroup.Count -ne 0) {
        throw 'Sign in interactively as a standard user with a fresh Freely Desktop profile.'
    }
}
finally { $identity.Dispose() }

$localAppData = [Environment]::GetFolderPath([Environment+SpecialFolder]::LocalApplicationData)
if (!$localAppData -or (Test-Path -LiteralPath (Join-Path $localAppData 'Freely/Desktop'))) {
    throw 'The standard Windows QA profile must have no Freely Desktop data.'
}

$directory = (Resolve-Path -LiteralPath $PackageDirectory).Path
$evidence = (Resolve-Path -LiteralPath $EvidenceDirectory).Path
if (!(Test-Path -LiteralPath $evidence -PathType Container)) {
    throw 'The evidence directory must be writable by the QA user.'
}
$name = "Freely-$Version-windows-$Architecture"
$package = Join-Path $directory "$name.msi"
$msiHash = (Get-FileHash -LiteralPath $package -Algorithm SHA256).Hash.ToLowerInvariant()
if ($msiHash -ine $ExpectedMsiSha256 -or
    (Get-Content -LiteralPath "$package.sha256" -Raw).Trim() -cne "$msiHash  $name.msi") {
    throw 'MSI SHA-256 does not match the signed candidate record.'
}
$inventoryPath = Join-Path $directory "$name-components.json"
$inventoryBytes = [IO.File]::ReadAllBytes($inventoryPath)
$inventoryHash = [Convert]::ToHexString(
    [Security.Cryptography.SHA256]::HashData($inventoryBytes)
).ToLowerInvariant()
if ($inventoryHash -ine $ExpectedComponentInventorySha256) {
    throw 'Component inventory SHA-256 does not match the signed candidate record.'
}
$inventory = [Text.Encoding]::UTF8.GetString($inventoryBytes).TrimStart([char]0xfeff) | ConvertFrom-Json
if ($inventory.schemaVersion -ne 1 -or $inventory.architecture -ne $Architecture -or
    $inventory.package -cne "$name.msi") {
    throw 'The component inventory does not identify the signed candidate.'
}
$expectedExecutable = @($inventory.files | Where-Object { $_.path -ceq 'freely-desktop.exe' })
if ($expectedExecutable.Count -ne 1 -or $expectedExecutable[0].sha256 -notmatch '^[0-9a-f]{64}$') {
    throw 'The component inventory must pin the installed executable hash.'
}
$signer = @{ ExpectedThumbprint = $ExpectedSigningCertificateThumbprint }
$msiSignature = Get-FreelyAuthenticodeEvidence @signer -Path $package
$installed = Join-Path $env:ProgramFiles 'Freely'
$app = Join-Path $installed 'freely-desktop.exe'
Assert-FreelyPayload -Directory $installed -Architecture $Architecture
if (Compare-Object -ReferenceObject $inventory.files -DifferenceObject @(Get-FreelyPayloadInventory -Directory $installed) -Property path, sha256) {
    throw 'The installed files do not match the signed MSI component inventory.'
}
$appSignature = Get-FreelyAuthenticodeEvidence @signer -Path $app

function Wait-FreelyStandardClientWindow {
    param($Job, [Diagnostics.Process]$Launch, [string]$Executable, [int]$Session)
    $timer = [Diagnostics.Stopwatch]::StartNew()
    while (!$Launch.HasExited -and $timer.Elapsed.TotalSeconds -lt 40) {
        $ids = @($Job.ProcessIds())
        if ($ids.Count -in @(1, 2) -and $ids -contains $Launch.Id) {
            $candidateId = if ($ids.Count -eq 1) { $Launch.Id } else { $ids | Where-Object { $_ -ne $Launch.Id } }
            $candidate = $null
            $keep = $false
            try {
                $candidate = [Diagnostics.Process]::GetProcessById($candidateId)
                [void]$candidate.Handle
                if ($candidate.SessionId -eq $Session -and $candidate.MainModule.FileName -ieq $Executable -and
                    $candidate.MainWindowHandle -ne [IntPtr]::Zero -and $candidate.MainWindowTitle -ceq 'Freely' -and
                    !$candidate.HasExited -and $Job.ProcessIds() -contains $candidateId) {
                    $keep = $true
                    return $candidate
                }
            }
            catch [ArgumentException], [InvalidOperationException], [ComponentModel.Win32Exception] {
                if ($Job.ProcessIds() -contains $candidateId) { throw }
            }
            finally {
                if ($candidate -and !$keep) { $candidate.Dispose() }
            }
        }
        [void]$Launch.WaitForExit(125)
    }
    throw 'The ordinary installed launch did not show its native Freely window.'
}

Add-Type -Path (Join-Path $PSScriptRoot 'ResidentSmokeJob.cs')
$startingEnvironment = @(Get-ChildItem Env: | Where-Object { $_.Name -like 'FREELY_*' })
$originalPath = $env:Path
$job = [Freely.InstalledTests.ResidentSmokeJob]::new()
$launch = $null
$panel = $null
try {
    foreach ($variable in $startingEnvironment) { [Environment]::SetEnvironmentVariable($variable.Name, $null) }
    $env:Path = "$env:SystemRoot\System32;$env:SystemRoot"
    $before = Get-FreelyResidentStatus $app $evidence
    if (!$before -or $before['mode'] -cne 'inactive' -or $before['active'] -or $before['visible_windows'] -ne 0) {
        throw 'The test requires an inactive display-sharing state and no visible Freely window.'
    }
    $launch = $job.Start($app, '', $evidence)
    $panel = Wait-FreelyStandardClientWindow $job $launch $app $session
    $visible = Get-FreelyResidentStatus $app $evidence
    if (!$visible -or $visible['mode'] -cne 'inactive' -or $visible['active'] -or $visible['visible_windows'] -lt 1) {
        throw 'The installed window did not confirm visibility.'
    }
    if (!$panel.CloseMainWindow() -or !$panel.WaitForExit(15000) -or $panel.ExitCode -ne 0 -or
        !$launch.WaitForExit(15000) -or $launch.ExitCode -ne 0) {
        throw 'The installed launch did not exit cleanly after ordinary Close.'
    }
    $exitWait = [Diagnostics.Stopwatch]::StartNew()
    while (@($job.ProcessIds()).Count -ne 0 -and $exitWait.ElapsedMilliseconds -lt 2000) {
        Start-Sleep -Milliseconds 20
    }
    if (@($job.ProcessIds()).Count -ne 0) {
        throw 'The ordinary launch Job still owns processes after Close.'
    }
    $exeHash = (Get-FileHash -LiteralPath $app -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($exeHash -cne $expectedExecutable[0].sha256) {
        throw 'The installed executable changed during the standard client launch check.'
    }
    $report = Join-Path $evidence "freely-$Architecture-standard-launch-$([guid]::NewGuid()).json"
    Write-FreelyResidentEvidence $report ([ordered]@{
        schemaVersion = 1
        architecture = $Architecture
        os = @{ caption = $os.Caption; version = $os.Version; build = $os.BuildNumber; productType = $os.ProductType }
        standardInteractiveUser = $true
        msiSha256 = $msiHash
        inventorySha256 = $inventoryHash
        exeSha256 = $exeHash
        signatures = @{ installer = $msiSignature; executable = $appSignature }
        launchPid = $launch.Id
        panelPid = $panel.Id
        nativeVisibleWindows = $visible['visible_windows']
        close = @{ launchExitCode = $launch.ExitCode; panelExitCode = $panel.ExitCode; remainingJobPids = @() }
    })
    Write-Host "Standard Windows client launch proof: $report"
}
finally {
    try { $job.Stop() }
    finally {
        $job.Dispose()
        if ($panel) { $panel.Dispose() }
        if ($launch) { $launch.Dispose() }
        $env:Path = $originalPath
        foreach ($variable in $startingEnvironment) { [Environment]::SetEnvironmentVariable($variable.Name, $variable.Value) }
    }
}
