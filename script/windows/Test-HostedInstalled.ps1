[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateSet('x64', 'arm64')][string]$Architecture,
    [switch]$Worker
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if (!$IsWindows -or $env:GITHUB_ACTIONS -cne 'true' -or $env:RUNNER_ENVIRONMENT -cne 'github-hosted') {
    throw 'This installed smoke supervisor requires a disposable GitHub-hosted Windows runner.'
}
$liveTextSize = $env:FREELY_HOSTED_TEXT_SIZE_LIVE -ceq '1'
if ($liveTextSize -and ($Architecture -cne 'arm64' -or $env:GITHUB_EVENT_NAME -cne 'workflow_dispatch' -or
    [Runtime.InteropServices.RuntimeInformation]::OSArchitecture -ine 'Arm64' -or
    [Runtime.InteropServices.RuntimeInformation]::ProcessArchitecture -ine 'Arm64')) {
    throw 'Live Text size proof requires explicit native ARM64 hosted Windows dispatch.'
}

$checkout = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../..'))
$evidence = Join-Path $checkout 'dist/install-smoke'
$checkpoints = Join-Path $evidence 'hosted-checkpoints.ndjson'

function Write-HostedCheckpoint {
    param([string]$Phase, [string]$InstallerState = 'installed')

    $record = @{ phase = $Phase; installerState = $InstallerState; utc = [DateTime]::UtcNow.ToString('o') }
    $line = $record | ConvertTo-Json -Compress
    [IO.File]::AppendAllText($checkpoints, $line + [Environment]::NewLine)
    Write-Host "Hosted installed smoke phase: $Phase"
}

function Read-HostedCheckpoint {
    param([string]$Path)

    $latest = $null
    try {
        # The worker appends while the supervisor reads. Allow its write handle.
        $stream = [IO.File]::Open($Path, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::ReadWrite)
        try {
            $reader = [IO.StreamReader]::new($stream)
            try {
                while ($null -ne ($line = $reader.ReadLine())) {
                    try {
                        $record = ConvertFrom-Json -InputObject $line -AsHashtable -ErrorAction Stop
                        if ($record.phase -cmatch '^[A-Za-z0-9-]{1,64}$' -and $record.utc -and
                            $record.installerState -cin @('notStarted', 'unknown', 'installed', 'removed')) {
                            $latest = $record
                        }
                    }
                    catch { continue } # The worker can leave an incomplete trailing line.
                }
            }
            finally { $reader.Dispose() }
        }
        finally { $stream.Dispose() }
    }
    catch [IO.IOException] { }
    return $latest
}

function Wait-HostedSmokeWorker {
    param($Process, [long]$Due, [long]$Frequency, [string]$Path, $Result)

    $lastReported = $null
    $heartbeatDue = [Diagnostics.Stopwatch]::GetTimestamp()
    while (!$Process.HasExited) {
        $now = [Diagnostics.Stopwatch]::GetTimestamp()
        if ($now -ge $Due) { return $false }
        $waitMs = [int][Math]::Min(5000, [Math]::Max(1, ($Due - $now) * 1000.0 / $Frequency))
        if ($Process.WaitForExit($waitMs)) { return $true }

        $checkpoint = Read-HostedCheckpoint $Path
        if ($checkpoint) { $Result.lastCheckpoint = $checkpoint }
        $now = [Diagnostics.Stopwatch]::GetTimestamp()
        if ($now -ge $heartbeatDue -or ($checkpoint -and $checkpoint.utc -cne $lastReported)) {
            if ($Result.lastCheckpoint) {
                $lastReported = $Result.lastCheckpoint.utc
                Write-Host "Hosted installed smoke supervisor waiting at $($Result.lastCheckpoint.phase) ($lastReported)."
            } else {
                Write-Host 'Hosted installed smoke supervisor waiting for a readable checkpoint.'
            }
            $heartbeatDue = $now + 30L * $Frequency
        }
    }
    return $true
}

function Confirm-HostedSmokeJobEmpty {
    param($Job, [long]$Due, [long]$Frequency, $Result)

    $start = [Diagnostics.Stopwatch]::GetTimestamp()
    $retireBy = [Math]::Min($Due, $start + 2L * $Frequency)
    $Result.jobPidsAfterWorkerExit = @($Job.ProcessIds())
    $Result.remainingJobPids = $Result.jobPidsAfterWorkerExit
    # Process exit can be observed before the last member disappears from the Job inventory.
    while ($Result.remainingJobPids.Count -ne 0 -and [Diagnostics.Stopwatch]::GetTimestamp() -lt $retireBy) {
        Start-Sleep -Milliseconds 20
        $Result.remainingJobPids = @($Job.ProcessIds())
    }
    $Result.naturalJobWaitMs = [int](([Diagnostics.Stopwatch]::GetTimestamp() - $start) * 1000.0 / $Frequency)
    if ($Result.remainingJobPids.Count -ne 0) {
        throw 'Hosted installed smoke left test processes running.'
    }
}

function Update-WatchdogCheckpoint {
    param($Result, [string]$Path)

    $checkpoint = Read-HostedCheckpoint $Path
    if ($checkpoint) { $Result.lastCheckpoint = $checkpoint }
    if ($Result.lastCheckpoint) { $Result.installerState = $Result.lastCheckpoint.installerState }
    if ($Result.status -ceq 'timedOut' -and $Result.installerState -cne 'notStarted') {
        # The Installer service transaction can outlive our own msiexec client.
        $Result.installerState = 'unknown'
    }
}

function Write-WatchdogReceipt {
    param($Result, [string]$Path)

    $temporary = "$Path.$PID.tmp"
    try {
        $Result | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $temporary -Encoding utf8
        [IO.File]::Move($temporary, $Path, $true)
    }
    finally { Remove-Item -LiteralPath $temporary -Force -ErrorAction SilentlyContinue }
}

if ($Worker) {
    Write-HostedCheckpoint 'probeBuild' 'notStarted'
    $probeDirectory = Join-Path $env:RUNNER_TEMP "freely-welcome-$([guid]::NewGuid())"
    $probe = Join-Path $probeDirectory 'HostedWelcomeProbe.exe'
    try {
        [void](New-Item -ItemType Directory -Path $probeDirectory)
        Push-Location -LiteralPath $probeDirectory
        try {
            $source = Join-Path $PSScriptRoot 'HostedWelcomeProbe.cpp'
            & cl.exe /nologo /std:c++17 /EHsc /utf-8 /W4 /WX /MT "/Fe:$probe" $source ole32.lib oleaut32.lib user32.lib
            if ($LASTEXITCODE -ne 0) { throw "Native welcome probe build exited $LASTEXITCODE." }
        }
        finally { Pop-Location }
    }
    catch {
        $probe = Join-Path $probeDirectory 'probe-unavailable.exe'
        Write-Warning "Could not build hosted welcome probe. $($_.Exception.Message)"
    }
    Write-HostedCheckpoint 'preflight' 'notStarted'
    $tests = @{
        Architecture = $Architecture
        VerifyHostedPanel = $true
        ResidentPanelCheck = 'Startup'
        CaptureHostedSetup = $true
        VerifyHostedOwnedMeeting = $true
        HostedWelcomeProbe = $probe
        HostedCheckpoint = ${function:Write-HostedCheckpoint}
    }
    $inputs = [Collections.Generic.List[IO.FileStream]]::new()
    try {
        if ($liveTextSize) {
            $os = Get-CimInstance Win32_OperatingSystem -OperationTimeoutSec 10
            if ($os.ProductType -ne 1 -or [int]$os.BuildNumber -lt 26200) {
                throw 'Live Text size proof requires Windows 11 25H2 or newer client.'
            }
            . (Join-Path $PSScriptRoot 'InstalledUpgrade.ps1')
            $stem = 'Freely-1.0.0-windows-arm64'
            $dist = Join-Path $checkout 'dist'
            $provenancePath = Join-Path $dist "$stem-provenance.json"
            $msiPath = Join-Path $dist "$stem.msi"
            $inventoryPath = Join-Path $dist "$stem-components.json"
            foreach ($path in @($provenancePath, $msiPath, $inventoryPath)) {
                Assert-FreelyFixturePath $path
                $inputs.Add([IO.File]::Open($path, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read))
            }
            if ($env:FREELY_HOSTED_TEXT_SIZE_PROVENANCE_SHA256 -cnotmatch '^[0-9a-f]{64}$' -or
                $env:FREELY_HOSTED_TEXT_SIZE_SOURCE_TREE -cnotmatch '^[0-9a-f]{40}$' -or
                (Get-FreelyFixtureHash $provenancePath) -cne $env:FREELY_HOSTED_TEXT_SIZE_PROVENANCE_SHA256) {
                throw 'The live Text size candidate provenance does not match the supplied digest.'
            }
            $candidate = Get-Content -LiteralPath $provenancePath -Raw | ConvertFrom-Json -AsHashtable
            if ($candidate.sourceTree -cne $env:FREELY_HOSTED_TEXT_SIZE_SOURCE_TREE -or
                $candidate.sourceRevision -cnotmatch '^[0-9a-f]{40}$' -or $candidate.target -cne 'aarch64-pc-windows-msvc' -or
                $candidate.installer.filename -cne "$stem.msi" -or $candidate.inventory.filename -cne "$stem-components.json" -or
                (Get-FreelyFixtureHash $msiPath) -cne $candidate.installer.sha256 -or
                (Get-FreelyFixtureHash $inventoryPath) -cne $candidate.inventory.sha256) {
                throw 'The live Text size MSI and inventory do not match the pinned native candidate.'
            }
            $tests.ExpectedMsiSha256 = $candidate.installer.sha256
            $tests.ExpectedComponentInventorySha256 = $candidate.inventory.sha256
            $liveProbe = Join-Path $probeDirectory 'HostedTextSizeDiscovery.exe'
            Write-HostedCheckpoint 'liveTextSizeProbeBuild' 'notStarted'
            Push-Location -LiteralPath $probeDirectory
            try {
                $source = Join-Path $PSScriptRoot 'HostedTextSizeDiscovery.cpp'
                & cl.exe /nologo /std:c++17 /EHsc /utf-8 /W4 /WX /MT "/Fe:$liveProbe" $source ole32.lib oleaut32.lib shell32.lib user32.lib runtimeobject.lib
                if ($LASTEXITCODE -ne 0) { throw 'Could not build the hosted live Text size probe.' }
            }
            finally { Pop-Location }
            Import-Module (Join-Path $PSScriptRoot 'Payload.psm1')
            if ((Get-PeMachine -File (Get-Item -LiteralPath $liveProbe)) -ne 0xAA64) {
                throw 'Expected a native ARM64 live Text size probe.'
            }
            $tests.HostedLiveTextSizeProbe = $liveProbe
        }
        & (Join-Path $PSScriptRoot 'Test-Installed.ps1') @tests
    }
    finally { foreach ($inputFile in $inputs) { $inputFile.Dispose() } }
    Write-HostedCheckpoint 'completed' 'removed'
    return
}

[void](New-Item -ItemType Directory -Force -Path $evidence)
[IO.File]::WriteAllText($checkpoints, '')
Write-HostedCheckpoint 'supervisor' 'notStarted'
$result = [ordered]@{
    schemaVersion = 1
    status = 'failed'
    workerBudgetMs = $null
    workerPid = $null
    workerExitCode = $null
    jobPidsAfterWorkerExit = $null
    remainingJobPids = $null
    naturalJobWaitMs = $null
    containedBeforeStop = $null
    jobEmpty = $null
    lastCheckpoint = $null
    installerState = 'notStarted'
}
$cutoff = 0L
$job = $null
$process = $null
try {
    if (![long]::TryParse($env:FREELY_HOSTED_SMOKE_CUTOFF_TICKS, [ref]$cutoff)) {
        throw 'The Windows matrix did not provide the hosted installed smoke cutoff.'
    }
    $frequency = [Diagnostics.Stopwatch]::Frequency
    $due = [Math]::Min($cutoff, [Diagnostics.Stopwatch]::GetTimestamp() + 12L * 60L * $frequency)
    if ([Diagnostics.Stopwatch]::GetTimestamp() -ge $due) {
        $result.status = 'noTimeRemaining'
        throw 'The hosted installed smoke has no remaining time before evidence upload.'
    }
    Add-Type -Path (Join-Path $PSScriptRoot 'ResidentSmokeJob.cs')
    if ([Diagnostics.Stopwatch]::GetTimestamp() -ge $due) {
        $result.status = 'noTimeRemaining'
        throw 'The hosted installed smoke has no remaining time before evidence upload.'
    }
    $job = [Freely.InstalledTests.ResidentSmokeJob]::new()
    $oldWorkerDue = $env:FREELY_HOSTED_SMOKE_WORKER_DUE_TICKS
    try {
        if ($liveTextSize) { $env:FREELY_HOSTED_SMOKE_WORKER_DUE_TICKS = $due.ToString([Globalization.CultureInfo]::InvariantCulture) }
        $process = $job.StartHostedInstalledSmoke((Join-Path $PSHOME 'pwsh.exe'), $checkout, $Architecture)
    }
    finally { $env:FREELY_HOSTED_SMOKE_WORKER_DUE_TICKS = $oldWorkerDue }
    $result.workerPid = $process.Id
    $remainingMs = [int][Math]::Max(0, ($due - [Diagnostics.Stopwatch]::GetTimestamp()) * 1000.0 / $frequency)
    $result.workerBudgetMs = $remainingMs
    if (!(Wait-HostedSmokeWorker $process $due $frequency $checkpoints $result)) {
        $result.status = 'timedOut'
        throw 'Hosted installed smoke reached its watchdog deadline.'
    }
    $result.workerExitCode = $process.ExitCode
    if ($process.ExitCode -ne 0) { throw "Hosted installed smoke worker exited $($process.ExitCode)." }
    Confirm-HostedSmokeJobEmpty $job $due $frequency $result
    $result.status = 'passed'
}
finally {
    if ($result.status -cne 'passed') {
        try {
            Update-WatchdogCheckpoint $result $checkpoints
            # Preserve the measured failure before native cleanup can block.
            # Job retirement is confirmed only in the final receipt below.
            Write-WatchdogReceipt $result (Join-Path $evidence 'hosted-watchdog-pre-cleanup.json')
        }
        catch { Write-Warning 'Could not persist hosted smoke evidence before cleanup.' }
    }
    if ($job) {
        $result.jobEmpty = $false
        try {
            $result.containedBeforeStop = @($job.ProcessIds())
            if ($result.containedBeforeStop.Count -ne 0) {
                if ($result.status -ceq 'passed') {
                    $result.status = 'failed'
                    Write-Warning 'The hosted smoke Job contained processes at the final pre-cleanup check.'
                }
                $job.Stop()
            }
            $result.jobEmpty = $true
        }
        catch { Write-Warning "Could not verify hosted smoke Job retirement. $($_.Exception.Message)" }
        finally { $job.Dispose() }
    }
    if ($process) { $process.Dispose() }
    Update-WatchdogCheckpoint $result $checkpoints
    if ($result.status -ceq 'passed' -and
        (!$result.jobEmpty -or !$result.lastCheckpoint -or $result.lastCheckpoint.phase -cne 'completed')) {
        $result.status = 'failed'
    }
    Write-WatchdogReceipt $result (Join-Path $evidence 'hosted-watchdog.json')
    $phase = if ($result.lastCheckpoint) { $result.lastCheckpoint.phase } else { 'unavailable' }
    Write-Host "Hosted installed smoke watchdog: $($result.status), last phase $phase."
}
if ($result.status -cne 'passed') { throw 'Hosted installed smoke completion or Job retirement is unconfirmed.' }
